//! Hand-rolled argv parser (the workspace has no `clap`).
//!
//! Supports the same surface the bash installer accepts: the profile/name
//! identity flags, the `--upgrade` / `--force` install-mode flags, the
//! branch/channel/version/ref source selectors, the display/camera hardware
//! hints, and the `--uninstall` / `--status` / `--help` actions. Positional
//! arguments are refused.
//!
//! [`FLAGS`] is the single table of the flag surface: it drives the parser,
//! the `--help` text ([`usage`]) and the `flags` example that exports the
//! table as JSON for the reference docs.

mod checks;
mod flags;

pub use checks::fleet_flags_conflict;
pub use flags::{find_flag, usage, FlagSpec, FLAGS};

/// The environment variable that carries a Tailscale auth key, the way to pass
/// one without putting it on the command line.
pub const TAILSCALE_AUTH_KEY_ENV: &str = "ADOS_TAILSCALE_AUTH_KEY";

/// A secret flag value. Its `Debug` form never shows the value, so an `Args`
/// dump in a log line, a panic or a test failure cannot leak it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself, for the one call that needs it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Parsed command-line arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    /// `--profile <v>` — `drone` | `ground_station` | `workstation` | `compute`
    /// | `visor` (the ground-station spelling is normalized; others pass through).
    pub profile: Option<String>,
    /// `--host <v>` — `appliance` (a dedicated box: the agent owns the console,
    /// display, radios and routes) or `personal` (a laptop or desktop somebody
    /// also uses: the agent keeps only the radio, pairing, video and control
    /// services). `None` means detect it, or reuse the persisted
    /// `/etc/ados/host.conf`; see [`crate::host`].
    pub host: Option<String>,
    /// `--name <v>` — mDNS hostname to set.
    pub name: Option<String>,
    /// `--upgrade` — upgrade an existing install in place.
    pub upgrade: bool,
    /// `--force` — clear checkpoints and reinstall from scratch.
    pub force: bool,
    /// `--force-armed` — proceed with an upgrade even when the vehicle is (or
    /// may be) armed. Without it an upgrade of a node with a flight controller
    /// refuses while the vehicle state says armed, is stale, or cannot be read.
    pub force_armed: bool,
    /// `--branch <v>` — install from a git branch (dev path).
    pub branch: Option<String>,
    /// `--channel <v>` — release channel selector.
    pub channel: Option<String>,
    /// `--version <v>` — pin an explicit agent version.
    pub version: Option<String>,
    /// `--ref <v>` — pin every artifact this install places to ONE git
    /// revision: the agent package is checked out at that commit and the
    /// prebuilt service binaries are fetched from that commit's per-revision
    /// release (`rev-<sha>`) instead of the `rev-<sha>` the `prebuilt-main`
    /// manifest names. Requires the `edge` channel (`stable` resolves from a
    /// `v<X.Y.Z>` tag and has no commit addressing). Named `rev` because the
    /// value is a revision; the flag keeps the bootstrap's `--ref` spelling.
    ///
    /// Steps read [`crate::ctx::Ctx::rev`], not this field: an abbreviated value
    /// here is expanded to the full object name once the clone can resolve it.
    pub rev: Option<String>,
    /// `--artifacts <dir>` — install the service binaries from a directory of
    /// locally-built artifacts instead of fetching them from a release.
    ///
    /// This is the bench path: a Linux node (an SBC, or a VM standing in for
    /// one) validating agent code that has not landed yet, which the release
    /// host by definition does not carry. The directory is a SOURCE OF BYTES and
    /// not a bypass — each artifact runs through the same verify → chmod →
    /// atomic-replace → `.prev` retention path a fetched asset does, and each
    /// one must be accompanied by the `<name>.sha256` its build host produced.
    ///
    /// A catalog entry the directory does not carry still comes from the
    /// release, so a one-crate rebuild needs one file, not fifteen. Requires the
    /// `edge` channel (a locally-built artifact cannot carry the CI signature
    /// `stable` demands) and is mutually exclusive with `--ref`.
    pub artifacts: Option<String>,
    /// `--display <v>` — display hardware hint.
    pub display: Option<String>,
    /// `--camera <v>` — camera hardware hint.
    pub camera: Option<String>,
    /// `--wifi-ssid <v>` — join this Wi-Fi network non-interactively during a
    /// headless (flag-driven) install, so the operator can later unplug the
    /// wired cable. The join reuses the same nmcli path as the onboarding
    /// wizard and never touches the interface the SSH session rides on.
    pub wifi_ssid: Option<String>,
    /// `--plugin-key <path>` (repeatable) — an operator/OEM plugin trust key to
    /// copy into `/etc/ados/plugin-keys/` on install, an alternative to dropping
    /// the PEM into `/opt/ados/trust.d/`. Framed generically as trust
    /// provisioning so a defense signer's key never needs to be committed to a
    /// public repo.
    pub plugin_key: Vec<String>,
    /// `--wifi-pass-file <path>` — a file holding the password for
    /// `--wifi-ssid` (omit for an open network). A file, not the password
    /// itself, so the secret never sits in this process's argv where any local
    /// user can read it.
    pub wifi_pass_file: Option<String>,
    /// `--wifi-backup-ssid <v>` — also save this Wi-Fi network, at a lower
    /// autoconnect priority, as the backup NetworkManager joins when the
    /// `--wifi-ssid` network is out of range. Requires `--wifi-ssid`.
    pub wifi_backup_ssid: Option<String>,
    /// `--wifi-backup-pass-file <path>` — a file holding the password for
    /// `--wifi-backup-ssid` (omit for an open network).
    pub wifi_backup_pass_file: Option<String>,
    /// `--hotspot` / `--no-hotspot` — run (or stop running) the fleet hotspot on
    /// a ground station. `None` keeps what `/etc/ados/host.conf` and the config
    /// already say. The last of the two flags wins.
    pub hotspot: Option<bool>,
    /// `--hotspot-ssid <v>` — the hotspot's network name.
    pub hotspot_ssid: Option<String>,
    /// `--hotspot-pass-file <path>` — a file holding the hotspot passphrase, so
    /// the secret never sits in this process's argv.
    pub hotspot_pass_file: Option<String>,
    /// `--fleet-router-ssid <v>` — the network name of the operator's own Wi-Fi
    /// router, for the fleet's drones to join. Turns the fleet router on, beside
    /// the hotspot or without it.
    pub fleet_router_ssid: Option<String>,
    /// `--fleet-router-pass-file <path>` — a file holding that router's
    /// passphrase.
    pub fleet_router_pass_file: Option<String>,
    /// `--country <CC>` — the operating region to pin, in upper case.
    pub country: Option<String>,
    /// `--join-file <path>` — the join file that puts this drone on a ground
    /// station's hotspot or router and in its fleet.
    pub join_file: Option<String>,
    /// `--tile-pack <url|path>` — a PMTiles field tile pack to place in the
    /// ground station's tiles directory (`/var/ados/tiles`), downloaded from a
    /// URL or copied from a local path. The ground station serves it to the
    /// GCS over the LAN. Absent means no pack is touched.
    pub tile_pack: Option<String>,
    /// `--tailscale-auth-key <key>` (or the `ADOS_TAILSCALE_AUTH_KEY`
    /// environment variable) — after the install, install Tailscale, log the
    /// node in to the tailnet with this key and publish it over HTTPS on the
    /// tailnet. Never echoed.
    pub tailscale_auth_key: Option<Secret>,
    /// `--uninstall` — remove the agent.
    pub uninstall: bool,
    /// `--status` — print install status and exit.
    pub status: bool,
    /// `--plain` — force the escape-free line renderer (no animation/color).
    pub plain: bool,
    /// `--quiet` — print only the final summary (and errors).
    pub quiet: bool,
    /// `--json` — machine output on stdout; no progress UI.
    pub json: bool,
    /// `--no-color` — disable color in the rich renderer.
    pub no_color: bool,
    /// `--ascii` — ASCII glyph fallback (no Unicode box/spinner).
    pub ascii: bool,
    /// `--no-rtl-driver` — skip building the RTL8812EU WFB radio driver (a node
    /// with no long-range radio, e.g. workstation/compute, does not need it).
    pub no_rtl_driver: bool,
    /// `--reconstruct` / `--no-reconstruct` — install (or skip) the first-party
    /// Reconstruct extension (reconstruction and perception offload). `None` means
    /// the profile default: on for workstation/compute, off for
    /// drone/ground-station. The last of the two flags wins.
    pub reconstruct: Option<bool>,
    /// `--no-reboot` — never perform the single automatic reboot, even when
    /// provisioning is staged that needs one (a camera/display overlay, an I2C
    /// dtparam). The install then reports `degraded` and NAMES what is staged,
    /// so a deferred reboot is visible rather than silent.
    pub no_reboot: bool,
    /// `--yes` / `-y` — accept the auto-detected defaults and skip the
    /// interactive onboarding wizard (the trust-the-defaults fast path).
    pub yes: bool,
    /// `--non-interactive` — never open the terminal for the onboarding wizard;
    /// force the silent, flag-driven install.
    pub non_interactive: bool,
    /// `--help` — print usage and exit.
    pub help: bool,
}

/// Normalize a profile spelling: the wire/hyphen form `ground-station` and the
/// on-disk/underscore form `ground_station` are the same profile. Everything
/// else (including `drone`) passes through unchanged.
pub fn normalize_profile(raw: &str) -> String {
    match raw {
        "ground-station" | "ground_station" => "ground_station".to_string(),
        other => other.to_string(),
    }
}

impl Args {
    /// Parse from the process arguments (skipping argv[0]), then take a
    /// Tailscale auth key from `ADOS_TAILSCALE_AUTH_KEY` when no flag gave one.
    pub fn from_env() -> Result<Self, ParseError> {
        let mut args = Self::parse(std::env::args().skip(1))?;
        args.apply_auth_key_env(std::env::var(TAILSCALE_AUTH_KEY_ENV).ok());
        Ok(args)
    }

    /// Use `env_value` (the `ADOS_TAILSCALE_AUTH_KEY` value) as the Tailscale
    /// auth key when the command line gave none. The flag wins; a blank value
    /// is no key.
    pub fn apply_auth_key_env(&mut self, env_value: Option<String>) {
        if self.tailscale_auth_key.is_some() {
            return;
        }
        self.tailscale_auth_key = env_value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(Secret::new);
    }

    /// Parse an arbitrary argument iterator. A flag that expects a value but
    /// hits end-of-input or another flag yields a `ParseError`.
    pub fn parse<I, S>(iter: I) -> Result<Self, ParseError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let tokens: Vec<String> = iter.into_iter().map(Into::into).collect();
        let mut args = Args::default();
        let mut i = 0;

        while i < tokens.len() {
            let tok = tokens[i].as_str();
            if let Some(spec) = find_flag(tok) {
                let value = if spec.takes_value {
                    Some(take_value(&tokens, &mut i, spec.name)?)
                } else {
                    None
                };
                args.apply(spec.name, value);
            } else if tok.starts_with('-') {
                return Err(ParseError::UnknownFlag(tok.to_string()));
            } else {
                return Err(ParseError::UnexpectedPositional(tok.to_string()));
            }
            i += 1;
        }

        // Normalize the profile spelling at the parse boundary.
        if let Some(p) = args.profile.take() {
            args.profile = Some(normalize_profile(&p));
        }

        if let Some(backup) = args.wifi_backup_ssid.as_deref() {
            match args.wifi_ssid.as_deref() {
                None => {
                    return Err(ParseError::Conflict(
                        "--wifi-backup-ssid requires --wifi-ssid".to_string(),
                    ))
                }
                Some(main) if main == backup => {
                    return Err(ParseError::Conflict(
                        "--wifi-backup-ssid must name a different network than --wifi-ssid"
                            .to_string(),
                    ))
                }
                Some(_) => {}
            }
        }
        args.check_fleet_flags()?;

        Ok(args)
    }
}

/// Consume the value token following a value-taking flag, advancing the index.
fn take_value(tokens: &[String], i: &mut usize, flag: &str) -> Result<String, ParseError> {
    let next = tokens.get(*i + 1);
    match next {
        Some(v) if !is_flag(v) => {
            *i += 1;
            Ok(v.clone())
        }
        _ => Err(ParseError::MissingValue(flag.to_string())),
    }
}

/// A token is a flag if it begins with `-` and is longer than one char (so a
/// bare `-` would be treated as a value, matching common CLI conventions).
fn is_flag(tok: &str) -> bool {
    tok.starts_with('-') && tok.len() > 1
}

/// Argument-parse failures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// A value-taking flag was the last token, or was followed by a flag.
    #[error("flag {0} expects a value")]
    MissingValue(String),
    /// An unrecognized `--flag`.
    #[error("unknown flag {0}")]
    UnknownFlag(String),
    /// A bare positional argument; the installer takes none.
    #[error("unexpected positional argument {0}")]
    UnexpectedPositional(String),
    /// Flags that cannot be used together as given.
    #[error("{0}")]
    Conflict(String),
}

/// Why this `--display` value cannot be honoured, given the display ids the
/// detected board DECLARES (pure). `None` when it is installable.
///
/// `auto` and `none` are always legal (auto-detect / explicit opt-out). Any
/// other value must be a slug the board declares, because only a declared id
/// has a binding — wiring, overlay, rotation, touch controller — for the
/// overlay installer to apply. `--display` used to be free-form and unchecked,
/// so a typo (or a real id belonging to a different board) silently produced a
/// node with no display and, worse, once drove a hard-coded SPI panel overlay
/// that took HDMI down with it.
///
/// `declared` empty means the board is unknown or declares no display: that
/// cannot validate anything, so any slug is accepted and the overlay installer
/// has the final say.
pub fn display_value_error(value: &str, declared: &[String]) -> Option<String> {
    let v = value.trim();
    if v == "auto" || v == "none" {
        return None;
    }
    if v.is_empty()
        || !v
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Some(format!(
            "--display {value:?} is not a display id: expected auto, none, or a slug \
             (letters, digits, dash, underscore)"
        ));
    }
    if declared.is_empty() {
        return None;
    }
    if declared.iter().any(|d| d == v) {
        return None;
    }
    Some(format!(
        "--display {v} is not declared by this board. Declared: {}. Use auto to \
         auto-detect, or none to opt out.",
        declared.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_args_is_default() {
        let a = Args::parse(Vec::<String>::new()).unwrap();
        assert_eq!(a, Args::default());
    }

    #[test]
    fn tailscale_auth_key_comes_from_the_flag_or_the_environment() {
        let flagged = Args::parse(["--tailscale-auth-key", "tskey-auth-flag"]).unwrap();
        assert_eq!(
            flagged.tailscale_auth_key.as_ref().map(Secret::expose),
            Some("tskey-auth-flag")
        );

        // The flag wins over the environment.
        let mut both = flagged.clone();
        both.apply_auth_key_env(Some("tskey-auth-env".into()));
        assert_eq!(both, flagged);

        // With no flag the environment supplies it; a blank value is no key.
        let mut from_env = Args::default();
        from_env.apply_auth_key_env(Some("  tskey-auth-env \n".into()));
        assert_eq!(
            from_env.tailscale_auth_key.as_ref().map(Secret::expose),
            Some("tskey-auth-env")
        );
        let mut blank = Args::default();
        blank.apply_auth_key_env(Some("   ".into()));
        assert_eq!(blank.tailscale_auth_key, None);
    }

    #[test]
    fn a_tailscale_auth_key_never_shows_in_debug_output() {
        let a = Args::parse(["--tailscale-auth-key", "tskey-auth-k3y"]).unwrap();
        let dump = format!("{a:?}");
        assert!(!dump.contains("tskey-auth-k3y"), "{dump}");
        assert!(dump.contains("<redacted>"), "{dump}");
    }

    #[test]
    fn parses_value_flags() {
        let a = Args::parse([
            "--profile",
            "drone",
            "--name",
            "skynode",
            "--branch",
            "main",
            "--channel",
            "edge",
            "--version",
            "0.49.38",
            "--display",
            "spi-lcd",
            "--camera",
            "uvc",
        ])
        .unwrap();
        assert_eq!(a.profile.as_deref(), Some("drone"));
        assert_eq!(a.name.as_deref(), Some("skynode"));
        assert_eq!(a.branch.as_deref(), Some("main"));
        assert_eq!(a.channel.as_deref(), Some("edge"));
        assert_eq!(a.version.as_deref(), Some("0.49.38"));
        assert_eq!(a.display.as_deref(), Some("spi-lcd"));
        assert_eq!(a.camera.as_deref(), Some("uvc"));
    }

    #[test]
    fn parses_bool_flags() {
        let a = Args::parse(["--upgrade", "--force"]).unwrap();
        assert!(a.upgrade);
        assert!(a.force);
        assert!(!a.uninstall);
    }

    #[test]
    fn no_rtl_driver_flag_parses() {
        assert!(Args::parse(["--no-rtl-driver"]).unwrap().no_rtl_driver);
        assert!(!Args::default().no_rtl_driver);
    }

    #[test]
    fn reconstruct_flags_parse_to_an_explicit_choice() {
        assert_eq!(
            Args::parse(["--reconstruct"]).unwrap().reconstruct,
            Some(true)
        );
        assert_eq!(
            Args::parse(["--no-reconstruct"]).unwrap().reconstruct,
            Some(false)
        );
        // Absent means "the profile decides", not off.
        assert_eq!(Args::default().reconstruct, None);
        // The last flag wins, so a wrapper can append an override.
        assert_eq!(
            Args::parse(["--reconstruct", "--no-reconstruct"])
                .unwrap()
                .reconstruct,
            Some(false)
        );
        assert_eq!(
            Args::parse(["--no-reconstruct", "--reconstruct"])
                .unwrap()
                .reconstruct,
            Some(true)
        );
    }

    #[test]
    fn parses_wifi_flags() {
        // An SSID can carry spaces and symbols (quoted by the shell).
        let a = Args::parse([
            "--wifi-ssid",
            "Home Net",
            "--wifi-pass-file",
            "/root/wifi.pass",
        ])
        .unwrap();
        assert_eq!(a.wifi_ssid.as_deref(), Some("Home Net"));
        assert_eq!(a.wifi_pass_file.as_deref(), Some("/root/wifi.pass"));
        // Both absent by default (no headless Wi-Fi join unless requested).
        assert!(Args::default().wifi_ssid.is_none());
        assert!(Args::default().wifi_pass_file.is_none());
        // An SSID with no password parses (open network).
        let open = Args::parse(["--wifi-ssid", "cafe"]).unwrap();
        assert_eq!(open.wifi_ssid.as_deref(), Some("cafe"));
        assert!(open.wifi_pass_file.is_none());
        // The password itself is no longer accepted on the command line.
        assert!(Args::parse(["--wifi-ssid", "cafe", "--wifi-pass", "s3cr3t"]).is_err());
    }

    #[test]
    fn parses_the_backup_wifi_flags() {
        let a = Args::parse([
            "--wifi-ssid",
            "example-net",
            "--wifi-backup-ssid",
            "example-net-backup",
            "--wifi-backup-pass-file",
            "/root/backup.pass",
        ])
        .unwrap();
        assert_eq!(a.wifi_backup_ssid.as_deref(), Some("example-net-backup"));
        assert_eq!(
            a.wifi_backup_pass_file.as_deref(),
            Some("/root/backup.pass")
        );
        assert!(Args::default().wifi_backup_ssid.is_none());
        // An open backup network needs no password file.
        let open =
            Args::parse(["--wifi-ssid", "example-net", "--wifi-backup-ssid", "cafe"]).unwrap();
        assert!(open.wifi_backup_pass_file.is_none());
    }

    #[test]
    fn a_backup_wifi_needs_a_different_main_network() {
        assert!(matches!(
            Args::parse(["--wifi-backup-ssid", "example-net-backup"]),
            Err(ParseError::Conflict(_))
        ));
        assert!(matches!(
            Args::parse([
                "--wifi-ssid",
                "example-net",
                "--wifi-backup-ssid",
                "example-net"
            ]),
            Err(ParseError::Conflict(_))
        ));
    }

    #[test]
    fn wizard_gate_flags_parse() {
        let y = Args::parse(["--yes"]).unwrap();
        assert!(y.yes);
        assert!(Args::parse(["-y"]).unwrap().yes);
        let ni = Args::parse(["--non-interactive"]).unwrap();
        assert!(ni.non_interactive);
        // Neither is set by default.
        assert!(!Args::default().yes);
        assert!(!Args::default().non_interactive);
    }

    #[test]
    fn a_positional_argument_and_the_retired_pair_flag_are_refused() {
        assert_eq!(
            Args::parse(["ABCD-1234"]),
            Err(ParseError::UnexpectedPositional("ABCD-1234".to_string()))
        );
        assert_eq!(
            Args::parse(["--pair", "ABCD-1234"]),
            Err(ParseError::UnknownFlag("--pair".to_string()))
        );
    }

    #[test]
    fn ground_station_profile_is_normalized() {
        let hyphen = Args::parse(["--profile", "ground-station"]).unwrap();
        assert_eq!(hyphen.profile.as_deref(), Some("ground_station"));
        let under = Args::parse(["--profile", "ground_station"]).unwrap();
        assert_eq!(under.profile.as_deref(), Some("ground_station"));
    }

    #[test]
    fn visor_profile_parses() {
        let a = Args::parse(["--profile", "visor"]).unwrap();
        assert_eq!(a.profile.as_deref(), Some("visor"));
        assert_eq!(normalize_profile("visor"), "visor");
    }

    #[test]
    fn missing_value_errors() {
        let err = Args::parse(["--profile"]).unwrap_err();
        assert_eq!(err, ParseError::MissingValue("--profile".to_string()));
        // A flag immediately following a value-taking flag also errors.
        let err2 = Args::parse(["--name", "--force"]).unwrap_err();
        assert_eq!(err2, ParseError::MissingValue("--name".to_string()));
    }

    #[test]
    fn unknown_flag_errors() {
        let err = Args::parse(["--bogus"]).unwrap_err();
        assert_eq!(err, ParseError::UnknownFlag("--bogus".to_string()));
    }

    #[test]
    fn help_short_and_long() {
        assert!(Args::parse(["-h"]).unwrap().help);
        assert!(Args::parse(["--help"]).unwrap().help);
    }

    #[test]
    fn parses_the_revision_pin() {
        // The bootstrap used to strip `--ref` before exec'ing the installer
        // because the installer rejected the flag; it now forwards it, so an
        // unrecognised `--ref` would abort every pinned Linux install.
        let a = Args::parse(["--ref", "3b4b8dee"]).unwrap();
        assert_eq!(a.rev.as_deref(), Some("3b4b8dee"));
        assert!(Args::default().rev.is_none());
    }

    #[test]
    fn a_ref_with_no_value_is_refused_rather_than_read_as_no_pin() {
        // "--ref" swallowing the next flag, or defaulting to no pin, would
        // install tip-of-branch under the impression it had pinned something.
        assert_eq!(
            Args::parse(["--ref"]).unwrap_err(),
            ParseError::MissingValue("--ref".to_string())
        );
        assert_eq!(
            Args::parse(["--ref", "--profile", "drone"]).unwrap_err(),
            ParseError::MissingValue("--ref".to_string())
        );
    }

    #[test]
    fn parses_the_local_artifacts_directory() {
        let a = Args::parse(["--artifacts", "/srv/build/release"]).unwrap();
        assert_eq!(a.artifacts.as_deref(), Some("/srv/build/release"));
        assert!(Args::default().artifacts.is_none());
        // A value-less flag must not swallow the next one and read as "no local
        // artifacts": that would silently install the released binaries on a
        // bench that asked for its own build.
        assert_eq!(
            Args::parse(["--artifacts"]).unwrap_err(),
            ParseError::MissingValue("--artifacts".to_string())
        );
        assert_eq!(
            Args::parse(["--artifacts", "--profile", "drone"]).unwrap_err(),
            ParseError::MissingValue("--artifacts".to_string())
        );
    }

    #[test]
    fn display_auto_and_none_are_always_accepted() {
        let declared = vec!["waveshare35a".to_string()];
        assert_eq!(display_value_error("auto", &declared), None);
        assert_eq!(display_value_error("none", &declared), None);
        assert_eq!(display_value_error("auto", &[]), None);
    }

    #[test]
    fn an_id_the_board_does_not_declare_is_refused() {
        // A real board-declared id belonging to ANOTHER board, and a typo. Both
        // used to be accepted; on a ground station the second one even drove a
        // hard-coded SPI panel overlay that took HDMI down with it.
        let declared = vec!["waveshare35a".to_string()];
        let err = display_value_error("hdmi_touch_xpt2046", &declared).expect("refused");
        assert!(err.contains("not declared"), "{err}");
        assert!(err.contains("waveshare35a"), "{err}");
        assert!(display_value_error("waveshare35", &declared).is_some());
        // A declared id passes.
        assert_eq!(display_value_error("waveshare35a", &declared), None);
    }

    #[test]
    fn a_non_slug_is_refused_even_when_the_board_is_unknown() {
        // Nothing to validate against still rejects a value that cannot be a
        // display id — it would reach a shell argument.
        assert!(display_value_error("../../etc/passwd", &[]).is_some());
        assert!(display_value_error("panel; reboot", &[]).is_some());
        assert!(display_value_error("", &[]).is_some());
        // An unknown board cannot validate a well-formed slug, so it accepts
        // and the overlay installer has the final say.
        assert_eq!(display_value_error("some_panel-2", &[]), None);
    }
}
