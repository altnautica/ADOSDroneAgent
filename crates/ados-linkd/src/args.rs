//! Command line.

use std::net::{Ipv4Addr, SocketAddr};

/// Where vehicle MAVLink goes when `--mavlink` is not given.
pub const DEFAULT_MAVLINK: &str = "127.0.0.1:14550";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// The link service.
    Link { mavlink: SocketAddr },
    /// Bind a drone over the radio, as the ground. `rekey` replaces the fleet
    /// key, which cuts off every drone bound before.
    Bind { rekey: bool },
    /// Run `program` inside a kill-on-close job.
    WinJob { program: String, args: Vec<String> },
}

pub fn parse(argv: &[String]) -> Result<Command, String> {
    match argv.split_first() {
        Some((cmd, rest)) if cmd == "bind" => match rest {
            [] => Ok(Command::Bind { rekey: false }),
            [flag] if flag == "--rekey" => Ok(Command::Bind { rekey: true }),
            _ => Err("usage: ados-linkd bind [--rekey]".into()),
        },
        Some((cmd, rest)) if cmd == "win-job" => match rest.split_first() {
            Some((program, args)) => Ok(Command::WinJob {
                program: program.clone(),
                args: args.to_vec(),
            }),
            None => Err("usage: ados-linkd win-job <program> [args]".into()),
        },
        _ => {
            let mut mavlink = DEFAULT_MAVLINK.to_owned();
            let mut it = argv.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--mavlink" => {
                        mavlink = it.next().ok_or("--mavlink needs <host:port>")?.clone();
                    }
                    other => return Err(format!("unknown argument {other:?}")),
                }
            }
            let mavlink = mavlink
                .parse()
                .map_err(|_| format!("--mavlink {mavlink:?} is not host:port"))?;
            Ok(Command::Link { mavlink })
        }
    }
}

/// The local address to send from toward `peer`: loopback for a loopback
/// peer, every interface otherwise; an ephemeral port either way, which the
/// station answers to.
pub fn local_for(peer: SocketAddr) -> SocketAddr {
    let ip = if peer.ip().is_loopback() {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    SocketAddr::from((ip, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_link_service_defaults_to_the_local_station() {
        assert_eq!(
            parse(&[]).unwrap(),
            Command::Link {
                mavlink: DEFAULT_MAVLINK.parse().unwrap()
            }
        );
        assert_eq!(
            parse(&v(&["--mavlink", "192.168.1.50:14551"])).unwrap(),
            Command::Link {
                mavlink: "192.168.1.50:14551".parse().unwrap()
            }
        );
        assert!(parse(&v(&["--mavlink"])).is_err());
        assert!(parse(&v(&["--mavlink", "nowhere"])).is_err());
        assert!(parse(&v(&["--fly"])).is_err());
    }

    #[test]
    fn win_job_takes_the_program_and_its_arguments() {
        assert_eq!(
            parse(&v(&["win-job", "ados-radiod.exe", "serve"])).unwrap(),
            Command::WinJob {
                program: "ados-radiod.exe".into(),
                args: v(&["serve"])
            }
        );
        assert!(parse(&v(&["win-job"])).is_err());
        assert_eq!(
            parse(&v(&["bind"])).unwrap(),
            Command::Bind { rekey: false }
        );
        assert_eq!(
            parse(&v(&["bind", "--rekey"])).unwrap(),
            Command::Bind { rekey: true }
        );
        assert!(parse(&v(&["bind", "x"])).is_err());
    }

    #[test]
    fn a_loopback_station_is_reached_from_loopback() {
        assert!(local_for("127.0.0.1:14550".parse().unwrap())
            .ip()
            .is_loopback());
        assert!(local_for("192.168.1.50:14550".parse().unwrap())
            .ip()
            .is_unspecified());
    }
}
