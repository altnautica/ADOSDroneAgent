//! Every address a client can open, most reachable first.

use super::net::{url_host, Names, HOTSPOT_IP, USB_GADGET_IP};
use crate::routes::setup::model::{
    AccessKind, AccessSource, MavlinkAccess, RemoteAccessStatus, SetupAccessUrl, VideoAccess,
};
use crate::routes::setup::Config;

/// The hosted Mission Control, which reaches any node its browser can.
const HOSTED_MISSION_CONTROL: &str = "https://command.altnautica.com";

/// The Mission Control to point the operator at: the configured one, else the
/// hosted one.
pub fn mission_control(config: &Config) -> String {
    match config.text("/api/mission_control_url") {
        "" => HOSTED_MISSION_CONTROL.to_string(),
        own => own.to_string(),
    }
}

/// What the list is made from.
pub struct Reach<'a> {
    /// `http://<host the caller dialled>`.
    pub base_url: &'a str,
    pub port: u16,
    pub names: &'a Names,
    pub video: &'a VideoAccess,
    pub mavlink: &'a MavlinkAccess,
    pub remote: &'a RemoteAccessStatus,
    pub config: &'a Config,
    pub mission_control: &'a str,
    /// The node's HTTPS address on its tailnet, when published.
    pub tailnet: Option<&'a str>,
}

fn entry(
    kind: AccessKind,
    label: impl Into<String>,
    url: String,
    source: AccessSource,
) -> SetupAccessUrl {
    SetupAccessUrl {
        kind,
        label: label.into(),
        url,
        source,
        primary: false,
        id: String::new(),
        role: String::new(),
        codec: String::new(),
    }
}

/// The setup page under `base`. The bare address opens the dashboard.
fn setup(label: impl Into<String>, base: &str, source: AccessSource) -> SetupAccessUrl {
    let url = format!("{}/setup", base.trim_end_matches('/'));
    entry(AccessKind::Setup, label, url, source)
}

/// The page that plays a WHEP address. The node's own relative one plays in the
/// cockpit; an absolute one fronts a media server, whose player is at the path
/// without the signalling suffix.
fn viewer(base_url: &str, whep: &str) -> String {
    if whep.starts_with('/') {
        return format!("{}/cockpit/", base_url.trim_end_matches('/'));
    }
    let base = whep.strip_suffix("/whep").unwrap_or(whep);
    format!("{}/", base.trim_end_matches('/'))
}

/// The ordered list, without duplicates, its first reachable setup address
/// marked primary.
pub fn list(reach: &Reach<'_>) -> Vec<SetupAccessUrl> {
    use AccessKind::{Api, Cloud, Mavlink, MissionControl, Remote, Video};
    use AccessSource as From;

    let Reach { base_url, port, .. } = *reach;
    let names = reach.names;
    let has = |ip: &str| names.ips.iter().any(|own| own == ip);
    let mut urls = vec![setup("Setup webapp", base_url, From::Local)];
    if !names.mdns.is_empty() {
        let base = format!("http://{}:{port}", names.mdns);
        urls.push(setup("mDNS setup", &base, From::Mdns));
    }
    // Only while the access point or the gadget is up: a dead address
    // otherwise.
    if has(HOTSPOT_IP) {
        let base = format!("http://{HOTSPOT_IP}");
        urls.push(setup("Hotspot setup", &base, From::Hotspot));
    }
    urls.push(entry(
        Api,
        "Local API",
        format!("{base_url}/api"),
        From::Local,
    ));
    if has(USB_GADGET_IP) {
        let base = format!("http://{USB_GADGET_IP}:{port}");
        urls.push(setup("USB setup", &base, From::Usb));
    }
    if !reach.mission_control.is_empty() {
        let url = reach.mission_control.to_string();
        let source = if is_loopback(&url) {
            From::Local
        } else {
            From::Configured
        };
        urls.push(entry(MissionControl, "Mission Control", url, source));
    }
    for ip in &names.ips {
        let base = format!("http://{ip}:{port}");
        urls.push(setup(format!("LAN setup {ip}"), &base, From::Local));
    }
    if let Some(whep) = &reach.video.whep_url {
        let url = viewer(base_url, whep);
        urls.push(entry(Video, "Video cockpit", url, From::Local));
    }
    if let Some(whep) = &reach.video.public_whep_url {
        let url = viewer(base_url, whep);
        urls.push(entry(Video, "Tunnel video viewer", url, From::Cloud));
    }
    if let Some(ws) = &reach.mavlink.websocket_url {
        urls.push(entry(Mavlink, "MAVLink WebSocket", ws.clone(), From::Local));
    }
    if let Some(ws) = &reach.mavlink.public_websocket_url {
        let label = "Tunnel MAVLink WebSocket";
        urls.push(entry(Mavlink, label, ws.clone(), From::Cloud));
    }
    let tunnel = reach.config.text("/remote_access/cloudflare/setup_url");
    if !tunnel.is_empty() {
        urls.push(setup("Tunnel setup", tunnel, From::Cloud));
    }
    for url in &reach.remote.public_urls {
        urls.push(entry(Cloud, "Remote access", url.clone(), From::Cloud));
    }
    if let Some(url) = reach.tailnet {
        urls.push(entry(Remote, "Tailscale", url.to_string(), From::Tailscale));
    }
    prioritize(urls)
}

/// Whether a URL reaches only the machine it is opened on.
fn is_loopback(url: &str) -> bool {
    let host = url_host(url);
    host.eq_ignore_ascii_case("localhost") || host.starts_with("127.")
}

/// Lower is earlier: names that resolve, then addresses, then the ways in that
/// need a cable, a join or a tunnel, then everything that is not a setup
/// address. Loopback is last: another machine cannot open it.
fn band(item: &SetupAccessUrl) -> u8 {
    if is_loopback(&item.url) {
        return 90;
    }
    if item.kind != AccessKind::Setup {
        return 50;
    }
    match item.source {
        AccessSource::Mdns => 0,
        AccessSource::Local => 1,
        AccessSource::Hotspot => 3,
        AccessSource::Usb => 4,
        AccessSource::Cloud => 5,
        AccessSource::Configured | AccessSource::Tailscale => 6,
    }
}

fn prioritize(mut urls: Vec<SetupAccessUrl>) -> Vec<SetupAccessUrl> {
    let mut seen = std::collections::HashSet::new();
    urls.retain(|u| seen.insert(u.url.clone()));
    urls.sort_by_key(band);
    let setup = |u: &SetupAccessUrl| u.kind == AccessKind::Setup;
    let first = urls
        .iter()
        .position(|u| setup(u) && !is_loopback(&u.url))
        .or_else(|| urls.iter().position(setup));
    if let Some(first) = first {
        urls[first].primary = true;
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::setup::model::{RemoteProvider, RemoteState};

    fn urls(base_url: &str, mdns: &str, ips: &[&str], whep: Option<&str>) -> Vec<SetupAccessUrl> {
        let names = Names {
            mdns: mdns.into(),
            ips: ips.iter().map(|s| s.to_string()).collect(),
            ..Names::default()
        };
        let config = Config::of("");
        list(&Reach {
            base_url,
            port: 8080,
            names: &names,
            video: &VideoAccess {
                state: "running".into(),
                whep_url: whep.map(str::to_string),
                public_whep_url: Some("https://video.example.com/main/whep".into()),
                hls_url: None,
                public_hls_url: None,
                recording: false,
                streams: Vec::new(),
                pipeline_state: None,
                reason: None,
                encoder: None,
                encoder_hw: None,
            },
            mavlink: &MavlinkAccess {
                connected: true,
                port: None,
                baud: None,
                websocket_url: Some("ws://node.local:8765/".into()),
                public_websocket_url: None,
                tcp_url: None,
                authenticated_websocket_path: None,
                authenticated_websocket_url: None,
            },
            remote: &RemoteAccessStatus {
                provider: RemoteProvider::None,
                enabled: false,
                configured: false,
                status: RemoteState::Disabled,
                public_urls: vec!["https://node.example.com".into()],
                error: String::new(),
            },
            config: &config,
            mission_control: "http://localhost:4000",
            tailnet: Some("https://node.example.ts.net"),
        })
    }

    fn primary(urls: &[SetupAccessUrl]) -> &str {
        let mut marked = urls.iter().filter(|u| u.primary);
        let first = marked.next().unwrap();
        assert!(marked.next().is_none());
        &first.url
    }

    #[test]
    fn a_reachable_address_leads_and_loopback_comes_last() {
        let all = urls(
            "http://localhost:8080",
            "node.local",
            &["192.168.1.42"],
            None,
        );
        assert_eq!(all[0].url, "http://node.local:8080/setup");
        assert_eq!(all[1].url, "http://192.168.1.42:8080/setup");
        assert_eq!(primary(&all), "http://node.local:8080/setup");
        let first_loopback = all.iter().position(|u| is_loopback(&u.url)).unwrap();
        assert!(all[first_loopback..].iter().all(|u| is_loopback(&u.url)));
    }

    #[test]
    fn without_a_name_the_first_address_is_primary() {
        let all = urls("http://localhost:8080", "", &["192.168.1.42"], None);
        assert_eq!(primary(&all), "http://192.168.1.42:8080/setup");
        let alone = urls("http://localhost:8080", "", &[], None);
        assert_eq!(primary(&alone), "http://localhost:8080/setup");
    }

    #[test]
    fn an_address_dialled_directly_is_listed_once() {
        let base = "http://192.168.1.42:8080";
        let all = urls(base, "node.local", &["192.168.1.42"], None);
        let same = |u: &&SetupAccessUrl| u.url == "http://192.168.1.42:8080/setup";
        assert_eq!(all.iter().filter(same).count(), 1);
        assert_eq!(primary(&all), "http://node.local:8080/setup");
    }

    #[test]
    fn the_hotspot_and_gadget_are_listed_only_while_up() {
        let has = |all: &[SetupAccessUrl], source| all.iter().any(|u| u.source == source);
        let down = urls("http://localhost:8080", "", &[], None);
        assert!(!has(&down, AccessSource::Hotspot) && !has(&down, AccessSource::Usb));
        let up = urls(
            "http://localhost:8080",
            "",
            &[HOTSPOT_IP, USB_GADGET_IP],
            None,
        );
        assert!(has(&up, AccessSource::Hotspot) && has(&up, AccessSource::Usb));
    }

    #[test]
    fn video_opens_where_it_plays() {
        let all = urls("http://node.local:8080", "", &[], Some("/whep"));
        let video: Vec<_> = all
            .iter()
            .filter(|u| u.kind == AccessKind::Video)
            .map(|u| u.url.as_str())
            .collect();
        assert_eq!(
            video,
            [
                "http://node.local:8080/cockpit/",
                "https://video.example.com/main/"
            ]
        );
    }

    #[test]
    fn mission_control_is_the_hosted_one_unless_set() {
        assert_eq!(mission_control(&Config::of("")), HOSTED_MISSION_CONTROL);
        let own = Config::of("api:\n  mission_control_url: http://localhost:4000\n");
        assert_eq!(mission_control(&own), "http://localhost:4000");
    }
}
