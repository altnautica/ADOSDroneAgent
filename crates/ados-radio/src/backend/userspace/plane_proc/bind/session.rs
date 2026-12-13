//! The ground bind session over IP packets, with no radio: a userspace
//! IPv4/TCP endpoint at the ground's bind address that connects to the
//! drone's bind server, runs the exchange and closes in order. The caller
//! carries the packets (over the bind tunnel in service).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};

use super::exchange::{Exchange, Lines, Outcome, Step};

pub const DRONE_IP: IpAddress = IpAddress::v4(10, 5, 99, 2);
pub const GROUND_IP: IpAddress = IpAddress::v4(10, 5, 99, 1);
pub const BIND_TCP_PORT: u16 = 5555;
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_GRACE: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(1);

/// IP packets between a stack and whatever carries them.
#[derive(Default)]
pub struct Queues {
    pub rx: VecDeque<Vec<u8>>,
    pub tx: VecDeque<Vec<u8>>,
    pub mtu: usize,
}

pub struct Rx(Vec<u8>);
pub struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = vec![0u8; len];
        let r = f(&mut buf);
        self.0.push_back(buf);
        r
    }
}

impl Device for Queues {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: smoltcp::time::Instant) -> Option<(Rx, Tx<'_>)> {
        let p = self.rx.pop_front()?;
        Some((Rx(p), Tx(&mut self.tx)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

/// An interface at `ip`/24 over `dev`.
pub fn interface(dev: &mut Queues, ip: IpAddress) -> Interface {
    let mut iface = Interface::new(
        Config::new(HardwareAddress::Ip),
        dev,
        smoltcp::time::Instant::now(),
    );
    iface.update_ip_addrs(|a| {
        let _ = a.push(IpCidr::new(ip, 24));
    });
    iface
}

/// A TCP socket with room for the bundle.
pub fn tcp_socket() -> tcp::Socket<'static> {
    tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; 8192]),
        tcp::SocketBuffer::new(vec![0; 8192]),
    )
}

enum Phase {
    Connecting { next_try: Instant },
    Exchanging { ex: Exchange, reply_by: Instant },
    Closing { outcome: Outcome, until: Instant },
}

/// One ground bind session.
pub struct Session {
    pub dev: Queues,
    iface: Interface,
    sockets: SocketSet<'static>,
    handle: SocketHandle,
    phase: Phase,
    bundle: String,
    deadline: Instant,
    lines: Lines,
    next_port: u16,
}

impl Session {
    /// A session that hands the drone `bundle`, connecting until `deadline`.
    pub fn new(bundle: String, mtu: usize, now: Instant, deadline: Instant) -> Self {
        let mut dev = Queues {
            mtu,
            ..Queues::default()
        };
        let iface = interface(&mut dev, GROUND_IP);
        let mut sockets = SocketSet::new(Vec::new());
        let handle = sockets.add(tcp_socket());
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        Self {
            dev,
            iface,
            sockets,
            handle,
            phase: Phase::Connecting { next_try: now },
            bundle,
            deadline,
            lines: Lines::default(),
            next_port: 49152 + (seed % 16000) as u16,
        }
    }

    /// Run the stack and the session at `now`, after the caller has put the
    /// received packets in `dev.rx`; the packets to send are left in
    /// `dev.tx`. `Some` when the session is over: the exchange's outcome, or
    /// `None` inside when no connection was made by the deadline.
    pub fn step(&mut self, now: Instant) -> Option<Option<Outcome>> {
        self.iface.poll(
            smoltcp::time::Instant::now(),
            &mut self.dev,
            &mut self.sockets,
        );
        let sock = self.sockets.get_mut::<tcp::Socket>(self.handle);
        let state = sock.state();
        match &mut self.phase {
            Phase::Connecting { next_try } => {
                if state == tcp::State::Established {
                    let (ex, first) = Exchange::start(self.bundle.clone());
                    let _ = sock.send_slice(&first);
                    self.phase = Phase::Exchanging {
                        ex,
                        reply_by: now + REPLY_TIMEOUT,
                    };
                } else if now >= self.deadline {
                    return Some(None);
                } else if state == tcp::State::Closed && now >= *next_try {
                    // Refused (no listener yet) or reset: a fresh socket.
                    *next_try = now + RETRY;
                    self.sockets.remove(self.handle);
                    self.handle = self.sockets.add(tcp_socket());
                    let sock = self.sockets.get_mut::<tcp::Socket>(self.handle);
                    self.next_port = if self.next_port >= 65000 {
                        49152
                    } else {
                        self.next_port + 1
                    };
                    let remote = (DRONE_IP, BIND_TCP_PORT);
                    if let Err(e) = sock.connect(self.iface.context(), remote, self.next_port) {
                        tracing::warn!(error = %e, "ground bind connect failed");
                    }
                }
            }
            Phase::Exchanging { ex, reply_by } => {
                let mut got = Vec::new();
                let mut buf = [0u8; 2048];
                while sock.can_recv() {
                    match sock.recv_slice(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => self.lines.push(&buf[..n], &mut got),
                    }
                }
                let mut done = None;
                for l in got {
                    match ex.on_line(&l) {
                        Step::Send(bytes) => {
                            let _ = sock.send_slice(&bytes);
                            *reply_by = now + REPLY_TIMEOUT;
                        }
                        Step::Done(o) => {
                            done = Some(o);
                            break;
                        }
                    }
                }
                let open = matches!(state, tcp::State::Established | tcp::State::CloseWait);
                let outcome = match done {
                    Some(o) => Some(o),
                    None if !open || now >= *reply_by => Some(Outcome::Unexpected(ex.waiting_on())),
                    None => None,
                };
                if let Some(outcome) = outcome {
                    // The drone's bind server ends its session at end of
                    // stream: send the FIN and wait for it to be acknowledged.
                    sock.close();
                    self.phase = Phase::Closing {
                        outcome,
                        until: now + CLOSE_GRACE,
                    };
                }
            }
            Phase::Closing { outcome, until } => {
                if matches!(state, tcp::State::Closed | tcp::State::TimeWait) || now >= *until {
                    return Some(Some(outcome.clone()));
                }
            }
        }
        None
    }
}

#[cfg(test)]
impl Session {
    fn debug_state(&mut self) -> tcp::State {
        self.sockets.get_mut::<tcp::Socket>(self.handle).state()
    }
}

#[cfg(test)]
mod tests;
