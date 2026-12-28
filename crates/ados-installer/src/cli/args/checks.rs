//! What the fleet flags (`--hotspot*`, `--country`, `--join-file`) accept, and
//! which profile each belongs to.

use super::{Args, ParseError};

/// The assigned ISO 3166-1 alpha-2 codes. An unassigned one (`UK`, `XX`) has no
/// regulatory entry, so an access point told to use it never comes up.
const COUNTRIES: &str = "\
AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ BL \
BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV \
CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR GA GB GD \
GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IM \
IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK \
LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW \
MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR \
PS PT PW PY QA RE RO RS RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS \
ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY \
UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW";

/// The prefix of every ground station's network name. The access point
/// manager broadcasts no other name.
const SSID_PREFIX: &str = "ADOS-GS-";

/// The upper-case form of a country code, or `None` when it is not one.
fn country_code(raw: &str) -> Option<String> {
    let code = raw.trim().to_ascii_uppercase();
    (code.len() == 2 && COUNTRIES.split(' ').any(|c| c == code)).then_some(code)
}

/// Whether the access point can broadcast `ssid`.
fn usable_ssid(ssid: &str) -> bool {
    ssid.len() <= 32
        && ssid
            .strip_prefix(SSID_PREFIX)
            .is_some_and(|rest| !rest.is_empty())
        && !ssid.chars().any(char::is_control)
}

impl Args {
    /// Check the fleet flags against each other and normalize `--country`.
    pub(super) fn check_fleet_flags(&mut self) -> Result<(), ParseError> {
        let conflict = |why: String| Err(ParseError::Conflict(why));
        for (flag, given) in [
            ("--hotspot-ssid", self.hotspot_ssid.is_some()),
            ("--hotspot-pass-file", self.hotspot_pass_file.is_some()),
        ] {
            if given && self.hotspot != Some(true) {
                return conflict(format!("{flag} requires --hotspot"));
            }
        }
        if let Some(ssid) = self.hotspot_ssid.as_deref() {
            if !usable_ssid(ssid) {
                return conflict(format!(
                    "--hotspot-ssid {ssid:?} cannot be used: the name must start with \
                     {SSID_PREFIX} and be at most 32 bytes"
                ));
            }
        }
        if let Some(raw) = self.country.take() {
            let Some(code) = country_code(&raw) else {
                return conflict(format!(
                    "--country {raw:?} is not a two-letter country code (for example IN, US or GB)"
                ));
            };
            self.country = Some(code);
        }
        Ok(())
    }
}

/// Why the fleet flags cannot be honoured on `profile`, the one this install
/// resolves to. `None` when they can.
pub fn fleet_flags_conflict(args: &Args, profile: &str) -> Option<String> {
    if args.hotspot == Some(true) && profile != "ground_station" {
        return Some(format!(
            "--hotspot is for a ground station, and this install is a {profile}. \
             Add --profile ground_station, or drop the --hotspot flags."
        ));
    }
    if args.join_file.is_some() && profile != "drone" {
        return Some(format!(
            "--join-file is for a drone, and this install is a {profile}. \
             Add --profile drone, or drop --join-file."
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(argv: &[&str]) -> String {
        match Args::parse(argv.iter().copied()) {
            Err(ParseError::Conflict(why)) => why,
            other => panic!("{argv:?} must be refused, got {other:?}"),
        }
    }

    #[test]
    fn an_unattended_ground_station_install_parses() {
        let a = Args::parse([
            "--profile",
            "ground_station",
            "--hotspot",
            "--hotspot-ssid",
            "ADOS-GS-FIELD",
            "--hotspot-pass-file",
            "/root/hotspot.pass",
            "--country",
            "in",
            "--yes",
            "--non-interactive",
            "--json",
        ])
        .unwrap();
        assert_eq!(a.hotspot, Some(true));
        assert_eq!(a.hotspot_ssid.as_deref(), Some("ADOS-GS-FIELD"));
        assert_eq!(a.hotspot_pass_file.as_deref(), Some("/root/hotspot.pass"));
        assert_eq!(a.country.as_deref(), Some("IN"), "normalized");
        assert!(a.yes && a.non_interactive && a.json);
        assert_eq!(fleet_flags_conflict(&a, "ground_station"), None);
    }

    #[test]
    fn the_last_hotspot_flag_wins_and_absent_means_keep() {
        assert_eq!(Args::default().hotspot, None);
        let a = Args::parse(["--hotspot", "--no-hotspot"]).unwrap();
        assert_eq!(a.hotspot, Some(false));
    }

    #[test]
    fn the_hotspot_details_need_the_hotspot() {
        for argv in [
            ["--hotspot-ssid", "ADOS-GS-FIELD"].as_slice(),
            &["--hotspot-pass-file", "/root/p"],
            &["--no-hotspot", "--hotspot-ssid", "ADOS-GS-FIELD"],
        ] {
            assert!(refusal(argv).contains("requires --hotspot"));
        }
    }

    #[test]
    fn a_network_name_the_access_point_would_not_broadcast_is_refused() {
        let long = format!("ADOS-GS-{}", "x".repeat(25));
        for ssid in ["field-net", "ADOS-GS-", "ADOS-GS-a\nb", long.as_str()] {
            assert!(refusal(&["--hotspot", "--hotspot-ssid", ssid]).contains("ADOS-GS-"));
        }
    }

    #[test]
    fn only_an_assigned_country_code_is_accepted() {
        for bad in ["UK", "XX", "IND", "I", "00", "1N"] {
            assert!(refusal(&["--country", bad]).contains("two-letter"), "{bad}");
        }
        assert_eq!(COUNTRIES.split(' ').count(), 249);
    }

    #[test]
    fn each_flag_is_refused_on_the_wrong_profile() {
        let hotspot = Args::parse(["--hotspot"]).unwrap();
        for profile in ["drone", "workstation", "compute", "visor"] {
            let why = fleet_flags_conflict(&hotspot, profile).expect("refused");
            assert!(why.contains("--profile ground_station"), "{why}");
        }
        let join = Args::parse(["--join-file", "/media/usb/ados-join.json"]).unwrap();
        for profile in ["ground_station", "workstation", "compute", "visor"] {
            let why = fleet_flags_conflict(&join, profile).expect("refused");
            assert!(why.contains("--profile drone"), "{why}");
        }
        assert_eq!(fleet_flags_conflict(&join, "drone"), None);
        // Turning the hotspot off harms no profile.
        let off = Args::parse(["--no-hotspot"]).unwrap();
        assert_eq!(fleet_flags_conflict(&off, "drone"), None);
    }
}
