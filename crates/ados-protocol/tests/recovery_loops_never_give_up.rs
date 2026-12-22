//! No recovery loop in the workspace waits longer after each failure.
//!
//! The agent's services recover resources on their own board: a peer daemon's
//! socket, a serial device, a radio. A wait that grows with the failures leaves
//! the vehicle without the resource longest exactly after a long outage, so
//! every such loop takes a fixed pace from [`ados_protocol::retry`]. This scans
//! the production sources of every crate for a wait that multiplies itself, or
//! one raised to an attempt count.

mod source_scan;

use source_scan::{production_code, slashed, workspace_sources};

/// Sources allowed to grow a wait, each with the reason it is not a recovery
/// loop on the vehicle.
const BOUNDED_CLIENTS: &[&str] = &[
    // A release download from a shared remote server: a few attempts with a
    // person watching, then a reported failure.
    "ados-installer/src/steps/fetch_binaries/download.rs",
];

/// Loops that must be among the scanned sources, so a moved file or a scan that
/// skips a crate cannot pass by looking at nothing.
const MUST_SCAN: &[&str] = &[
    "ados-pilot/src/events.rs",
    "ados-pilot/src/router_state.rs",
    "ados-sensorhub-service/src/link.rs",
    "ados-protocol/src/ipc/supervise.rs",
];

/// Name parts that mark a variable as a wait between attempts.
const WAIT_NAMES: &[&str] = &[
    "backoff", "delay", "wait", "pause", "retry", "sleep", "interval", "pace",
];

/// Name parts that mark a variable as a count of attempts.
const ATTEMPT_NAMES: &[&str] = &["attempt", "tries", "retries", "fail"];

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn named(name: &str, parts: &[&str]) -> bool {
    let name = name.to_ascii_lowercase();
    parts.iter().any(|p| name.contains(p))
}

/// The statement with its line comments and whitespace removed.
fn condensed(statement: &str) -> String {
    statement
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// Whether `code` (condensed) contains `name` as a whole identifier followed by
/// a multiplication.
fn multiplies(code: &str, name: &str) -> bool {
    code.match_indices(name).any(|(i, _)| {
        let whole = !code[..i].chars().next_back().is_some_and(is_ident);
        let after = &code[i + name.len()..];
        whole
            && ["*", "<<", ".saturating_mul(", ".checked_mul(", ".mul_f"]
                .iter()
                .any(|op| after.starts_with(op))
    })
}

/// Whether one statement makes a wait grow.
fn grows_a_wait(statement: &str) -> bool {
    let code = condensed(statement);
    // `wait = wait * 2`, `wait *= 2`, `wait = min(wait * 2, MAX)`.
    let assigns = code.match_indices('=').any(|(i, _)| {
        let (left, right) = (&code[..i], &code[i + 1..]);
        if right.starts_with('=') || left.ends_with(['=', '!', '<', '>']) {
            return false;
        }
        let (target, compound) = match left.strip_suffix('*') {
            Some(t) => (t, true),
            None => (left, false),
        };
        let name = &target[target.rfind(|c| !is_ident(c)).map_or(0, |at| {
            at + target[at..].chars().next().map_or(1, char::len_utf8)
        })..];
        named(name, WAIT_NAMES) && (compound || multiplies(right, name))
    });
    // `Duration::from_secs(2u64.pow(attempt))`, `base * (1 << failures)`.
    let powers = code.contains("Duration")
        && ["pow(", "<<"].iter().any(|op| {
            code.split(op).skip(1).any(|after| {
                let exponent: String = after.chars().take_while(|c| *c != ')').collect();
                named(&exponent, ATTEMPT_NAMES)
            })
        });
    assigns || powers
}

/// The growing waits in one source's production code.
fn growing_waits(code: &str) -> Vec<String> {
    code.split([';', '{', '}'])
        .filter(|s| grows_a_wait(s))
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn no_recovery_loop_grows_its_wait() {
    let mut scanned = Vec::new();
    let mut offenders = Vec::new();
    for file in workspace_sources() {
        let Some(code) = production_code(&file) else {
            continue;
        };
        let path = slashed(&file);
        if !BOUNDED_CLIENTS.iter().any(|b| path.ends_with(b)) {
            for hit in growing_waits(&code) {
                offenders.push(format!("{path}: {hit}"));
            }
        }
        scanned.push(path);
    }
    for must in MUST_SCAN {
        assert!(
            scanned.iter().any(|p| p.ends_with(must)),
            "{must} was not scanned"
        );
    }
    assert!(
        offenders.is_empty(),
        "these waits grow with each failure; take a fixed pace from ados_protocol::retry:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_scan_recognises_a_growing_wait() {
    for ladder in [
        "backoff = (backoff * 2).min(MAX_BACKOFF)",
        "*delay = std::cmp::min(\n    MAX, // cap\n    *delay * 2,\n)",
        "retry_wait *= 2",
        "self.delay = self.delay.saturating_mul(2)",
        "let d = Duration::from_millis(100 * 2u64.pow(attempt))",
        "tokio::time::sleep(Duration::from_secs(1 << failures)).await",
    ] {
        assert!(grows_a_wait(ladder), "missed: {ladder}");
    }
    for fixed in [
        "tokio::time::sleep(LOCAL_SOCKET.wait()).await",
        "let deadline = start + RETRY_INTERVAL * 2",
        "let backoff = OS_STATE.wait()",
        "if wait == other * 2",
        "let mask = Duration::from_millis(5).as_millis() << shift",
    ] {
        assert!(!grows_a_wait(fixed), "false alarm: {fixed}");
    }
}
