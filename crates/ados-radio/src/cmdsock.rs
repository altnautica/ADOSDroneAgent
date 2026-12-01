//! Operator command socket for the live radio knobs.
//!
//! The data plane's FEC ratio, MCS index, TX power, and the auto/manual link
//! tier are operator-facing knobs the REST layer drives. When the native radio
//! is the running transmit plane the REST handler has no Python manager to call,
//! so it forwards each knob change to this socket instead; the running service
//! applies it to the live [`RadioProcesses`] (and, for the tier toggle, to the
//! adaptive controller).
//!
//! Wire protocol (mirrors the supervisor control socket): one newline-terminated
//! JSON request, one newline-terminated JSON response per connection, then the
//! server closes.
//!
//! ```text
//! {"op":"set_fec","fec_k":8,"fec_n":12}
//!     -> {"ok":true,"fec_k":8,"fec_n":12}
//! {"op":"set_mcs","mcs_index":3}
//!     -> {"ok":true,"mcs_index":3}
//! {"op":"set_tx_power","tx_power_dbm":10}
//!     -> {"ok":true,"effective_dbm":10}   (effective can ramp UP from a
//!        rejected low request, never past the ceiling; null when no in-budget
//!        step was accepted)
//! {"op":"set_tier","mode":"auto"}
//!     -> {"ok":true,"mode":"auto","adaptive_bitrate_enabled":true}
//! {"op":"set_tier","mode":"manual","mcs_index":3,"fec_k":8,"fec_n":10}
//!     -> {"ok":true,"mode":"manual","mcs_index":3,"fec_k":8,"fec_n":10}
//! {"op":"set_preset","preset":"balanced"}
//!     -> {"ok":true,"preset":"balanced","mcs_index":3,"fec_k":8,"fec_n":12}
//! {"op":"status"}
//!     -> {"ok":true,"fec_k":..,"fec_n":..,"mcs_index":..,
//!         "adaptive_bitrate_enabled":..}
//! ```
//!
//! A failed apply (an invalid ratio/index, or a respawn failure) replies
//! `{"ok":false,"error":"..."}` and leaves the running tunables unchanged, so the
//! REST layer can surface the error and fall back to persisting the operator's
//! preference. The socket only mutates the radio it owns; it never round-trips
//! the on-disk config (the REST layer owns persistence).

#[cfg(unix)]
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
use std::sync::Arc;

#[cfg(unix)]
use ados_protocol::ipc::{bind_command_socket, serve_rpc};
#[cfg(unix)]
use serde::Deserialize;
#[cfg(unix)]
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::process::RadioProcesses;

/// Cap on a single request line so a malformed client can't grow the buffer.
#[cfg(unix)]
const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Sentinel for "no power applied yet" in [`TxPowerState::effective`].
const NO_EFFECTIVE_POWER: i8 = i8::MIN;

/// The TX power the operator asked for and the power the driver last accepted.
///
/// Process-lifetime, like the adaptive flag: it outlives every radio respawn, so
/// a live change survives a watchdog kill (the next bring-up applies the
/// requested value, not the boot config) and the heartbeat reports the power the
/// radio is actually running rather than the value it came up with.
///
/// It also owns the power budget: no request outside
/// [`TX_POWER_MIN_DBM`]`..=tx_power_max_dbm` is ever recorded or applied, so a
/// socket client or a hand-edited config cannot drive the adapter past the
/// configured ceiling.
#[derive(Debug)]
pub struct TxPowerState {
    requested: AtomicI8,
    effective: AtomicI8,
    max_dbm: i8,
}

/// The lowest TX power the radio accepts, matching the REST route's floor.
pub const TX_POWER_MIN_DBM: i8 = 1;

impl TxPowerState {
    /// Start from the configured power, held inside `1..=max_dbm`, with nothing
    /// applied yet.
    pub fn new(requested_dbm: i8, max_dbm: i8) -> Self {
        let max_dbm = max_dbm.max(TX_POWER_MIN_DBM);
        Self {
            requested: AtomicI8::new(requested_dbm.clamp(TX_POWER_MIN_DBM, max_dbm)),
            effective: AtomicI8::new(NO_EFFECTIVE_POWER),
            max_dbm,
        }
    }

    /// The configured power ceiling.
    pub fn max_dbm(&self) -> i8 {
        self.max_dbm
    }

    /// True when `dbm` lies inside the power budget.
    pub fn admits(&self, dbm: i8) -> bool {
        (TX_POWER_MIN_DBM..=self.max_dbm).contains(&dbm)
    }

    /// The operator's requested power: what every bring-up and PHY recovery
    /// applies.
    pub fn requested(&self) -> i8 {
        self.requested.load(Ordering::Relaxed)
    }

    /// The power the driver last accepted, or `None` before any apply succeeded.
    pub fn effective(&self) -> Option<i8> {
        match self.effective.load(Ordering::Relaxed) {
            NO_EFFECTIVE_POWER => None,
            dbm => Some(dbm),
        }
    }

    /// Record a new operator request.
    pub fn record_request(&self, dbm: i8) {
        self.requested.store(dbm, Ordering::Relaxed);
    }

    /// Record the outcome of an apply. `None` (every ramp step rejected) leaves
    /// the previous effective power, which is still what the radio runs.
    pub fn record_applied(&self, effective: Option<i8>) {
        if let Some(dbm) = effective {
            self.effective.store(dbm, Ordering::Relaxed);
        }
    }
}

/// The shared radio state the command handlers mutate: the live process group
/// (for the FEC/MCS/TX-power/manual-tier knobs), the adaptive-controller enable
/// flag (for the auto/manual toggle), the TX power record, and the operating
/// posture the TX-power apply runs under. The flag and the power record
/// outlive a single radio bring-up; the `proc` handle is the current
/// bring-up's group.
#[derive(Clone)]
pub struct CmdState {
    pub proc: Arc<Mutex<RadioProcesses>>,
    pub adaptive_enabled: Arc<AtomicBool>,
    pub tx_power: Arc<TxPowerState>,
    /// The resolved regulatory posture: `true` under unrestricted.
    pub unrestricted: bool,
}

#[cfg(unix)]
#[derive(Debug, Deserialize)]
struct Request {
    op: String,
    #[serde(default)]
    fec_k: Option<u8>,
    #[serde(default)]
    fec_n: Option<u8>,
    #[serde(default)]
    mcs_index: Option<u8>,
    #[serde(default)]
    tx_power_dbm: Option<i8>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    preset: Option<String>,
}

/// Bind the command socket and serve one-shot requests until the listener errors.
/// Run as its own task from the service main loop. The shared helper owns the
/// create-dir / remove-stale / bind / chmod (0660; root-owned, the api service
/// runs as root on target) hygiene. Each connection is one newline-terminated
/// request -> one newline-terminated response (the trailing newline is added by
/// the shared serve loop; the handler returns the response body).
#[cfg(unix)]
pub async fn serve(state: CmdState, sock_path: &Path) -> std::io::Result<()> {
    let listener = bind_command_socket(sock_path, 0o660)?;
    tracing::info!(path = %sock_path.display(), "wfb command socket listening");

    serve_rpc(listener, MAX_REQUEST_BYTES, move |req: Vec<u8>| {
        let state = state.clone();
        async move {
            let resp = dispatch(&req, &state).await;
            serde_json::to_vec(&resp)
                .unwrap_or_else(|_| br#"{"ok":false,"error":"E_ENCODE"}"#.to_vec())
        }
    })
    .await;
    Ok(())
}

/// Non-unix twin of [`serve`]: the wfb command socket is a unix socket.
#[cfg(not(unix))]
pub async fn serve(_state: CmdState, _sock_path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "unix sockets are unavailable on this platform",
    ))
}

/// A request that has been parsed + field-validated and is ready to apply to
/// the radio. Parsing this OUT of the raw bytes is pure (no radio access), so
/// every malformed-request rejection happens before the service ever locks the
/// process group.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Command {
    SetFec {
        fec_k: u8,
        fec_n: u8,
    },
    SetMcs {
        mcs_index: u8,
    },
    SetTxPower {
        tx_power_dbm: i8,
    },
    /// Re-arm the adaptive controller (it resumes stepping FEC on link quality).
    TierAuto,
    /// Hold the controller off and pin the operator's trio onto the data plane.
    TierManual {
        mcs_index: u8,
        fec_k: u8,
        fec_n: u8,
    },
    /// Apply a named link preset's `(mcs, fec_k, fec_n)` trio to the live data
    /// plane. Unlike [`Command::TierManual`] it does NOT disable the adaptive
    /// controller: the preset sets the base trio and an armed controller keeps
    /// stepping FEC from there. The preset name is validated at parse time.
    SetPreset {
        preset: String,
    },
    Status,
}

/// The outcome of parsing a request line: an apply-ready [`Command`], or a
/// terminal response for a malformed/unknown request (so the caller can reply
/// without touching the radio).
#[cfg(unix)]
enum Parsed {
    Cmd(Command),
    Reply(Value),
}

/// Parse + field-validate one request line. Pure: no radio access, no I/O, fully
/// unit-testable. A bad-JSON / missing-field / unknown-op request resolves to a
/// terminal [`Parsed::Reply`]; a well-formed request resolves to a [`Command`].
/// Numeric range validation (FEC ratio, MCS range) is deferred to the setters so
/// the error vocabulary stays identical to the packaged manager's.
#[cfg(unix)]
fn parse_command(line: &[u8]) -> Parsed {
    let req: Request = match serde_json::from_slice(line) {
        Ok(r) => r,
        Err(e) => {
            return Parsed::Reply(json!({"ok": false, "error": format!("E_BAD_REQUEST: {e}")}))
        }
    };
    match req.op.as_str() {
        "set_fec" => match (req.fec_k, req.fec_n) {
            (Some(fec_k), Some(fec_n)) => Parsed::Cmd(Command::SetFec { fec_k, fec_n }),
            _ => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_FEC"})),
        },
        "set_mcs" => match req.mcs_index {
            Some(mcs_index) => Parsed::Cmd(Command::SetMcs { mcs_index }),
            None => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_MCS"})),
        },
        "set_tx_power" => match req.tx_power_dbm {
            Some(tx_power_dbm) => Parsed::Cmd(Command::SetTxPower { tx_power_dbm }),
            None => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_TX_POWER"})),
        },
        "set_tier" => match req.mode.as_deref() {
            Some("auto") => Parsed::Cmd(Command::TierAuto),
            Some("manual") => match (req.mcs_index, req.fec_k, req.fec_n) {
                (Some(mcs_index), Some(fec_k), Some(fec_n)) => Parsed::Cmd(Command::TierManual {
                    mcs_index,
                    fec_k,
                    fec_n,
                }),
                _ => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_MANUAL_TIER"})),
            },
            Some(other) => {
                Parsed::Reply(json!({"ok": false, "error": format!("E_BAD_TIER_MODE: {other}")}))
            }
            None => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_TIER_MODE"})),
        },
        "set_preset" => match req.preset.as_deref() {
            // The preset name is validated here against the pure preset table so
            // an unknown name is rejected before the radio is ever locked.
            Some(p) if crate::config::link_preset_trio(p).is_some() => {
                Parsed::Cmd(Command::SetPreset {
                    preset: p.to_string(),
                })
            }
            Some(_) => Parsed::Reply(json!({"ok": false, "error": "E_BAD_PRESET"})),
            None => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_PRESET"})),
        },
        "status" => Parsed::Cmd(Command::Status),
        other => Parsed::Reply(json!({"ok": false, "error": format!("E_UNKNOWN_OP: {other}")})),
    }
}

/// Parse + route one request to the radio state. The parse half is pure (covered
/// by the `parse_command` tests); the apply half locks the live process group,
/// which forks `wfb_tx`, so it is covered on-rig + by the `process.rs` setter
/// tests rather than here.
#[cfg(unix)]
async fn dispatch(line: &[u8], state: &CmdState) -> Value {
    let cmd = match parse_command(line) {
        Parsed::Cmd(c) => c,
        Parsed::Reply(v) => return v,
    };
    apply(cmd, state).await
}

/// Apply a validated command to the live radio + adaptive controller.
///
/// The auto/manual tier toggle flips the enable flag BEFORE the manual trio is
/// applied so the controller does not race the pinned values back on its next
/// tick.
#[cfg(unix)]
async fn apply(cmd: Command, state: &CmdState) -> Value {
    match cmd {
        Command::SetFec { fec_k, fec_n } => {
            if state.proc.lock().await.set_fec(fec_k, fec_n).await {
                json!({"ok": true, "fec_k": fec_k, "fec_n": fec_n})
            } else {
                json!({"ok": false, "error": "E_SET_FEC_FAILED"})
            }
        }
        Command::SetMcs { mcs_index } => {
            if state.proc.lock().await.set_mcs(mcs_index).await {
                json!({"ok": true, "mcs_index": mcs_index})
            } else {
                json!({"ok": false, "error": "E_SET_MCS_FAILED"})
            }
        }
        Command::SetTxPower { tx_power_dbm } => {
            let proc = state.proc.clone();
            set_tx_power_cmd(
                &state.tx_power,
                state.unrestricted,
                tx_power_dbm,
                |dbm, max_dbm, unrestricted| async move {
                    proc.lock()
                        .await
                        .apply_tx_power(dbm, max_dbm, unrestricted)
                        .await
                },
            )
            .await
        }
        Command::TierAuto => {
            state.adaptive_enabled.store(true, Ordering::Relaxed);
            json!({"ok": true, "mode": "auto", "adaptive_bitrate_enabled": true})
        }
        Command::TierManual {
            mcs_index,
            fec_k,
            fec_n,
        } => {
            // Disable the controller first so it does not contend with the pin.
            state.adaptive_enabled.store(false, Ordering::Relaxed);
            if state
                .proc
                .lock()
                .await
                .set_manual_tier(mcs_index, fec_k, fec_n)
                .await
            {
                json!({"ok": true, "mode": "manual", "mcs_index": mcs_index, "fec_k": fec_k, "fec_n": fec_n})
            } else {
                json!({"ok": false, "error": "E_SET_MANUAL_TIER_FAILED"})
            }
        }
        Command::SetPreset { preset } => {
            // Resolve the named preset to its trio and pin it on the data plane in
            // one respawn. The adaptive flag is left untouched (the preset is the
            // base trio an armed controller steps from). The name is parse-time
            // validated, so the None arm is unreachable but stays defensive.
            match crate::config::link_preset_trio(&preset) {
                Some((mcs, fec_k, fec_n)) => {
                    if state
                        .proc
                        .lock()
                        .await
                        .set_manual_tier(mcs, fec_k, fec_n)
                        .await
                    {
                        json!({"ok": true, "preset": preset, "mcs_index": mcs, "fec_k": fec_k, "fec_n": fec_n})
                    } else {
                        json!({"ok": false, "error": "E_SET_PRESET_FAILED"})
                    }
                }
                None => json!({"ok": false, "error": "E_BAD_PRESET"}),
            }
        }
        Command::Status => {
            let (fec_k, fec_n, mcs) = {
                let p = state.proc.lock().await;
                let (k, n) = p.data_fec();
                (k, n, p.data_mcs())
            };
            json!({
                "ok": true,
                "fec_k": fec_k,
                "fec_n": fec_n,
                "mcs_index": mcs,
                "adaptive_bitrate_enabled": state.adaptive_enabled.load(Ordering::Relaxed),
            })
        }
    }
}

/// The `set_tx_power` arm: enforce the budget (any client of this socket
/// reaches the adapter through here, not only the REST route), record the
/// request, run `apply(dbm, max_dbm, unrestricted)` against the live adapter,
/// and record what the driver accepted.
///
/// TX power retunes the live adapter in place (no respawn). A driver that
/// accepts no in-budget ramp step yields null; the REST layer still persists
/// the operator's preference on that path. The request is recorded either way
/// so every later bring-up applies it.
#[cfg(unix)]
async fn set_tx_power_cmd<F, Fut>(
    tx_power: &TxPowerState,
    unrestricted: bool,
    tx_power_dbm: i8,
    apply: F,
) -> Value
where
    F: FnOnce(i8, i8, bool) -> Fut,
    Fut: Future<Output = Option<i8>>,
{
    if !tx_power.admits(tx_power_dbm) {
        return json!({
            "ok": false,
            "error": "E_TX_POWER_RANGE",
            "min": TX_POWER_MIN_DBM,
            "max": tx_power.max_dbm(),
        });
    }
    tx_power.record_request(tx_power_dbm);
    let effective = apply(tx_power_dbm, tx_power.max_dbm(), unrestricted).await;
    tx_power.record_applied(effective);
    json!({"ok": true, "effective_dbm": effective})
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    /// The socket arm over a scripted `iw` runner: a low request the driver
    /// rejects must never be retried above the ceiling (`max * 100` mBm).
    #[tokio::test]
    async fn set_tx_power_never_sets_above_the_ceiling() {
        let state = TxPowerState::new(1, 3);
        let io = crate::adapter::ScriptedTxPower::new(None, Some(20.0));
        let v = set_tx_power_cmd(&state, false, 1, |dbm, max_dbm, unrestricted| {
            crate::adapter::apply_tx_power_with(&io, "wlan1", dbm, max_dbm, unrestricted)
        })
        .await;
        assert_eq!(v, json!({"ok": true, "effective_dbm": null}));
        assert!(io.max_requested() <= 3 * 100);
        assert_eq!(io.set_calls.load(Ordering::Relaxed), 1);
        assert_eq!(state.effective(), None);

        // A request above the ceiling never reaches the runner.
        let v = set_tx_power_cmd(&state, false, 5, |dbm, max_dbm, unrestricted| {
            crate::adapter::apply_tx_power_with(&io, "wlan1", dbm, max_dbm, unrestricted)
        })
        .await;
        assert_eq!(v["error"], "E_TX_POWER_RANGE");
        assert_eq!(io.set_calls.load(Ordering::Relaxed), 1);
    }

    /// The request always moves (every later bring-up applies it); the reported
    /// power moves only when the driver accepted a value, because a fully
    /// rejected set leaves the radio on its previous power.
    #[test]
    fn tx_power_state_reports_what_the_driver_accepted() {
        let s = TxPowerState::new(5, 15);
        assert_eq!(s.requested(), 5);
        assert_eq!(s.effective(), None);
        s.record_applied(Some(5));
        assert_eq!(s.effective(), Some(5));

        s.record_request(12);
        s.record_applied(None);
        assert_eq!(s.requested(), 12);
        assert_eq!(s.effective(), Some(5));

        s.record_applied(Some(12));
        assert_eq!(s.effective(), Some(12));
    }

    /// The power budget is `1..=tx_power_max_dbm`, and a boot request outside it
    /// is pulled inside rather than applied.
    #[test]
    fn tx_power_stays_inside_the_configured_budget() {
        let s = TxPowerState::new(30, 15);
        assert_eq!(s.requested(), 15);
        assert!(!s.admits(0));
        assert!(s.admits(1));
        assert!(s.admits(15));
        assert!(!s.admits(16));
        assert!(!s.admits(-5));
        assert_eq!(TxPowerState::new(-3, 15).requested(), 1);
    }

    /// Extract the early-reply `Value` from a parse, or panic if the parse
    /// produced an apply-ready command instead.
    fn reply(line: &[u8]) -> Value {
        match parse_command(line) {
            Parsed::Reply(v) => v,
            Parsed::Cmd(c) => panic!("expected an early reply, got command {c:?}"),
        }
    }

    /// Extract the apply-ready `Command`, or panic if the parse produced an
    /// early reply.
    fn cmd(line: &[u8]) -> Command {
        match parse_command(line) {
            Parsed::Cmd(c) => c,
            Parsed::Reply(v) => panic!("expected a command, got reply {v}"),
        }
    }

    #[test]
    fn bad_json_is_rejected_before_any_radio_access() {
        // A malformed line never becomes a Command, so the service replies
        // without ever locking the process group.
        let v = reply(b"not json");
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().starts_with("E_BAD_REQUEST"));
    }

    #[test]
    fn unknown_op_is_rejected() {
        let v = reply(br#"{"op":"frob"}"#);
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().starts_with("E_UNKNOWN_OP"));
    }

    #[test]
    fn set_fec_requires_both_shards() {
        // Missing fec_n → early reply (not a Command), so no respawn is risked on
        // a half-specified ratio.
        assert_eq!(
            reply(br#"{"op":"set_fec","fec_k":8}"#)["error"],
            "E_MISSING_FEC"
        );
        assert_eq!(
            reply(br#"{"op":"set_fec","fec_n":12}"#)["error"],
            "E_MISSING_FEC"
        );
        // Both present → an apply-ready SetFec carrying the ratio verbatim. Range
        // validation is the setter's job (so the error vocabulary matches Python).
        assert_eq!(
            cmd(br#"{"op":"set_fec","fec_k":8,"fec_n":12}"#),
            Command::SetFec {
                fec_k: 8,
                fec_n: 12
            }
        );
    }

    #[test]
    fn set_mcs_requires_the_index() {
        assert_eq!(reply(br#"{"op":"set_mcs"}"#)["error"], "E_MISSING_MCS");
        assert_eq!(
            cmd(br#"{"op":"set_mcs","mcs_index":3}"#),
            Command::SetMcs { mcs_index: 3 }
        );
    }

    #[test]
    fn set_tx_power_requires_the_dbm() {
        assert_eq!(
            reply(br#"{"op":"set_tx_power"}"#)["error"],
            "E_MISSING_TX_POWER"
        );
        assert_eq!(
            cmd(br#"{"op":"set_tx_power","tx_power_dbm":10}"#),
            Command::SetTxPower { tx_power_dbm: 10 }
        );
    }

    #[test]
    fn set_tier_auto_parses_with_no_trio() {
        // The auto toggle needs no other fields; it re-arms the controller.
        assert_eq!(
            cmd(br#"{"op":"set_tier","mode":"auto"}"#),
            Command::TierAuto
        );
    }

    #[test]
    fn set_tier_manual_requires_the_full_trio() {
        // A partial trio is rejected before the radio is touched.
        assert_eq!(
            reply(br#"{"op":"set_tier","mode":"manual","mcs_index":3}"#)["error"],
            "E_MISSING_MANUAL_TIER"
        );
        assert_eq!(
            reply(br#"{"op":"set_tier","mode":"manual","mcs_index":3,"fec_k":8}"#)["error"],
            "E_MISSING_MANUAL_TIER"
        );
        // The complete trio parses verbatim; range checks land in the setter.
        assert_eq!(
            cmd(br#"{"op":"set_tier","mode":"manual","mcs_index":5,"fec_k":8,"fec_n":10}"#),
            Command::TierManual {
                mcs_index: 5,
                fec_k: 8,
                fec_n: 10
            }
        );
    }

    #[test]
    fn set_tier_unknown_or_missing_mode_is_rejected() {
        assert!(reply(br#"{"op":"set_tier","mode":"turbo"}"#)["error"]
            .as_str()
            .unwrap()
            .starts_with("E_BAD_TIER_MODE"));
        assert_eq!(
            reply(br#"{"op":"set_tier"}"#)["error"],
            "E_MISSING_TIER_MODE"
        );
    }

    #[test]
    fn status_parses_to_the_status_command() {
        assert_eq!(cmd(br#"{"op":"status"}"#), Command::Status);
    }

    #[test]
    fn set_preset_accepts_each_known_preset() {
        for name in ["conservative", "balanced", "aggressive"] {
            let line = format!(r#"{{"op":"set_preset","preset":"{name}"}}"#);
            assert_eq!(
                cmd(line.as_bytes()),
                Command::SetPreset {
                    preset: name.to_string()
                }
            );
        }
    }

    #[test]
    fn set_preset_rejects_unknown_and_missing_before_radio_access() {
        // An unknown preset name is rejected at parse time (no radio lock).
        assert_eq!(
            reply(br#"{"op":"set_preset","preset":"turbo"}"#)["error"],
            "E_BAD_PRESET"
        );
        assert_eq!(
            reply(br#"{"op":"set_preset"}"#)["error"],
            "E_MISSING_PRESET"
        );
    }

    #[test]
    fn an_empty_line_is_a_bad_request_not_a_panic() {
        // The framing strips the trailing newline before dispatch, so the
        // handler can hand an empty slice to the parser (EOF before any byte).
        // It must be a clean E_BAD_REQUEST, never a panic.
        let v = reply(b"");
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().starts_with("E_BAD_REQUEST"));
    }
}
