//! Engine on a Linux monitor-mode interface, for interoperability tests.
//!
//! `tx`: UDP datagrams in, engine frames injected on the interface.
//! `rx`: frames captured on the interface, decoded payloads out over UDP.
//! Uses an `AF_PACKET` raw socket, so it needs root (or `CAP_NET_RAW`) and
//! an interface already in monitor mode on the right channel.
//!
//! ```text
//! wfb-engine-iface tx <iface> <key> <link_id> <port> <k> <n> <listen udp port>
//! wfb-engine-iface rx <iface> <key> <link_id> <port> <target host:port>
//! ```

#[cfg(target_os = "linux")]
fn main() {
    if let Err(e) = linux::run(std::env::args().skip(1).collect()) {
        eprintln!("wfb-engine-iface: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("wfb-engine-iface: needs Linux AF_PACKET sockets");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {
    use ados_wfb_engine::{
        load_keypair, radiotap, FrameType, OutFrame, RateSel, RxConfig, RxMeta, TxConfig, WfbRx,
        WfbTx,
    };
    use std::ffi::CString;
    use std::io;
    use std::net::UdpSocket;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::Path;
    use std::time::{Duration, Instant};

    type Res<T> = Result<T, Box<dyn std::error::Error>>;

    const ETH_P_ALL: u16 = 0x0003;

    fn usage() -> Box<dyn std::error::Error> {
        "usage: tx <iface> <key> <link_id> <port> <k> <n> <listen_port> | \
         rx <iface> <key> <link_id> <port> <target host:port>"
            .into()
    }

    /// Raw packet socket bound to `iface`.
    fn packet_socket(iface: &str) -> io::Result<OwnedFd> {
        let name =
            CString::new(iface).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // SAFETY: plain libc calls with checked return values; the address
        // struct is fully initialised before use.
        unsafe {
            let idx = libc::if_nametoindex(name.as_ptr());
            if idx == 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = libc::socket(
                libc::AF_PACKET,
                libc::SOCK_RAW,
                i32::from(ETH_P_ALL.to_be()),
            );
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let owned = OwnedFd::from_raw_fd(fd);
            let mut sll: libc::sockaddr_ll = std::mem::zeroed();
            sll.sll_family = libc::AF_PACKET as u16;
            sll.sll_protocol = ETH_P_ALL.to_be();
            sll.sll_ifindex = idx as i32;
            let rc = libc::bind(
                fd,
                (&sll as *const libc::sockaddr_ll).cast(),
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            );
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(owned)
        }
    }

    fn send_raw(fd: &OwnedFd, buf: &[u8]) -> io::Result<()> {
        // SAFETY: `buf` is a valid slice for the duration of the call.
        let n = unsafe { libc::send(fd.as_raw_fd(), buf.as_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn recv_raw(fd: &OwnedFd, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: `buf` is a valid, writable slice for the duration of the call.
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }

    fn inject(fd: &OwnedFd, frames: &mut Vec<OutFrame>, buf: &mut Vec<u8>) -> Res<()> {
        for f in frames.drain(..) {
            buf.clear();
            buf.extend_from_slice(&radiotap::tx_header(&f.rate)?);
            buf.extend_from_slice(&f.mpdu);
            send_raw(fd, buf)?;
        }
        Ok(())
    }

    fn tx(a: &[String]) -> Res<()> {
        let [iface, key, link, port, k, n, listen] = a else {
            return Err(usage());
        };
        let kp = load_keypair(Path::new(key))?;
        let cfg = TxConfig {
            link_id: link.parse()?,
            radio_port: port.parse()?,
            fec_k: k.parse()?,
            fec_n: n.parse()?,
            fec_timeout_ms: 50,
            frame_type: FrameType::Data,
            rate: RateSel {
                mcs: 1,
                width_mhz: 20,
                sgi: false,
                ldpc: false,
                stbc: false,
                vht: false,
            },
            epoch: 0,
        };
        let mut wfb = WfbTx::new(cfg, &kp)?;
        let fd = packet_socket(iface)?;
        let udp = UdpSocket::bind(("127.0.0.1", listen.parse::<u16>()?))?;
        udp.set_read_timeout(Some(Duration::from_millis(100)))?;
        let (mut frames, mut buf, mut dgram) = (Vec::new(), Vec::new(), vec![0u8; 65536]);
        loop {
            match udp.recv(&mut dgram) {
                Ok(len) => wfb.push(&dgram[..len], &mut frames),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e.into()),
            }
            wfb.tick(Instant::now(), &mut frames);
            inject(&fd, &mut frames, &mut buf)?;
        }
    }

    fn rx(a: &[String]) -> Res<()> {
        let [iface, key, link, port, target] = a else {
            return Err(usage());
        };
        let kp = load_keypair(Path::new(key))?;
        let mut wfb = WfbRx::new(
            RxConfig {
                link_id: link.parse()?,
                radio_port: port.parse()?,
                epoch_floor: 0,
            },
            &kp,
        );
        let fd = packet_socket(iface)?;
        let udp = UdpSocket::bind("127.0.0.1:0")?;
        udp.connect(target)?;
        let (mut buf, mut out) = (vec![0u8; 8192], Vec::new());
        let mut last_report = Instant::now();
        loop {
            let len = recv_raw(&fd, &mut buf)?;
            let frame = &buf[..len];
            let Ok(rt) = radiotap::parse(frame) else {
                continue;
            };
            let Some(mpdu) = rt.mpdu(frame) else {
                continue;
            };
            let meta = RxMeta {
                rssi_dbm: [rt.rssi_dbm[0], rt.rssi_dbm[1]],
                ..RxMeta::default()
            };
            wfb.on_frame(mpdu, &meta, &mut out);
            for p in out.drain(..) {
                // A listener that is not up yet refuses the datagram; keep
                // decoding rather than exit.
                match udp.send(&p) {
                    Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
                    r => {
                        r?;
                    }
                }
            }
            if last_report.elapsed() >= Duration::from_secs(1) {
                eprintln!("{:?}", wfb.stats());
                last_report = Instant::now();
            }
        }
    }

    pub fn run(args: Vec<String>) -> Res<()> {
        match args.split_first() {
            Some((cmd, rest)) if cmd == "tx" => tx(rest),
            Some((cmd, rest)) if cmd == "rx" => rx(rest),
            _ => Err(usage()),
        }
    }
}
