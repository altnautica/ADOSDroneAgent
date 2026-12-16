//! Settings page: REMOTE ACCESS › Remote access.
//!
//! Tailscale first, from `GET /api/remote-access/tailscale`: its state, the
//! login link while a login is pending (`y` copies it), Install and Connect
//! actions, `h` to publish the node over HTTPS on the tailnet or stop it, and
//! `L` to log the node out (confirmed). Below it the Cloudflare tunnel state
//! from the setup status, and `t` to paste a tunnel token (or the whole
//! `cloudflared service install` command) →
//! `POST /api/v1/setup/remote-access/cloudflare {token_or_script}`.

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::Frame;
use serde_json::{json, Value};

use super::kit;
use crate::app::{Core, FrameOut, Hit};
use crate::keymap::{Command, PageKeys};
use crate::overlay::{Overlay, OverlayResult, Ret};
use crate::poll::{ResourceId, Sub};
use crate::settings::page::{Bespoke, BespokeId};
use crate::settings::rows_view::{self, Item, RowsState};
use crate::toast::ToastKind;
use crate::worker::{Purpose, Reply, Request, Route};

const TAILSCALE_PATH: &str = "/api/remote-access/tailscale";
const TAILSCALE_MS: u64 = 3000;
const MACHINES_URL: &str = "https://login.tailscale.com/admin/machines";
const DNS_ADMIN_URL: &str = "https://login.tailscale.com/admin/dns";

fn route() -> Route {
    Route::page(BespokeId::RemoteAccess.id())
}

fn non_empty(v: &str) -> Result<(), String> {
    if v.trim().is_empty() {
        Err("Paste a token".into())
    } else {
        Ok(())
    }
}

#[derive(Default)]
pub struct Page {
    rows: RowsState,
    busy: bool,
    /// A Tailscale action is in flight.
    ts_busy: bool,
    /// The login link the last Connect answered with, kept until the state
    /// stops asking for a login.
    login_url: Option<String>,
}

fn yes_no(v: Option<&Value>) -> &'static str {
    match v.and_then(Value::as_bool) {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

/// What the Tailscale block shows, derived from the status body.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TsState {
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

fn ts_state(v: Option<&Value>) -> TsState {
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
    fn ts<'a>(&self, core: &'a Core) -> Option<&'a Value> {
        core.value(&ResourceId::Tailscale)
    }

    /// The pending login link: the status's own, else the one Connect returned.
    fn auth_url(&self, core: &Core) -> Option<String> {
        if !matches!(ts_state(self.ts(core)), TsState::NeedsLogin) {
            return None;
        }
        kit::text(self.ts(core), "auth_url")
            .map(str::to_string)
            .or_else(|| self.login_url.clone())
    }

    fn tailscale_items(&self, core: &Core, items: &mut Vec<Item>) {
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

    fn items(&self, core: &Core) -> Vec<Item> {
        let t = &core.theme;
        let s = kit::setup(core);
        let ra = s.and_then(|v| v.get("remote_access"));
        let mut items = Vec::new();
        self.tailscale_items(core, &mut items);
        items.push(Item::Header("Cloudflare tunnel".into()));
        if let Some(note) = kit::resource_note(core, &ResourceId::SetupStatus, "the setup status") {
            items.push(note);
        }
        items.push(rows_view::info(
            core,
            "Provider",
            kit::text(s, "remote_access.provider").unwrap_or("none"),
        ));
        items.push(rows_view::info(
            core,
            "Enabled",
            yes_no(ra.and_then(|r| r.get("enabled"))),
        ));
        items.push(rows_view::info(
            core,
            "Token configured",
            yes_no(ra.and_then(|r| r.get("configured"))),
        ));
        let status = kit::text(s, "remote_access.status").unwrap_or("disabled");
        let (glyph, color) = match status {
            "running" => (core.sym.ok, t.success()),
            "error" => (core.sym.err, t.error()),
            "stopped" => (core.sym.warn, t.warning()),
            _ => (core.sym.info, t.muted()),
        };
        items.push(Item::Text(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{:<20}  ", "Status"), t.dim()),
            Span::styled(format!("{glyph} {status}"), Style::default().fg(color)),
        ])));
        if let Some(err) = kit::text(s, "remote_access.error") {
            items.push(rows_view::note(core, err.to_string(), true));
        }
        let urls: Vec<String> = ra
            .and_then(|r| r.get("public_urls"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if !urls.is_empty() {
            items.push(Item::Header("Public URLs".into()));
            for (i, u) in urls.iter().enumerate() {
                items.push(Item::Entry {
                    key: format!("url{i}"),
                    line: Line::from(Span::styled(u.clone(), t.text())),
                });
            }
        }
        let detail = if self.busy {
            format!(
                "{} Installing…",
                core.sym.spinner_frame(core.frame as usize)
            )
        } else {
            "t · a stored token is never shown".into()
        };
        items.push(kit::action(core, "token", "Set tunnel token", &detail));
        items
    }

    fn ask_token(core: &mut Core) {
        let mut s = Overlay::input(
            Ret::new(route(), "token"),
            "Tunnel token",
            "Paste a Cloudflare tunnel token, or the whole cloudflared service install command",
            "",
        );
        s.masked = true;
        s.validate = Some(non_empty);
        s.hint = Some("The agent stores it, enables the tunnel and restarts it".into());
        core.open(Overlay::Input(s));
    }

    fn ask_auth_key(core: &mut Core) {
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

    /// The text of the focused copyable row (a URL or the login link).
    fn copyable(&self, core: &Core, items: &[Item]) -> Option<String> {
        let key = self.rows.focused_key(items)?;
        match key {
            "ts_login" => return self.auth_url(core),
            "ts_url" => return kit::text(self.ts(core), "serve.url").map(str::to_string),
            "ts_machines" => return Some(MACHINES_URL.into()),
            "ts_dns_admin" => return Some(DNS_ADMIN_URL.into()),
            _ => {}
        }
        let i: usize = key.strip_prefix("url")?.parse().ok()?;
        kit::setup(core)?
            .get("remote_access")?
            .get("public_urls")?
            .get(i)?
            .as_str()
            .map(str::to_string)
    }

    fn ts_post(&mut self, core: &mut Core, tag: &'static str, path: &str, body: Option<Value>) {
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

    fn toggle_https(&mut self, core: &mut Core) {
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

    fn logout(&mut self, core: &mut Core) {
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

    fn on_tailscale_reply(&mut self, core: &mut Core, tag: &str, reply: &Reply) {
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

impl Bespoke for Page {
    fn subs(&self, _core: &Core) -> Vec<Sub> {
        vec![
            kit::setup_sub(),
            Sub::every_ms(ResourceId::Tailscale, TAILSCALE_PATH, TAILSCALE_MS),
        ]
    }

    fn keys(&self) -> Option<PageKeys> {
        Some(PageKeys::RemoteAccess)
    }

    fn on_command(&mut self, core: &mut Core, cmd: Command) -> bool {
        let items = self.items(core);
        if kit::nav(&mut self.rows, &items, cmd) {
            return true;
        }
        match cmd {
            Command::PasteToken => Self::ask_token(core),
            Command::TailscaleHttps => self.toggle_https(core),
            Command::TailscaleLogout => self.logout(core),
            Command::Activate => match self.rows.focused_key(&items) {
                Some("ts_install") => self.ts_post(core, "ts_install", "install", None),
                Some("ts_connect") => self.ts_post(core, "ts_connect", "connect", Some(json!({}))),
                Some("ts_authkey") => Self::ask_auth_key(core),
                Some("ts_https") => self.toggle_https(core),
                Some("ts_logout") => self.logout(core),
                Some("token") => Self::ask_token(core),
                _ => match self.copyable(core, &items) {
                    Some(u) => core.copy(&u),
                    None => return false,
                },
            },
            Command::Copy => match self.copyable(core, &items) {
                Some(u) => core.copy(&u),
                None => return false,
            },
            _ => return false,
        }
        true
    }

    fn on_overlay(&mut self, core: &mut Core, ret: Ret, result: OverlayResult) {
        match (ret.tag, result) {
            ("token", OverlayResult::Text(token)) => {
                self.busy = true;
                core.submit(
                    Request::new(
                        "POST",
                        "/api/v1/setup/remote-access/cloudflare",
                        route(),
                        Purpose::Page {
                            tag: "token",
                            data: Value::Null,
                        },
                    )
                    .body(json!({ "token_or_script": token.trim() })),
                );
            }
            ("ts_authkey", OverlayResult::Text(key)) => self.ts_post(
                core,
                "ts_authkey",
                "connect",
                Some(json!({ "auth_key": key.trim() })),
            ),
            ("ts_unpublish", OverlayResult::Confirmed) => {
                self.ts_post(core, "ts_https", "https", Some(json!({"enabled": false})))
            }
            ("ts_logout", OverlayResult::Confirmed) => {
                self.login_url = None;
                self.ts_post(core, "ts_logout", "logout", None)
            }
            _ => {}
        }
    }

    fn on_reply(&mut self, core: &mut Core, reply: Reply) {
        let Purpose::Page { tag, .. } = reply.purpose else {
            return;
        };
        if tag.starts_with("ts_") {
            self.on_tailscale_reply(core, tag, &reply);
            return;
        }
        if tag != "token" {
            return;
        }
        self.busy = false;
        match &reply.result {
            Ok(body) => {
                let msg = body
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|m| !m.is_empty());
                if body.get("ok").and_then(Value::as_bool) == Some(true) {
                    core.toast(
                        ToastKind::Success,
                        msg.unwrap_or("Cloudflare tunnel token installed."),
                    );
                    core.flash("remote_access:token", true);
                } else {
                    core.toast(
                        ToastKind::Error,
                        msg.unwrap_or("The token was not accepted."),
                    );
                    core.flash("remote_access:token", false);
                }
            }
            Err(e) => {
                core.toast_error("Could not install the tunnel token", e);
                core.flash("remote_access:token", false);
            }
        }
        core.fetch_now(ResourceId::SetupStatus);
    }

    fn on_click(&mut self, core: &mut Core, hit: &Hit) {
        let items = self.items(core);
        kit::click(&mut self.rows, &items, hit);
    }

    fn render(&mut self, f: &mut Frame, area: Rect, core: &Core, out: &mut FrameOut) {
        let items = self.items(core);
        rows_view::render(
            f,
            area,
            core,
            &items,
            &mut self.rows,
            "remote_access:",
            true,
            out,
        );
    }

    fn context_line(&self, core: &Core) -> Option<String> {
        let items = self.items(core);
        match self.rows.focused_key(&items)? {
            "token" => Some(
                "Install a remotely managed Cloudflare Tunnel; a stored token is never shown"
                    .into(),
            ),
            "ts_install" => Some("Install Tailscale with its official script".into()),
            "ts_connect" => Some("Log this node in to your tailnet".into()),
            "ts_authkey" => Some("Log in unattended with an auth key".into()),
            "ts_https" => Some("Publish this node at an HTTPS address on your tailnet".into()),
            "ts_logout" => Some("Log this node out of the tailnet".into()),
            _ => Some("Enter or y copies the link".into()),
        }
    }

    fn animating(&self, _core: &Core) -> bool {
        self.busy || self.ts_busy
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
