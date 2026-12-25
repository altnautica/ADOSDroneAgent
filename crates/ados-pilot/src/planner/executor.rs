//! Where the planners' jobs are run. The pilot is given one
//! ([`crate::core::Pilot::plan_on`]) and never waits for it: it sends a job,
//! goes on, and looks for the answer on later ticks. [`Inline`], the default,
//! answers within the call, so a simulated or a tested flight is the same
//! every time; the service on a real vehicle uses a [`Worker`].

use std::collections::VecDeque;
use std::sync::mpsc;

use super::engine::{Done, Engine, Job};

pub trait Executor: Send {
    /// Take a job; never blocks for its answer.
    fn submit(&mut self, job: Job);

    /// The next answer that is ready, in the order of the jobs.
    fn poll(&mut self) -> Option<Done>;
}

/// Plans in place, within [`Executor::submit`].
#[derive(Default)]
pub struct Inline {
    engine: Engine,
    done: VecDeque<Done>,
}

impl Inline {
    pub fn new() -> Self {
        Self {
            engine: Engine::new(),
            done: VecDeque::new(),
        }
    }
}

impl Executor for Inline {
    fn submit(&mut self, job: Job) {
        self.done.push_back(self.engine.run(job));
    }

    fn poll(&mut self) -> Option<Done> {
        self.done.pop_front()
    }
}

/// Plans on a thread of its own. The channels are unbounded and never block
/// the sender; the pilot has at most one plan and one proof under way.
pub struct Worker {
    jobs: mpsc::Sender<Job>,
    done: mpsc::Receiver<Done>,
}

impl Worker {
    /// Start the thread `pilot-planner`; it ends when the worker is dropped.
    pub fn spawn() -> std::io::Result<Self> {
        let (jobs, todo) = mpsc::channel::<Job>();
        let (answer, done) = mpsc::channel();
        // A panic here ends the process like any other (release builds abort):
        // systemd restarts the pilot and the router's pilot-loss mode covers it.
        std::thread::Builder::new()
            .name("pilot-planner".into())
            .spawn(move || {
                let mut engine = Engine::new();
                while let Ok(job) = todo.recv() {
                    if answer.send(engine.run(job)).is_err() {
                        return;
                    }
                }
            })?;
        Ok(Self { jobs, done })
    }
}

impl Executor for Worker {
    fn submit(&mut self, job: Job) {
        // Refused only by a thread that is gone, and the process with it.
        let _ = self.jobs.send(job);
    }

    fn poll(&mut self) -> Option<Done> {
        self.done.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::obstacles::Obstacles;
    use crate::planner::{Answer, Scene, Work};

    #[test]
    fn the_worker_answers_as_a_plan_made_in_place_does() {
        let mut o = Obstacles::new();
        o.grid_mut().reset([0.0, 0.0]);
        o.grid_mut().transform();
        let job = |id, to| Job {
            id,
            clock: || 0,
            work: Work::Prove {
                still: Arc::clone(&o.grid),
                from: [0.0, 0.0],
                to,
                need_m: 1.0,
                now_ms: 0,
            },
        };
        let mut inline = Inline::new();
        let mut worker = Worker::spawn().unwrap();
        for (id, to) in [(1, [5.0, 0.0]), (2, [500.0, 0.0])] {
            inline.submit(job(id, to));
            worker.submit(job(id, to));
            let here = inline.poll().unwrap();
            let there = worker.done.recv_timeout(Duration::from_secs(20)).unwrap();
            let (Answer::Proof(a), Answer::Proof(b)) = (here.answer, there.answer) else {
                panic!("a proof is answered with a proof");
            };
            assert_eq!((here.id, a), (there.id, b));
        }
        assert!(worker.poll().is_none());
    }

    #[test]
    fn a_map_under_a_plan_is_shared_and_never_changes() {
        let mut o = Obstacles::new();
        o.rebuild([0.0, 0.0], 0);
        let scene = Scene::of(&o, None, 0);
        assert!(Arc::ptr_eq(&scene.grid, &o.grid), "not copied");
        let had = scene.grid.clearance([3.0, 0.0]);
        // The next map is built beside it, not in it.
        o.grid_mut().mark([3.0, 0.0]);
        o.grid_mut().transform();
        o.rebuild([1.0, 0.0], 200);
        assert_eq!(scene.grid.clearance([3.0, 0.0]), had);
        assert!(!Arc::ptr_eq(&scene.grid, &o.grid));
        // With no plan on it a rebuild takes no new memory.
        drop(scene);
        let at = Arc::as_ptr(&o.grid);
        o.rebuild([1.0, 0.0], 400);
        assert_eq!(at, Arc::as_ptr(&o.grid));
    }
}
