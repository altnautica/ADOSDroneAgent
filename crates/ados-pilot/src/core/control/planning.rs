//! The control loop's side of planning: what it flies of the plans made so
//! far, the one job under way, and which answer still counts.
//!
//! A tick never waits for a plan. It sends a job to the executor
//! ([`crate::planner::Executor`]), at most one plan and one route proof at a
//! time, flies what it has, and takes the answer on the tick it is there. An
//! answer is dropped when what it was made for is gone: another goal or
//! owner, a goal that moved more than [`GOAL_MOVED_M`] beyond its own
//! velocity, a map that jumped or changed its sensor, or a step of the FC's
//! estimate; one that took time is judged again by where the vehicle is and
//! what is seen when it comes. One not back within [`OVERDUE_MS`] counts as a search out of
//! time: what is committed flies on (a trajectory into its backup), and the
//! late answer is dropped.

use ados_protocol::pilot::{Goal, GoalKind, Owner};

use crate::core::Pilot;
use crate::geo::{self, V2};
use crate::planner::{
    Answer, Commit, Done, Executor, Flown, Inline, Job, Orders, Outcome, PlanJob, Planned, Work,
};

/// A plan not back this long after it was asked for is given up, ms: five
/// periods of the grid planner's.
pub const OVERDUE_MS: u64 = 1000;
/// A goal this far from where the job's would be by now is another goal, m.
const GOAL_MOVED_M: f32 = 2.0;
/// The answer of a route proof stands this long, ms.
const PROOF_KEPT_MS: u64 = 1000;

/// How long the last plans took from asked to answered, ms: the next one is
/// planned from where the vehicle will be when it is due. None yet, or all
/// answered within their tick: from where it is now.
#[derive(Debug, Default)]
struct Lag {
    ms: [u64; 8],
    next: usize,
}

impl Lag {
    fn took(&mut self, ms: u64) {
        self.ms[self.next] = ms.min(OVERDUE_MS);
        self.next = (self.next + 1) % self.ms.len();
    }

    /// The longest of them: an answer that is early waits, one that is late
    /// was planned from where the vehicle no longer is.
    fn lead_ms(&self) -> u64 {
        self.ms.iter().copied().max().unwrap_or(0)
    }
}

/// What a plan is made for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Purpose {
    owner: Owner,
    lease: Option<u64>,
    kind: GoalKind,
    traj: bool,
    /// Counts the goals dropped ([`Plans::drop_routes`]).
    epoch: u64,
    /// Where the map lay ([`crate::obstacles::Obstacles::epoch`],
    /// [`crate::world::VoxWorld::epoch`]).
    map: [u64; 2],
}

/// The plan under way.
#[derive(Debug, Clone, Copy)]
struct Ticket {
    id: u64,
    purpose: Purpose,
    /// The goal's point and velocity.
    goal: [V2; 2],
    sent_ms: u64,
    /// The plan starts then: its answer waits until it does.
    from_ms: u64,
    overdue: bool,
}

/// The route proof under way: to where, over which map, since when.
#[derive(Debug, Clone, Copy)]
struct Proof {
    id: u64,
    to: V2,
    map: [u64; 2],
}

pub(in crate::core) struct Plans {
    exec: Box<dyn Executor>,
    next_id: u64,
    /// The trajectory planner's work as flown, and the detour the grid
    /// planner holds.
    pub(in crate::core) flown: Flown,
    pub(super) held: Commit,
    /// For the router with the next job.
    orders: Orders,
    epoch: u64,
    ticket: Option<Ticket>,
    lag: Lag,
    ready: Option<Done>,
    /// What the plan flown was made for.
    made_for: Option<Purpose>,
    /// A plan is to be asked for as soon as none is under way.
    pub(super) due: bool,
    proof: Option<Proof>,
    /// A proof's answer: to where, what, and when it came.
    proven: Option<(V2, Option<bool>, u64)>,
}

impl Default for Plans {
    fn default() -> Self {
        Self {
            exec: Box::new(Inline::new()),
            next_id: 0,
            flown: Flown::default(),
            held: Commit::default(),
            orders: Orders::default(),
            epoch: 0,
            ticket: None,
            lag: Lag::default(),
            ready: None,
            made_for: None,
            due: false,
            proof: None,
            proven: None,
        }
    }
}

impl Plans {
    pub(in crate::core) fn run_on(&mut self, exec: Box<dyn Executor>) {
        *self = Self {
            exec,
            ..Self::default()
        };
    }

    /// Drop the routes both planners hold: no goal they plan, or another.
    pub(in crate::core) fn drop_routes(&mut self) {
        self.epoch += 1;
        self.forget();
    }

    /// Drop the routes without another goal: this one's is made without them.
    pub(super) fn forget(&mut self) {
        self.held.clear();
        self.flown.clear();
        self.orders.clear = true;
    }

    /// The FC's local estimate stepped by `d` while the vehicle stayed put.
    pub(in crate::core) fn shift(&mut self, d: [f32; 3]) {
        self.epoch += 1;
        for (o, s) in self.orders.shift.iter_mut().zip(d) {
            *o += s;
        }
        self.orders.clear = true;
        self.held.clear();
        self.flown.drop_route();
    }

    /// How far ahead of now the next plan starts, ms.
    pub(super) fn lead_ms(&self) -> u64 {
        self.lag.lead_ms()
    }

    /// A plan is under way.
    pub(super) fn busy(&self) -> bool {
        self.ticket.is_some()
    }

    /// No plan has been made yet for `purpose`: what is flown is for
    /// something else.
    pub(super) fn awaits(&self, purpose: Purpose) -> bool {
        self.made_for != Some(purpose)
    }

    fn submit(&mut self, clock: fn() -> u64, work: Work) -> u64 {
        self.next_id += 1;
        self.exec.submit(Job {
            id: self.next_id,
            clock,
            work,
        });
        self.next_id
    }

    /// Ask for the plan `job` for `goal`, starting `from_ms`.
    pub(super) fn ask(
        &mut self,
        clock: fn() -> u64,
        purpose: Purpose,
        goal: &Goal,
        job: PlanJob,
        now_ms: u64,
        from_ms: u64,
    ) {
        let id = self.submit(clock, Work::Plan(Box::new(job)));
        self.ticket = Some(Ticket {
            id,
            purpose,
            goal: [[goal.n, goal.e], [goal.vn, goal.ve]],
            sent_ms: now_ms,
            from_ms,
            overdue: false,
        });
    }

    pub(super) fn take_orders(&mut self) -> Orders {
        std::mem::take(&mut self.orders)
    }

    /// Take in what the executor has answered; how long each plan took.
    fn poll(&mut self, now_ms: u64) -> Option<f32> {
        let mut took = None;
        while let Some(done) = self.exec.poll() {
            match done.answer {
                Answer::Plan(_) => {
                    took = done.took_ms;
                    if let Some(t) = &self.ticket {
                        self.lag.took(now_ms.saturating_sub(t.sent_ms));
                    }
                    self.ready = Some(done);
                }
                Answer::Proof(p) => {
                    if let Some(asked) = self.proof.take_if(|a| a.id == done.id) {
                        self.proven = Some((asked.to, p, now_ms));
                    }
                }
            }
        }
        took
    }
}

impl Pilot {
    /// Make the plans on `exec` from now on.
    pub fn plan_on(&mut self, exec: Box<dyn Executor>) {
        self.plans.run_on(exec);
    }

    fn map_epoch(&self) -> [u64; 2] {
        [self.obstacles.epoch(), self.world.epoch()]
    }

    /// What a plan of a goal of `kind` is made for now.
    pub(super) fn purpose(&self, kind: GoalKind) -> Purpose {
        Purpose {
            owner: self.owner(),
            lease: self.auth.lease().map(|l| l.id),
            kind,
            traj: self.traj_flies(),
            epoch: self.plans.epoch,
            map: self.map_epoch(),
        }
    }

    /// Every tick: take the answers that are there, fly the plan if it still
    /// counts, and give up on one that is overdue.
    pub(super) fn take_plans(&mut self, now_ms: u64) {
        if let Some(ms) = self.plans.poll(now_ms) {
            self.timing.replan(ms);
        }
        let Some(t) = self.plans.ticket else {
            return;
        };
        if self.plans.ready.is_none() {
            if !t.overdue && now_ms.saturating_sub(t.sent_ms) > OVERDUE_MS {
                self.plan_overdue(t);
            }
            return;
        }
        let stands = !t.overdue && self.still_wanted(&t, now_ms);
        if stands && now_ms < t.from_ms {
            return;
        }
        let done = self.plans.ready.take();
        self.plans.ticket = None;
        match done.map(|d| (d.id, d.answer)) {
            Some((id, Answer::Plan(p))) if stands && id == t.id => {
                self.plans.made_for = Some(t.purpose);
                self.fly_planned(*p, &t, now_ms);
            }
            // Made for something that is gone: the next one is asked for at
            // once.
            _ => self.plans.due = true,
        }
    }

    /// The plan asked for by `t` was for what is flown now.
    fn still_wanted(&self, t: &Ticket, now_ms: u64) -> bool {
        let Some(g) = self.planned_goal(now_ms) else {
            return false;
        };
        let [at, vel] = t.goal;
        let gone_s = now_ms.saturating_sub(t.sent_ms) as f32 / 1000.0;
        let by_now = geo::add(at, geo::scale(vel, gone_s));
        self.purpose(g.kind) == t.purpose && geo::dist([g.n, g.e], by_now) <= GOAL_MOVED_M
    }

    fn plan_overdue(&mut self, t: Ticket) {
        tracing::warn!(target: "ados_pilot", id = t.id, waited_ms = OVERDUE_MS, "pilot_plan_overdue");
        self.plans.flown.committed.failed();
        self.plans.flown.last = Some(Outcome::Kept(ados_planning::PlanError::Timeout));
        self.plans.ticket = Some(Ticket { overdue: true, ..t });
    }

    /// Fly the plan answered. One that took time is first judged by where
    /// the vehicle is and what is seen now.
    fn fly_planned(&mut self, mut p: Planned, t: &Ticket, now_ms: u64) {
        if now_ms != t.sent_ms {
            if t.purpose.traj && p.vantage.is_none() {
                if p.flown.last != Some(Outcome::Blocked) {
                    self.join_traj(&mut p, now_ms);
                }
            } else {
                self.join_route(&mut p, now_ms);
            }
        }
        self.plans.flown = p.flown;
        self.plans.held = p.held;
        self.plan = p.plan;
        if let Some(out) = p.beside {
            self.shadow_traj(out, now_ms);
        }
        if let Some(c) = p.vantage {
            self.report_vantage(&c, now_ms);
        }
    }

    /// An answer about the route to a waypoint is there to be read.
    pub(super) fn proof_ready(&self, now_ms: u64) -> bool {
        self.plans
            .proven
            .is_some_and(|(_, _, at)| now_ms.saturating_sub(at) <= PROOF_KEPT_MS)
    }

    /// Whether any route joins `from` to `to` past what stands still
    /// ([`crate::planner::Router::connects`]); `None` until the answer is
    /// there: ask again.
    pub(super) fn route_joins(
        &mut self,
        from: V2,
        to: V2,
        need_m: f32,
        now_ms: u64,
    ) -> Option<Option<bool>> {
        let map = self.map_epoch();
        let kept = self.proof_ready(now_ms);
        let fresh = |p: (V2, Option<bool>, u64)| (kept && p.0 == to).then_some(p.1);
        if let Some(answer) = self.plans.proven.take().and_then(fresh) {
            return Some(answer);
        }
        if self.plans.proof.is_some_and(|p| p.map == map && p.to == to) {
            return None;
        }
        let work = Work::Prove {
            still: std::sync::Arc::clone(self.obstacles.still()),
            from,
            to,
            need_m,
            now_ms,
        };
        let id = self.plans.submit(self.mono_ns, work);
        self.plans.proof = Some(Proof { id, to, map });
        // Answered in place, or on a later tick.
        self.plans.poll(now_ms);
        self.plans.proven.take().map(|p| p.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lead_follows_how_long_plans_take() {
        let mut l = Lag::default();
        assert_eq!(l.lead_ms(), 0);
        l.took(100);
        l.took(40);
        assert_eq!(l.lead_ms(), 100);
        for _ in 0..8 {
            l.took(40);
        }
        assert_eq!(l.lead_ms(), 40, "one slow plan is forgotten");
        l.took(5_000);
        assert_eq!(l.lead_ms(), OVERDUE_MS);
    }
}
