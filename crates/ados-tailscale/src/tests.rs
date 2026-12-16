use super::parse::{
    parse_serve, parse_status, parse_version, publish_mode_for, scan_up_events, UpEvent,
};
use super::*;

const STATUS_RUNNING: &str = r#"{
  "Version": "1.106.6-t1234abcd",
  "BackendState": "Running",
  "AuthURL": "",
  "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::10"],
  "Self": {
    "ID": "n1",
    "HostName": "drone-1",
    "DNSName": "drone-1.example-tailnet.ts.net.",
    "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::10"],
    "Online": true
  },
  "MagicDNSSuffix": "example-tailnet.ts.net",
  "CurrentTailnet": {
    "Name": "operator@example.com",
    "MagicDNSSuffix": "example-tailnet.ts.net",
    "MagicDNSEnabled": true
  },
  "CertDomains": ["drone-1.example-tailnet.ts.net"],
  "Peer": {}
}"#;

const STATUS_NEEDS_LOGIN: &str = r#"{
  "BackendState": "NeedsLogin",
  "AuthURL": "https://login.tailscale.com/a/0123456789ab",
  "Self": { "DNSName": "", "TailscaleIPs": null },
  "CurrentTailnet": null,
  "CertDomains": null
}"#;

const SERVE_PROXY: &str = r#"{
  "TCP": { "443": { "TCPForward": "127.0.0.1:8443", "TerminateTLS": "drone-1.example-tailnet.ts.net", "ProxyProtocol": 2 } }
}"#;

const SERVE_HTTP: &str = r#"{
  "TCP": { "443": { "HTTPS": true } },
  "Web": { "drone-1.example-tailnet.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:8080" } } } }
}"#;

const SERVE_FOREIGN: &str = r#"{
  "TCP": { "443": { "HTTPS": true } },
  "Web": { "drone-1.example-tailnet.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:3000" } } } }
}"#;

const DNS: Option<&str> = Some("drone-1.example-tailnet.ts.net");

#[test]
fn a_running_node_reads_its_name_tailnet_addresses_and_certificates() {
    let d = parse_status(STATUS_RUNNING).expect("status document");
    assert_eq!(d.backend_state.as_deref(), Some("Running"));
    assert_eq!(d.auth_url, None);
    assert_eq!(d.dns_name.as_deref(), DNS);
    assert_eq!(d.tailnet.as_deref(), Some("example-tailnet.ts.net"));
    let ips: Vec<String> = d.ips.iter().map(ToString::to_string).collect();
    assert_eq!(ips, ["100.64.0.1", "fd7a:115c:a1e0::10"]);
    assert!(d.https_available);
}

#[test]
fn a_logged_out_node_reads_its_login_link_and_nothing_else() {
    let d = parse_status(STATUS_NEEDS_LOGIN).expect("status document");
    assert_eq!(d.backend_state.as_deref(), Some("NeedsLogin"));
    assert_eq!(
        d.auth_url.as_deref(),
        Some("https://login.tailscale.com/a/0123456789ab")
    );
    assert_eq!(d.dns_name, None);
    assert_eq!(d.tailnet, None);
    assert!(d.ips.is_empty());
    assert!(!d.https_available);
}

#[test]
fn text_that_is_not_a_status_document_is_rejected() {
    assert!(parse_status("failed to connect to local tailscaled").is_none());
    assert!(parse_status("").is_none());
}

#[test]
fn the_proxy_protocol_publish_is_recognised() {
    let s = parse_serve(SERVE_PROXY, DNS);
    assert!(s.enabled);
    assert_eq!(s.mode, Some(ServeMode::ProxyProtocol));
    assert_eq!(
        s.url.as_deref(),
        Some("https://drone-1.example-tailnet.ts.net")
    );
}

#[test]
fn the_http_publish_is_recognised() {
    let s = parse_serve(SERVE_HTTP, DNS);
    assert!(s.enabled);
    assert_eq!(s.mode, Some(ServeMode::Http));
}

#[test]
fn a_port_443_handler_for_something_else_is_not_the_publish() {
    assert_eq!(parse_serve(SERVE_FOREIGN, DNS), ServeState::default());
    assert_eq!(parse_serve("{}", DNS), ServeState::default());
    assert_eq!(parse_serve("not json", DNS), ServeState::default());
}

#[test]
fn the_publish_mode_follows_the_tailscale_version() {
    assert_eq!(parse_version("1.106.6"), Some((1, 106)));
    assert_eq!(parse_version("1.107.0-t0123abcd"), Some((1, 107)));
    assert_eq!(parse_version("garbage"), None);
    assert_eq!(publish_mode_for(Some("1.90.0")), ServeMode::ProxyProtocol);
    assert_eq!(publish_mode_for(Some("1.106.6")), ServeMode::ProxyProtocol);
    assert_eq!(publish_mode_for(Some("1.88.4")), ServeMode::Http);
    assert_eq!(publish_mode_for(None), ServeMode::Http);
}

#[test]
fn up_events_are_found_across_partial_reads() {
    let full = br#"{
  "BackendState": "NeedsLogin",
  "AuthURL": "https://login.tailscale.com/a/0123456789ab",
  "QR": "data:image/png;base64,AAAA"
}
"#;
    let mut start = 0;
    let half = full.len() / 2;
    assert_eq!(scan_up_events(&full[..half], &mut start), None);
    assert_eq!(start, 0, "an object cut off waits for more output");
    assert_eq!(
        scan_up_events(full, &mut start),
        Some(UpEvent::Login(
            "https://login.tailscale.com/a/0123456789ab".into()
        ))
    );
}

#[test]
fn a_running_report_after_noise_is_found() {
    let out =
        b"some banner text\n{\"BackendState\":\"Starting\"}\n{\"BackendState\":\"Running\"}\n";
    let mut start = 0;
    assert_eq!(scan_up_events(out, &mut start), Some(UpEvent::Running));
    assert_eq!(start, out.len() - 1);
}

#[test]
fn the_state_word_maps_every_backend_state() {
    let mut s = TailscaleStatus::default();
    assert_eq!(s.state(), TailscaleState::Absent);
    s.installed = true;
    assert_eq!(s.state(), TailscaleState::NeedsLogin);
    for (backend, want) in [
        ("NoState", TailscaleState::NeedsLogin),
        ("NeedsLogin", TailscaleState::NeedsLogin),
        ("Stopped", TailscaleState::NeedsLogin),
        ("Starting", TailscaleState::NeedsLogin),
        ("NeedsMachineAuth", TailscaleState::WaitingApproval),
        ("Running", TailscaleState::Running),
    ] {
        s.backend_state = Some(backend.into());
        assert_eq!(s.state(), want, "{backend}");
    }
}

#[test]
fn the_summary_carries_the_url_only_while_published() {
    let mut s = TailscaleStatus {
        installed: true,
        backend_state: Some("Running".into()),
        serve: ServeState {
            enabled: false,
            url: None,
            mode: None,
        },
        ..TailscaleStatus::default()
    };
    assert_eq!(s.summary().url, None);
    s.serve = parse_serve(SERVE_PROXY, DNS);
    let summary = s.summary();
    assert_eq!(summary.state, TailscaleState::Running);
    assert_eq!(
        summary.url.as_deref(),
        Some("https://drone-1.example-tailnet.ts.net")
    );
}

#[test]
fn the_status_serializes_to_the_wire_shape() {
    let s = TailscaleStatus {
        schema: STATUS_SCHEMA,
        installed: true,
        serve: parse_serve(SERVE_PROXY, DNS),
        install_job: Some(InstallJob {
            state: InstallState::Running,
            log_tail: vec!["Installing Tailscale".into()],
        }),
        ..TailscaleStatus::default()
    };
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["serve"]["mode"], "proxy-protocol");
    assert_eq!(v["install_job"]["state"], "running");
    assert!(
        v["auth_url"].is_null(),
        "an absent value is null, not omitted"
    );
}

#[test]
fn hostnames_are_dns_labels() {
    assert_eq!(hostname_for("My Drone #1", "abcdef123456"), "my-drone-1");
    assert_eq!(hostname_for("--edge__case--", "x"), "edge-case");
    assert_eq!(hostname_for("Ünïcode", "x"), "n-code");
    assert_eq!(hostname_for("", "ABCDEF123456"), "ados-abcdef12");
    assert_eq!(hostname_for("!!!", ""), "ados");
    let long = "a".repeat(80);
    assert_eq!(hostname_for(&long, "x").len(), 63);
    let dash_at_cut = format!("{}-b", "a".repeat(62));
    assert_eq!(hostname_for(&dash_at_cut, "x"), "a".repeat(62));
}

#[test]
fn the_sidecar_round_trips_and_rejects_other_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tailscale.json");
    let s = TailscaleStatus {
        schema: STATUS_SCHEMA,
        installed: true,
        backend_state: Some("Running".into()),
        ..TailscaleStatus::default()
    };
    sidecar::write(&path, &s).unwrap();
    let (read, age) = sidecar::read(&path).expect("sidecar reads back");
    assert_eq!(read, s);
    assert!(age < std::time::Duration::from_secs(60));
    std::fs::write(&path, r#"{"schema":2}"#).unwrap();
    assert!(sidecar::read(&path).is_none());
}
