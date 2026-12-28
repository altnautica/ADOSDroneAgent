use super::*;

use std::sync::Mutex;

use async_trait::async_trait;

use crate::cmd::testing::ScriptedRunner;

const A: &str = "02:00:00:00:00:0A";
const B: &str = "02:00:00:00:00:0B";

/// A NetworkManager that knows the pinned network and which radios answer.
#[derive(Default)]
struct FakeNm {
    pinned: Mutex<Option<String>>,
    on: Mutex<Option<String>>,
    dead: Vec<&'static str>,
    calls: Mutex<Vec<String>>,
}

fn said(rc: i32, stdout: &str) -> CmdOut {
    CmdOut {
        rc,
        stdout: stdout.to_string(),
        stderr: String::new(),
    }
}

#[async_trait]
impl CmdRunner for FakeNm {
    async fn run(&self, argv: &[&str], _timeout: Duration) -> CmdOut {
        self.calls.lock().unwrap().push(argv.join(" "));
        let mut pinned = self.pinned.lock().unwrap();
        match &argv[1..] {
            ["connection", "delete", "id", PINNED] => {
                *pinned = None;
                said(0, "")
            }
            ["connection", "clone", "id", PROFILE, PINNED] => {
                *pinned = Some(String::new());
                said(0, "")
            }
            ["connection", "show", "id", PINNED] => said(if pinned.is_some() { 0 } else { 10 }, ""),
            ["-g", _, "connection", "show", "id", PINNED] => match &*pinned {
                Some(bssid) => said(0, &format!("{}\n", bssid.replace(':', "\\:"))),
                None => said(10, ""),
            },
            ["connection", "modify", "id", PINNED, _, bssid, _, "20"] => {
                *pinned = Some(bssid.to_string());
                said(0, "")
            }
            ["--wait", "15", "connection", "up", "id", network] => {
                let target = pinned.clone().filter(|_| *network == PINNED);
                match target {
                    Some(bssid) if self.dead.iter().any(|d| *d == bssid) => said(4, ""),
                    target => {
                        *self.on.lock().unwrap() = Some(target.unwrap_or_else(|| "any".into()));
                        said(0, "")
                    }
                }
            }
            _ => said(0, ""),
        }
    }
}

fn network(nm: FakeNm) -> (tempfile::TempDir, Arc<FakeNm>, FleetNetwork) {
    let dir = tempfile::tempdir().unwrap();
    let nm = Arc::new(nm);
    let runner: Arc<dyn CmdRunner> = nm.clone();
    let net = FleetNetwork::at(dir.path().to_path_buf(), runner);
    (dir, nm, net)
}

#[tokio::test]
async fn the_network_is_saved_with_its_secret_in_an_owner_only_file_alone() {
    let (dir, nm, net) = network(FakeNm::default());
    net.save("ADOS-GS-FIELD", " pass\\word 1", "brcmfmac")
        .await
        .unwrap();
    let path = dir.path().join("ados-fleet.nmconnection");
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.contains("\npsk=\\spass\\\\word\\s1\n"), "{body}");
    assert!(body.contains("\nssid=65;68;79;83;45;"), "{body}");
    assert!(body.contains("\nautoconnect-priority=10\n"));
    assert!(body.contains("\ndriver=brcmfmac;\n"));
    assert!(!body.contains("interface-name"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "NetworkManager ignores any other");
    }
    let calls = nm.calls.lock().unwrap().join("\n");
    assert!(!calls.contains("word"), "{calls}");
    assert!(calls.contains("connection load"));
}

#[tokio::test]
async fn another_network_drops_the_old_pin_and_the_same_one_keeps_it() {
    let (_dir, _nm, net) = network(FakeNm::default());
    net.save("ADOS-GS-ONE", "passphrase", "brcmfmac")
        .await
        .unwrap();
    net.pin(A).await.unwrap();
    net.save("ADOS-GS-ONE", "passphrase", "brcmfmac")
        .await
        .unwrap();
    assert_eq!(net.pinned_bssid().await.as_deref(), Some(A));
    net.save("ADOS-GS-TWO", "passphrase", "brcmfmac")
        .await
        .unwrap();
    assert_eq!(net.pinned_bssid().await, None);
}

#[tokio::test]
async fn a_radio_that_does_not_answer_sends_the_drone_back() {
    let (_dir, nm, net) = network(FakeNm {
        dead: vec![B],
        ..Default::default()
    });
    net.pin(B).await.unwrap();
    assert!(!net.move_to_pinned(Some(A)).await);
    assert_eq!(net.pinned_bssid().await.as_deref(), Some(A));
    assert_eq!(nm.on.lock().unwrap().as_deref(), Some(A));
    // With no radio to go back to it takes any.
    net.pin(B).await.unwrap();
    assert!(!net.move_to_pinned(None).await);
    assert_eq!(nm.on.lock().unwrap().as_deref(), Some("any"));
}

/// Activate on a drone whose active networks are `active`, where the fleet's
/// answers with `rc`. The commands that ran.
async fn activated(active: &str, rc: i32) -> (Result<(), String>, Vec<String>) {
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(said(0, active));
    runner.push(said(rc, ""));
    let net = FleetNetwork::at(PathBuf::new(), runner.clone());
    let done = net.activate().await;
    let calls = runner.recorded().iter().map(|c| c.join(" ")).collect();
    (done, calls)
}

#[tokio::test]
async fn a_drone_the_network_does_not_take_goes_back_to_its_wifi() {
    let list = "nmcli -t -f NAME,UUID,TYPE,STATE connection show --active";
    let up = "nmcli --wait 15 connection up id ados-fleet";
    let back = "nmcli --wait 0 connection up uuid 22-bb";
    let home = "wired:11-aa:802-3-ethernet:activated\nhome:22-bb:802-11-wireless:activated\n";
    let (done, calls) = activated(home, 0).await;
    assert!(done.is_ok());
    assert_eq!(calls, [list, up]);
    let (done, calls) = activated(home, 4).await;
    assert!(done.is_err());
    assert_eq!(calls, [list, up, back]);
    // Trying the fleet's network already, or on no Wi-Fi: nothing to go back to.
    for active in [
        "ados-fleet:33-cc:802-11-wireless:activating\n",
        "ados-fleet-pinned:44-dd:802-11-wireless:activating\n",
        "wired:11-aa:802-3-ethernet:activated\n",
    ] {
        assert_eq!(activated(active, 4).await.1, [list, up]);
    }
}

#[tokio::test]
async fn the_drone_is_on_the_network_once_either_saved_one_is_connected() {
    let runner = Arc::new(ScriptedRunner::new());
    let net = FleetNetwork::at(PathBuf::new(), runner.clone());
    for (active, on) in [
        ("ados-fleet:33-cc:802-11-wireless:activated\n", true),
        ("ados-fleet-pinned:44-dd:802-11-wireless:activated\n", true),
        ("ados-fleet:33-cc:802-11-wireless:activating\n", false),
        ("home:22-bb:802-11-wireless:activated\n", false),
        ("", false),
    ] {
        runner.push(said(0, active));
        assert_eq!(net.is_active().await, on, "{active}");
    }
}

#[tokio::test]
async fn a_network_is_in_range_when_a_scan_shows_its_whole_name() {
    let runner = Arc::new(ScriptedRunner::new());
    let net = FleetNetwork::at(PathBuf::new(), runner.clone());
    for (scan, seen) in [
        ("466F6F\n4669656C64\n", true),
        ("4669656C6432\n\n", false),
        ("", false),
    ] {
        runner.push(said(0, scan));
        assert_eq!(net.in_range("Field").await, seen, "{scan}");
    }
}

#[test]
fn only_six_hex_pairs_are_a_bssid() {
    assert!(is_bssid(A) && is_bssid("02:00:00:00:00:0a"));
    for bad in [
        "",
        "02:00:00:00:00",
        "02:00:00:00:00:0a:0b",
        "02:00:00:00:00:zz",
        "0200:0:00:00:0a",
    ] {
        assert!(!is_bssid(bad), "{bad}");
    }
}
