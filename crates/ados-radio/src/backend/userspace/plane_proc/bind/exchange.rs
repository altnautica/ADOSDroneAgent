//! The ground's half of the bind exchange with the drone's bind server, over
//! CRLF-terminated lines with tab-separated fields: `VERSION` answered
//! `OK<TAB>version`, then `BIND<TAB><bundle>` answered `OK` or
//! `ERR<TAB>reason`.

/// How the exchange ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The drone took the key; what it answered `VERSION` with.
    Accepted(String),
    /// The drone refused, with its reason.
    Refused(String),
    /// An answer that is not the protocol, at this step.
    Unexpected(&'static str),
}

/// What to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Send(Vec<u8>),
    Done(Outcome),
}

#[derive(Debug)]
enum Phase {
    Version,
    Bind { version: String },
    Finished,
}

/// The exchange, fed one received line at a time.
#[derive(Debug)]
pub struct Exchange {
    bundle: String,
    phase: Phase,
}

fn line(text: &str) -> Vec<u8> {
    format!("{text}\r\n").into_bytes()
}

/// Status and the rest of a reply, split at the first tab.
fn split(reply: &str) -> (&str, Option<&str>) {
    match reply.split_once('\t') {
        Some((s, rest)) => (s.trim(), Some(rest)),
        None => (reply.trim(), None),
    }
}

fn refused_or_unexpected(status: &str, detail: Option<&str>, step: &'static str) -> Outcome {
    if status == "ERR" {
        let reason = detail.map(str::trim).filter(|d| !d.is_empty());
        Outcome::Refused(reason.unwrap_or("no reason given").to_owned())
    } else {
        Outcome::Unexpected(step)
    }
}

impl Exchange {
    /// The exchange for `bundle` and the first line to send.
    pub fn start(bundle: String) -> (Self, Vec<u8>) {
        let ex = Self {
            bundle,
            phase: Phase::Version,
        };
        (ex, line("VERSION"))
    }

    /// The step `phase` is waiting on, for a timeout report.
    pub fn waiting_on(&self) -> &'static str {
        match self.phase {
            Phase::Version => "VERSION",
            Phase::Bind { .. } | Phase::Finished => "BIND",
        }
    }

    /// Take one received line (without its terminator).
    pub fn on_line(&mut self, reply: &str) -> Step {
        let (status, detail) = split(reply);
        match std::mem::replace(&mut self.phase, Phase::Finished) {
            Phase::Version if status == "OK" => {
                self.phase = Phase::Bind {
                    version: detail.unwrap_or_default().to_owned(),
                };
                Step::Send(line(&format!("BIND\t{}", self.bundle)))
            }
            Phase::Version => Step::Done(refused_or_unexpected(status, detail, "VERSION")),
            Phase::Bind { version } if status == "OK" => Step::Done(Outcome::Accepted(version)),
            Phase::Bind { .. } => Step::Done(refused_or_unexpected(status, detail, "BIND")),
            Phase::Finished => Step::Done(Outcome::Unexpected("after BIND")),
        }
    }
}

/// Splits received bytes into lines at LF, dropping a CR before it.
#[derive(Debug, Default)]
pub struct Lines {
    pending: Vec<u8>,
}

impl Lines {
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<String>) {
        self.pending.extend_from_slice(bytes);
        while let Some(lf) = self.pending.iter().position(|&b| b == b'\n') {
            let mut l: Vec<u8> = self.pending.drain(..=lf).collect();
            l.pop();
            if l.last() == Some(&b'\r') {
                l.pop();
            }
            out.push(String::from_utf8_lossy(&l).into_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_then_bind_then_accepted() {
        let (mut ex, first) = Exchange::start("QUJD".into());
        assert_eq!(first, b"VERSION\r\n");
        assert_eq!(
            ex.on_line("OK\twfb-ng 25.1"),
            Step::Send(b"BIND\tQUJD\r\n".to_vec())
        );
        assert_eq!(ex.waiting_on(), "BIND");
        assert_eq!(
            ex.on_line("OK"),
            Step::Done(Outcome::Accepted("wfb-ng 25.1".into()))
        );
    }

    #[test]
    fn refusals_and_garbage_end_the_exchange() {
        let (mut ex, _) = Exchange::start("x".into());
        assert_eq!(
            ex.on_line("ERR\tbusy"),
            Step::Done(Outcome::Refused("busy".into()))
        );
        let (mut ex, _) = Exchange::start("x".into());
        ex.on_line("OK\tv");
        assert_eq!(
            ex.on_line("ERR"),
            Step::Done(Outcome::Refused("no reason given".into()))
        );
        let (mut ex, _) = Exchange::start("x".into());
        assert_eq!(
            ex.on_line("HELLO"),
            Step::Done(Outcome::Unexpected("VERSION"))
        );
    }

    #[test]
    fn lines_split_across_reads_and_crlf() {
        let mut l = Lines::default();
        let mut out = Vec::new();
        l.push(b"OK\tv", &mut out);
        assert!(out.is_empty());
        l.push(b"1\r\nOK\nER", &mut out);
        assert_eq!(out, ["OK\tv1", "OK"]);
    }
}
