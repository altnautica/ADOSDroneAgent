//! The installer flag table: one row per flag, driving the parser, the
//! `--help` text and the JSON export used by the reference docs.

use super::Args;

/// One installer flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagSpec {
    /// Long spelling, e.g. `--profile`.
    pub name: &'static str,
    /// Optional short alias, e.g. `-y`.
    pub short: Option<&'static str>,
    /// Whether the flag consumes the next token as its value.
    pub takes_value: bool,
    /// Placeholder shown in help, e.g. `<hostname>`.
    pub value_name: Option<&'static str>,
    /// Help text (may span lines; continuation lines are indented in `--help`).
    pub help: &'static str,
}

const fn flag(name: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        name,
        short: None,
        takes_value: false,
        value_name: None,
        help,
    }
}

const fn valued(name: &'static str, value_name: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        name,
        short: None,
        takes_value: true,
        value_name: Some(value_name),
        help,
    }
}

const fn with_short(mut f: FlagSpec, short: &'static str) -> FlagSpec {
    f.short = Some(short);
    f
}

/// Every flag the installer accepts, in `--help` order.
pub const FLAGS: &[FlagSpec] = &[
    valued(
        "--profile",
        "<drone|ground_station|workstation|compute|visor>",
        "Agent profile to install",
    ),
    valued(
        "--host",
        "<appliance|personal>",
        "Host kind: appliance (dedicated box) or personal (your laptop or\n\
         desktop); detected when omitted",
    ),
    valued("--name", "<hostname>", "mDNS hostname to set"),
    flag(
        "--no-rtl-driver",
        "Skip the RTL8812EU WFB radio driver build",
    ),
    flag(
        "--reconstruct",
        "Install the Reconstruct extension (reconstruction and\n\
         perception offload). Default: on for workstation and compute, off for drone\n\
         and ground station. An installed extension is left alone; plugin\n\
         auto-update keeps it current. The last of --reconstruct and\n\
         --no-reconstruct wins.",
    ),
    flag("--no-reconstruct", "Skip the Reconstruct extension"),
    flag(
        "--no-reboot",
        "Do not perform the single automatic reboot when provisioning needs\n\
         one (a camera/display overlay, an I2C dtparam). The install then\n\
         reports degraded and names what is still staged.",
    ),
    flag("--upgrade", "Upgrade an existing install in place"),
    flag("--force", "Clear checkpoints and reinstall"),
    flag(
        "--force-armed",
        "Proceed with an upgrade even when the vehicle is (or may be) armed",
    ),
    valued("--branch", "<name>", "Install from a git branch (dev)"),
    valued("--channel", "<name>", "Release channel selector"),
    valued("--version", "<ver>", "Pin an explicit agent version"),
    valued(
        "--ref",
        "<commit>",
        "Pin the agent package AND the prebuilt binaries to one revision,\n\
         from that commit's rev-<sha> release. Requires the edge channel.",
    ),
    valued(
        "--artifacts",
        "<dir>",
        "Install the service binaries from this directory of locally-built\n\
         artifacts instead of fetching them. Each file is named for its\n\
         service (ados-video) or its release asset (ados-video-aarch64) and\n\
         needs its <name>.sha256 beside it; a service the directory does not\n\
         carry still comes from the release. Requires the edge channel; not\n\
         combinable with --ref. Linux only.",
    ),
    valued(
        "--display",
        "<auto|none|id>",
        "Display selection. `auto` (the ground-station default) auto-detects\n\
         a panel; `none` opts out; an explicit id must be one the detected\n\
         board declares.",
    ),
    valued("--camera", "<hint>", "Camera hardware hint"),
    valued(
        "--wifi-ssid",
        "<ssid>",
        "Join this Wi-Fi network during a headless install (so the wired\n\
         cable can be unplugged)",
    ),
    valued(
        "--wifi-pass-file",
        "<path>",
        "File holding the --wifi-ssid password (omit if open; keeps it off\n\
         the command line)",
    ),
    valued(
        "--wifi-backup-ssid",
        "<ssid>",
        "Also save this Wi-Fi network as a lower-priority backup during a\n\
         headless install (requires --wifi-ssid)",
    ),
    valued(
        "--wifi-backup-pass-file",
        "<path>",
        "File holding the --wifi-backup-ssid password (omit if open)",
    ),
    flag(
        "--hotspot",
        "Ground station: run the hotspot the fleet's drones join, on every\n\
         capable Wi-Fi adapter. A desktop PC keeps its desktop, login screen,\n\
         sleep, updates and own Wi-Fi; its control page opens to the network\n\
         so drones can reach it. An upgrade without the flag keeps the stored\n\
         choice. Give --country with it: the 5 GHz channels depend on it.\n\
         Linux only.",
    ),
    flag(
        "--no-hotspot",
        "Turn that hotspot off again. The last of --hotspot and --no-hotspot\n\
         wins.",
    ),
    valued(
        "--hotspot-ssid",
        "<ssid>",
        "Hotspot network name, starting with ADOS-GS- (requires --hotspot;\n\
         generated when omitted)",
    ),
    valued(
        "--hotspot-pass-file",
        "<path>",
        "File holding the hotspot passphrase, 8 to 63 characters (requires\n\
         --hotspot; generated when omitted)",
    ),
    valued(
        "--fleet-router-ssid",
        "<ssid>",
        "Ground station: the fleet's drones join this network of your own\n\
         Wi-Fi router, which this computer is wired to. Works with or without\n\
         --hotspot. A desktop PC opens its control page to the network so\n\
         drones can reach it. An upgrade without the flag keeps the stored\n\
         choice (requires --fleet-router-pass-file). Linux only.",
    ),
    valued(
        "--fleet-router-pass-file",
        "<path>",
        "File holding that router's passphrase, 8 to 63 characters (requires\n\
         --fleet-router-ssid)",
    ),
    valued(
        "--country",
        "<CC>",
        "Two-letter code of the country the radios operate in, for example\n\
         IN. Pins the operating region for the hotspot and the long-range\n\
         radio.",
    ),
    valued(
        "--join-file",
        "<path>",
        "Drone: join a ground station's network and fleet with this file\n\
         (ados-join.json). The drone keeps trying until the ground station\n\
         is in range. Linux only.",
    ),
    with_short(
        valued(
            "--plugin-key",
            "<path>",
            "Plugin trust key (PEM) to copy into /etc/ados/plugin-keys/ on\n\
             install. Repeatable.",
        ),
        "-k",
    ),
    valued(
        "--tile-pack",
        "<url|path>",
        "Place this PMTiles field tile pack (<name>.pmtiles) in the ground\n\
         station's tiles directory, downloaded from a URL or copied from a\n\
         local path, so the GCS can render maps from it with no internet.\n\
         Linux only.",
    ),
    valued(
        "--tailscale-auth-key",
        "<key>",
        "After the install, install Tailscale, log this node in to your\n\
         tailnet with this auth key and publish it over HTTPS on the tailnet.\n\
         The ADOS_TAILSCALE_AUTH_KEY environment variable does the same and keeps\n\
         the key off the command line. The key is never echoed. Linux only.",
    ),
    flag("--uninstall", "Remove the agent"),
    flag("--status", "Print install status and exit"),
    flag("--plain", "Plain line output (no animation/color)"),
    flag("--quiet", "Print only the final summary"),
    flag("--json", "Machine output on stdout; no progress UI"),
    flag("--no-color", "Disable color in the progress UI"),
    flag("--ascii", "ASCII glyph fallback"),
    with_short(
        flag(
            "--yes",
            "Accept the detected defaults; skip the interactive setup and\n\
             install right away",
        ),
        "-y",
    ),
    flag(
        "--non-interactive",
        "Never prompt; run the silent, flag-driven install (the identity\n\
         flags above are the automation surface)",
    ),
    with_short(flag("--help", "Print this help and exit"), "-h"),
];

/// Look a token up in [`FLAGS`] by its long or short spelling.
pub fn find_flag(tok: &str) -> Option<&'static FlagSpec> {
    FLAGS.iter().find(|f| f.name == tok || f.short == Some(tok))
}

/// The `--help` text, rendered from [`FLAGS`].
pub fn usage() -> String {
    const COL: usize = 39;
    let mut out = String::from(
        "ados-installer — install / upgrade the ADOS Drone Agent\n\n\
         USAGE:\n    ados-installer [OPTIONS]\n\nOPTIONS:\n",
    );
    for f in FLAGS {
        let mut head = String::from("    ");
        if let Some(s) = f.short {
            head.push_str(s);
            head.push_str(", ");
        }
        head.push_str(f.name);
        if let Some(v) = f.value_name {
            head.push(' ');
            head.push_str(v);
        }
        let mut lines = f.help.lines();
        let first = lines.next().unwrap_or("");
        if head.chars().count() < COL {
            let pad = COL - head.chars().count();
            out.push_str(&format!("{head}{}{first}\n", " ".repeat(pad)));
        } else {
            out.push_str(&format!("{head}\n{}{first}\n", " ".repeat(COL)));
        }
        for l in lines {
            out.push_str(&format!("{}{}\n", " ".repeat(COL), l.trim_start()));
        }
    }
    out.push_str(
        "\nOn a fresh, interactive install with none of the identity flags set, an\n\
         onboarding wizard walks you through the setup. It is skipped automatically\n\
         whenever a decisive flag is given, in --json/--quiet/CI, or when no terminal\n\
         is attached.\n",
    );
    out
}

impl Args {
    /// Record one parsed flag (by its canonical long name) on `self`. Every
    /// name in [`FLAGS`] has an arm; `value` is `Some` exactly for the
    /// value-taking flags.
    pub(super) fn apply(&mut self, name: &str, value: Option<String>) {
        match name {
            "--upgrade" => self.upgrade = true,
            "--force" => self.force = true,
            "--force-armed" => self.force_armed = true,
            "--uninstall" => self.uninstall = true,
            "--status" => self.status = true,
            "--plain" => self.plain = true,
            "--quiet" => self.quiet = true,
            "--json" => self.json = true,
            "--no-color" => self.no_color = true,
            "--ascii" => self.ascii = true,
            "--no-rtl-driver" => self.no_rtl_driver = true,
            "--reconstruct" => self.reconstruct = Some(true),
            "--no-reconstruct" => self.reconstruct = Some(false),
            "--no-reboot" => self.no_reboot = true,
            "--yes" => self.yes = true,
            "--non-interactive" => self.non_interactive = true,
            "--help" => self.help = true,
            "--profile" => self.profile = value,
            "--host" => self.host = value,
            "--name" => self.name = value,
            "--branch" => self.branch = value,
            "--channel" => self.channel = value,
            "--version" => self.version = value,
            "--ref" => self.rev = value,
            "--artifacts" => self.artifacts = value,
            "--display" => self.display = value,
            "--camera" => self.camera = value,
            "--wifi-ssid" => self.wifi_ssid = value,
            "--wifi-pass-file" => self.wifi_pass_file = value,
            "--wifi-backup-ssid" => self.wifi_backup_ssid = value,
            "--wifi-backup-pass-file" => self.wifi_backup_pass_file = value,
            "--hotspot" => self.hotspot = Some(true),
            "--no-hotspot" => self.hotspot = Some(false),
            "--hotspot-ssid" => self.hotspot_ssid = value,
            "--hotspot-pass-file" => self.hotspot_pass_file = value,
            "--fleet-router-ssid" => self.fleet_router_ssid = value,
            "--fleet-router-pass-file" => self.fleet_router_pass_file = value,
            "--country" => self.country = value,
            "--join-file" => self.join_file = value,
            "--plugin-key" => self.plugin_key.extend(value),
            "--tile-pack" => self.tile_pack = value,
            "--tailscale-auth-key" => self.tailscale_auth_key = value.map(super::Secret::new),
            other => unreachable!("flag {other} is in FLAGS but has no apply arm"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_table_parses_every_flag() {
        for f in FLAGS {
            let mut argv = vec![f.name.to_string()];
            if f.takes_value {
                let value = match f.name {
                    "--country" => "IN",
                    "--hotspot-ssid" => "ADOS-GS-FIELD",
                    _ => "value",
                };
                argv.push(value.into());
            }
            // Flags accepted only alongside the one they refine.
            match f.name {
                "--wifi-backup-ssid" => {
                    argv.extend(["--wifi-ssid".to_string(), "primary".to_string()]);
                }
                "--hotspot-ssid" | "--hotspot-pass-file" => argv.push("--hotspot".into()),
                "--fleet-router-ssid" => {
                    argv.extend(["--fleet-router-pass-file".into(), "/root/p".into()]);
                }
                "--fleet-router-pass-file" => {
                    argv.extend(["--fleet-router-ssid".into(), "Field".into()]);
                }
                _ => {}
            }
            let parsed = Args::parse(argv.clone())
                .unwrap_or_else(|e| panic!("{} did not parse: {e}", f.name));
            assert_ne!(parsed, Args::default(), "{} changed nothing", f.name);
            if let Some(s) = f.short {
                argv[0] = s.to_string();
                assert_eq!(Args::parse(argv).unwrap(), parsed, "{s} != {}", f.name);
            }
            assert_eq!(f.takes_value, f.value_name.is_some(), "{}", f.name);
            assert!(usage().contains(f.name), "{} missing from usage", f.name);
        }
    }

    #[test]
    fn flag_names_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for f in FLAGS {
            assert!(seen.insert(f.name), "duplicate {}", f.name);
            if let Some(s) = f.short {
                assert!(seen.insert(s), "duplicate {s}");
            }
        }
    }
}
