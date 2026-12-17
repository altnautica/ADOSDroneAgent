//! The REMOTE ACCESS page's Tailscale block: its state from
//! `GET /api/remote-access/tailscale`, the rows it shows, and the install,
//! connect, publish and logout actions. Rendering, key routing and the
//! Cloudflare block stay in `remote_access.rs`.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use serde_json::{json, Value};

use super::{kit, non_empty, route, Page, DNS_ADMIN_URL, MACHINES_URL, TAILSCALE_PATH};
use crate::app::Core;
use crate::overlay::{Overlay, Ret};
use crate::poll::ResourceId;
use crate::settings::rows_view::{self, Item};
use crate::toast::ToastKind;
use crate::worker::{Purpose, Reply, Request};

/// What the Tailscale block shows, derived from the status body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TsState {
    Unknown,
    NotInstalled,
    Installing,
    InstallFailed,
    NeedsLogin,
    WaitingApproval,
    /// Running; `https` is whether the tailnet issues certificates.
    Running {
        https: bool,
        published: bool,
    },
}

pub(super) fn ts_state(v: Option<&Value>) -> TsState {
    let Some(v) = v else {
        return TsState::Unknown;
    };
    let job = kit::text(Some(v), "install_job.state");
    if job == Some("running") {
        return TsState::Installing;
    }
    if v.get("installed").and_then(Value::as_bool) != Some(true) {
        return if job == Some("failed") {
            TsState::InstallFailed
        } else {
            TsState::NotInstalled
        };
    }
    match kit::text(Some(v), "backend_state") {
        Some("Running") => TsState::Running {
            https: v.get("https_available").and_then(Value::as_bool) == Some(true),
            published: v.pointer("/serve/enabled").and_then(Value::as_bool) == Some(true),
        },
        Some("NeedsMachineAuth") => TsState::WaitingApproval,
        _ => TsState::NeedsLogin,
    }
}

impl Page {
    pub(super) fn ts<'a>(&self, core: &'a Core) -> Option<&'a Value> {
        core.value(&ResourceId::Tailscale)
    }

    /// The pending login link: the status's own, else the one Connect returned.
    pub(super) fn auth_url(&self, core: &Core) -> Option<String> {
        if !matches!(ts_state(self.ts(core)), TsState::NeedsLogin) {
            return None;
        }
        kit::text(self.ts(core), "auth_url")
            .map(str::to_string)
            .or_else(|| self.login_url.clone())
    }

    pub(super) fn tailscale_items(&self, core: &Core, items: &mut Vec<Item>) {
        let t = &core.theme;
        let v = self.ts(core);
        items.push(Item::Header("Tailscale".into()));
        if let Some(note) = kit::resource_note(core, &ResourceId::Tailscale, "the Tailscale state")
        {
            items.push(note);
        }
        let state = ts_state(v);
        let (glyph, color, label) = match &state {
            TsState::Unknown => (core.sym.info, t.muted(), "unknown"),
            TsState::NotInstalled => (core.sym.info, t.muted(), "not installed"),
            TsState::Installing => (core.sym.info, t.warning(), "installing"),
            TsState::InstallFailed => (core.sym.err, t.error(), "install failed"),
            TsState::NeedsLogin => (core.sym.warn, t.warning(), "not connected"),
            TsState::WaitingApproval => (core.sym.warn, t.warning(), "waiting for approval"),
            TsState::Running { .. } => (core.sym.ok, t.success(), "running"),
        };
        items.push(Item::Text(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{:<20}  ", "Status"), t.dim()),
            Span::styled(format!("{glyph} {label}"), Style::default().fg(color)),
        ])));
        if let Some(ver) = kit::text(v, "version") {
            items.push(rows_view::info(core, "Version", ver.to_string()));
        }
        if self.ts_busy {
            items.push(rows_view::note(
                core,
                format!("{} Working…", core.sym.spinner_frame(core.frame as usize)),
                false,
            ));
        }
        match state {
            TsState::Unknown => {}
            TsState::NotInstalled => {
                items.push(rows_view::note(
                    core,
                    "Tailscale is not installed on this node.",
                    false,
                ));
                items.push(kit::action(
                    core,
                    "ts_install",
                    "Install Tailscale",
                    "Enter · runs the official install script",
                ));
            }
            TsState::Installing | TsState::InstallFailed => {
                let tail: Vec<&str> = v
                    .and_then(|v| v.pointer("/install_job/log_tail"))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                for line in tail.iter().rev().take(5).rev() {
                    items.push(rows_view::note(core, (*line).to_string(), false));
                }
                if state == TsState::InstallFailed {
                    items.push(rows_view::note(
                        core,
                        "Install by hand: curl -fsSL https://tailscale.com/install.sh | sh",
                        true,
                    ));
                    items.push(kit::action(
                        core,
                        "ts_install",
                        "Try the install again",
                        "Enter",
                    ));
                }
            }
            TsState::NeedsLogin => {
                items.push(rows_view::note(
                    core,
                    "Tailscale is installed but not connected.",
                    false,
                ));
                if let Some(url) = self.auth_url(core) {
                    items.push(rows_view::note(
                        core,
                        "Approve this node in your Tailscale account:",
                        false,
                    ));
                    items.push(Item::Entry {
                        key: "ts_login".into(),
                        line: Line::from(Span::styled(url, t.text())),
                    });
                }
                items.push(kit::action(
                    core,
                    "ts_connect",
                    "Connect",
                    "Enter · shows a login link",
                ));
                items.push(kit::action(
                    core,
                    "ts_authkey",
                    "Use an auth key",
                    "Enter · a key from your tailnet admin",
                ));
            }
            TsState::WaitingApproval => {
                items.push(rows_view::note(
                    core,
                    "Waiting for your tailnet admin to approve this node.",
                    false,
                ));
                items.push(Item::Entry {
                    key: "ts_machines".into(),
                    line: Line::from(Span::styled(MACHINES_URL, t.text())),
                });
            }
            TsState::Running { https, published } => {
                if let Some(name) = kit::text(v, "dns_name") {
                    items.push(rows_view::info(core, "Name", name.to_string()));
                }
                if let Some(tn) = kit::text(v, "tailnet") {
                    items.push(rows_view::info(core, "Tailnet", tn.to_string()));
                }
                let ips: Vec<&str> = v
                    .and_then(|v| v.get("ips"))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if let Some(ip) = ips.first() {
                    items.push(rows_view::info(core, "Address", ip.to_string()));
                }
                if published {
                    if let Some(url) = kit::text(v, "serve.url") {
                        items.push(Item::Entry {
                            key: "ts_url".into(),
                            line: Line::from(Span::styled(url.to_string(), t.accent_bold())),
                        });
                    }
                    items.push(kit::action(core, "ts_https", "Stop publishing", "h"));
                } else if https {
                    items.push(kit::action(core, "ts_https", "Publish over HTTPS", "h"));
                } else {
                    items.push(rows_view::note(
                        core,
                        "HTTPS is off in your tailnet. Enable HTTPS certificates:",
                        true,
                    ));
                    items.push(Item::Entry {
                        key: "ts_dns_admin".into(),
                        line: Line::from(Span::styled(DNS_ADMIN_URL, t.text())),
                    });
                }
                items.push(kit::action(
                    core,
                    "ts_logout",
                    "Disconnect",
                    "L · logs this node out of the tailnet",
                ));
            }
        }
    }
    pub(super) fn ask_auth_key(core: &mut Core) {
        let mut s = Overlay::input(
            Ret::new(route(), "ts_authkey"),
            "Tailscale auth key",
            "Paste an auth key from your tailnet admin console",
            "",
        );
        s.masked = true;
        s.validate = Some(non_empty);
        s.hint = Some("The key is used once to log this node in and is never shown".into());
        core.open(Overlay::Input(s));
    }
    pub(super) fn ts_post(
        &mut self,
        core: &mut Core,
        tag: &'static str,
        path: &str,
        body: Option<Value>,
    ) {
        self.ts_busy = true;
        let mut req = Request::new(
            "POST",
            format!("{TAILSCALE_PATH}/{path}"),
            route(),
            Purpose::Page {
                tag,
                data: Value::Null,
            },
        );
        if let Some(b) = body {
            req = req.body(b);
        }
        core.submit(req);
    }

    pub(super) fn toggle_https(&mut self, core: &mut Core) {
        match ts_state(self.ts(core)) {
            TsState::Running {
                published: true, ..
            } => core.open(Overlay::confirm(
                Ret::new(route(), "ts_unpublish"),
                "Stop publishing over HTTPS?",
                vec![
                    "The node's tailnet HTTPS address stops answering.".into(),
                    "If you are connected through Tailscale, you will lose this connection.".into(),
                ],
            )),
            TsState::Running { https: true, .. } => {
                self.ts_post(core, "ts_https", "https", Some(json!({"enabled": true})))
            }
            TsState::Running { https: false, .. } => core.toast(
                ToastKind::Info,
                "Enable HTTPS certificates in your tailnet first",
            ),
            _ => core.toast(ToastKind::Info, "Tailscale is not running on this node"),
        }
    }

    pub(super) fn logout(&mut self, core: &mut Core) {
        if !matches!(
            ts_state(self.ts(core)),
            TsState::Running { .. } | TsState::WaitingApproval
        ) {
            core.toast(ToastKind::Info, "Tailscale is not connected");
            return;
        }
        core.open(Overlay::confirm(
            Ret::new(route(), "ts_logout"),
            "Disconnect from Tailscale?",
            vec![
                "Mission Control loses remote access to this node.".into(),
                "If you are connected through Tailscale, you will lose this connection.".into(),
            ],
        ));
    }

    pub(super) fn on_tailscale_reply(&mut self, core: &mut Core, tag: &str, reply: &Reply) {
        self.ts_busy = false;
        match &reply.result {
            Ok(body) => match tag {
                "ts_install" => core.toast(ToastKind::Info, "Installing Tailscale…"),
                "ts_connect" | "ts_authkey" => {
                    self.login_url = body
                        .get("auth_url")
                        .and_then(Value::as_str)
                        .filter(|u| !u.is_empty())
                        .map(str::to_string);
                    if self.login_url.is_some() {
                        core.toast(
                            ToastKind::Info,
                            "Open the login link to approve this node (y copies it)",
                        );
                    } else {
                        core.toast(ToastKind::Success, "Connected to the tailnet");
                    }
                }
                "ts_https" => {
                    let on = body.pointer("/serve/enabled").and_then(Value::as_bool) == Some(true);
                    core.toast(
                        ToastKind::Success,
                        if on {
                            "Published over HTTPS"
                        } else {
                            "Stopped publishing"
                        },
                    );
                }
                "ts_logout" => core.toast(ToastKind::Success, "Disconnected from Tailscale"),
                _ => {}
            },
            Err(e) => {
                let code = e.code();
                let error = match e {
                    crate::rest::RestError::Status { body: Some(b), .. } => {
                        b.get("error").and_then(Value::as_str).map(str::to_string)
                    }
                    _ => None,
                };
                match (code, error.as_deref()) {
                    (_, Some("https_not_enabled_in_tailnet")) => core.toast(
                        ToastKind::Error,
                        format!("HTTPS is off in your tailnet. Enable it at {DNS_ADMIN_URL}"),
                    ),
                    (_, Some("already_installed")) => {
                        core.toast(ToastKind::Info, "Tailscale is already installed")
                    }
                    (_, Some("not_installed")) => {
                        core.toast(ToastKind::Error, "Tailscale is not installed")
                    }
                    _ => core.toast_error("Tailscale action failed", e),
                }
            }
        }
        core.fetch_now(ResourceId::Tailscale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_state_follows_the_status_body() {
        assert_eq!(ts_state(None), TsState::Unknown);
        assert_eq!(
            ts_state(Some(&json!({"installed": false}))),
            TsState::NotInstalled
        );
        assert_eq!(
            ts_state(Some(
                &json!({"installed": false, "install_job": {"state": "running", "log_tail": []}})
            )),
            TsState::Installing
        );
        assert_eq!(
            ts_state(Some(
                &json!({"installed": false, "install_job": {"state": "failed", "log_tail": []}})
            )),
            TsState::InstallFailed
        );
        assert_eq!(
            ts_state(Some(
                &json!({"installed": true, "backend_state": "NeedsLogin"})
            )),
            TsState::NeedsLogin
        );
        assert_eq!(
            ts_state(Some(
                &json!({"installed": true, "backend_state": "NeedsMachineAuth"})
            )),
            TsState::WaitingApproval
        );
        assert_eq!(
            ts_state(Some(&json!({
                "installed": true, "backend_state": "Running", "https_available": true,
                "serve": {"enabled": true, "url": "https://drone-1.example-tailnet.ts.net"}
            }))),
            TsState::Running {
                https: true,
                published: true
            }
        );
    }
}
