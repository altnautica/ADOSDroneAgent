//! The plane process's command line: the `wfb_rx` / `wfb_tx` option subset
//! the agent's process planes pass, with radio driver adapters (USB paths, or
//! `auto`) where the kernel planes name interfaces.

use std::path::PathBuf;

/// One receive plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxArgs {
    pub radio_port: u8,
    pub link_id: u32,
    pub host: String,
    pub udp_out: u16,
    pub key: PathBuf,
    /// Sessions below this epoch are refused.
    pub epoch_floor: u64,
    /// Stats interval.
    pub log_ms: u64,
    /// Receiving adapters; their order numbers the antennas in `RX_ANT`.
    pub adapters: Vec<String>,
}

/// One transmit plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxArgs {
    pub radio_port: u8,
    pub link_id: u32,
    pub udp_in: u16,
    pub key: PathBuf,
    /// Epoch of every session this plane starts.
    pub epoch: u64,
    pub fec_k: u8,
    pub fec_n: u8,
    pub fec_timeout_ms: u32,
    pub bandwidth_mhz: u8,
    pub mcs: u8,
    pub stbc: bool,
    pub ldpc: bool,
    pub short_gi: bool,
    pub log_ms: u64,
    pub adapter: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plane {
    Rx(RxArgs),
    Tx(TxArgs),
}

/// wfb-ng's defaults for the options a caller may leave out.
const DEFAULT_LOG_MS: u64 = 1000;
const DEFAULT_FEC_K: u8 = 8;
const DEFAULT_FEC_N: u8 = 12;
const DEFAULT_BW: u8 = 20;
const DEFAULT_MCS: u8 = 1;

pub fn parse(args: &[String]) -> Result<Plane, String> {
    let (role, rest) = args.split_first().ok_or_else(usage)?;
    let mut opts = Opts::default();
    let mut positional = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.strip_prefix('-') {
            Some(flag) if flag.len() == 1 => {
                let v = it.next().ok_or_else(|| format!("-{flag} needs a value"))?;
                opts.set(flag, v)?;
            }
            _ => positional.push(a.clone()),
        }
    }
    let req = |o: Option<u32>, f: &str| o.ok_or_else(|| format!("-{f} is required"));
    let port = |v: u32| u8::try_from(v).map_err(|_| format!("radio port {v} out of range"));
    match role.as_str() {
        "rx" => {
            if positional.is_empty() {
                return Err("rx needs at least one adapter".into());
            }
            Ok(Plane::Rx(RxArgs {
                radio_port: port(req(opts.p, "p")?)?,
                link_id: req(opts.i, "i")?,
                host: opts.c.unwrap_or_else(|| "127.0.0.1".into()),
                udp_out: u16_of(req(opts.u, "u")?)?,
                key: opts.key.ok_or("-K is required")?,
                epoch_floor: opts.e.unwrap_or(0),
                log_ms: opts.l.unwrap_or(DEFAULT_LOG_MS),
                adapters: positional,
            }))
        }
        "tx" => {
            let [adapter] = <[String; 1]>::try_from(positional)
                .map_err(|_| "tx needs exactly one adapter".to_string())?;
            Ok(Plane::Tx(TxArgs {
                radio_port: port(req(opts.p, "p")?)?,
                link_id: req(opts.i, "i")?,
                udp_in: u16_of(req(opts.u, "u")?)?,
                key: opts.key.ok_or("-K is required")?,
                epoch: opts.e.unwrap_or(0),
                fec_k: opts.k.unwrap_or(DEFAULT_FEC_K),
                fec_n: opts.n.unwrap_or(DEFAULT_FEC_N),
                fec_timeout_ms: opts.t.unwrap_or(0),
                bandwidth_mhz: opts.b.unwrap_or(DEFAULT_BW),
                mcs: opts.m.unwrap_or(DEFAULT_MCS),
                stbc: opts.s.unwrap_or(0) > 0,
                ldpc: opts.ldpc.unwrap_or(0) > 0,
                short_gi: opts.g.as_deref() == Some("short"),
                log_ms: opts.l.unwrap_or(DEFAULT_LOG_MS),
                adapter,
            }))
        }
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage: ados-wfb-plane rx|tx [wfb_rx/wfb_tx options] <adapter>...".into()
}

fn u16_of(v: u32) -> Result<u16, String> {
    u16::try_from(v).map_err(|_| format!("port {v} out of range"))
}

#[derive(Default)]
struct Opts {
    p: Option<u32>,
    i: Option<u32>,
    c: Option<String>,
    u: Option<u32>,
    key: Option<PathBuf>,
    e: Option<u64>,
    l: Option<u64>,
    k: Option<u8>,
    n: Option<u8>,
    t: Option<u32>,
    b: Option<u8>,
    m: Option<u8>,
    s: Option<u8>,
    ldpc: Option<u8>,
    g: Option<String>,
}

impl Opts {
    fn set(&mut self, flag: &str, v: &str) -> Result<(), String> {
        fn num<T: std::str::FromStr>(flag: &str, v: &str) -> Result<T, String> {
            v.parse().map_err(|_| format!("-{flag}: bad value {v:?}"))
        }
        match flag {
            "p" => self.p = Some(num(flag, v)?),
            "i" => self.i = Some(num(flag, v)?),
            "c" => self.c = Some(v.to_owned()),
            "u" => self.u = Some(num(flag, v)?),
            "K" => self.key = Some(PathBuf::from(v)),
            "e" => self.e = Some(num(flag, v)?),
            "l" => self.l = Some(num(flag, v)?),
            "k" => self.k = Some(num(flag, v)?),
            "n" => self.n = Some(num(flag, v)?),
            "T" => self.t = Some(num(flag, v)?),
            "B" => self.b = Some(num(flag, v)?),
            "M" => self.m = Some(num(flag, v)?),
            "S" => self.s = Some(num(flag, v)?),
            "L" => self.ldpc = Some(num(flag, v)?),
            "G" => self.g = Some(v.to_owned()),
            _ => return Err(format!("unsupported option -{flag}")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn ground_receiver_arguments_parse_with_adapters_last() {
        let a = s(&[
            "rx",
            "-p",
            "2",
            "-i",
            "7669",
            "-c",
            "127.0.0.1",
            "-u",
            "5801",
            "-K",
            "/k",
            "-e",
            "41",
            "-l",
            "1000",
            "1-1.2",
            "1-1.3",
        ]);
        let Plane::Rx(r) = parse(&a).unwrap() else {
            panic!()
        };
        assert_eq!(
            (r.radio_port, r.link_id, r.udp_out, r.log_ms),
            (2, 7669, 5801, 1000)
        );
        assert_eq!(r.epoch_floor, 41);
        assert_eq!(r.adapters, vec!["1-1.2", "1-1.3"]);
    }

    #[test]
    fn ground_transmitter_arguments_parse() {
        let a = s(&[
            "tx", "-p", "3", "-i", "7680", "-u", "5602", "-K", "/k", "-e", "42", "-k", "1", "-n",
            "2", "-B", "20", "-M", "2", "auto",
        ]);
        let Plane::Tx(t) = parse(&a).unwrap() else {
            panic!()
        };
        assert_eq!((t.radio_port, t.fec_k, t.fec_n, t.mcs), (3, 1, 2, 2));
        assert_eq!(t.epoch, 42);
        assert_eq!((t.adapter.as_str(), t.stbc, t.ldpc), ("auto", false, false));
    }

    #[test]
    fn bad_command_lines_are_refused() {
        assert!(parse(&s(&["rx", "-p", "1", "-i", "1", "-u", "1", "-K", "/k"])).is_err());
        assert!(parse(&s(&[
            "tx", "-p", "1", "-i", "1", "-u", "1", "-K", "/k", "a", "b"
        ]))
        .is_err());
        assert!(parse(&s(&["tx", "-C", "8000", "-p", "1", "a"])).is_err());
        assert!(parse(&s(&[
            "rx", "-p", "300", "-i", "1", "-u", "1", "-K", "/k", "a"
        ]))
        .is_err());
        assert!(parse(&s(&["listen"])).is_err());
    }
}
