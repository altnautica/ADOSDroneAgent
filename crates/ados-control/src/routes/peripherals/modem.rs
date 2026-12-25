//! The first cellular modem ModemManager knows, read through `mmcli`.

use std::time::Duration;

use ados_control_core::probe::{capture, ProbeOutput};

const MMCLI_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Modem {
    pub name: String,
    pub operator: String,
    pub signal_strength: i64,
    pub connection_state: String,
    pub ip_address: String,
}

impl Modem {
    /// Whether it is on a network.
    pub fn online(&self) -> bool {
        matches!(
            self.connection_state.to_lowercase().as_str(),
            "connected" | "registered"
        )
    }
}

/// The value after the first `label :` in `text`, or empty.
fn field(text: &str, label: &str) -> String {
    text.match_indices(label)
        .find_map(|(at, _)| {
            let rest = text[at + label.len()..].trim_start().strip_prefix(':')?;
            let value = rest.trim_start().lines().next()?.trim();
            (!value.is_empty()).then(|| value.to_string())
        })
        .unwrap_or_default()
}

/// Parse `mmcli -m N`.
pub fn parse(output: &str) -> Modem {
    let first = |labels: &[&str], default: &str| {
        labels
            .iter()
            .map(|label| field(output, label))
            .find(|v| !v.is_empty())
            .unwrap_or_else(|| default.to_string())
    };
    let quality = field(output, "signal quality");
    let digits: String = quality
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    let address = field(output, "address");
    Modem {
        name: first(&["model", "manufacturer"], "Unknown Modem"),
        operator: first(&["operator name", "operator-name"], ""),
        signal_strength: digits.parse().unwrap_or(0),
        connection_state: first(&["state"], "unknown"),
        ip_address: if address == "--" {
            String::new()
        } else {
            address
        },
    }
}

/// The index of the first modem in `mmcli -L`.
fn first_index(listing: &str) -> Option<String> {
    let (_, rest) = listing.split_once("/Modem/")?;
    let index: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!index.is_empty()).then_some(index)
}

/// The first modem, or `None` when there is none or ModemManager is absent.
pub async fn detect() -> Option<Modem> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let listing = capture("mmcli", &["-L"], MMCLI_TIMEOUT).await;
    let index = first_index(listing.text())?;
    match capture("mmcli", &["-m", &index], MMCLI_TIMEOUT).await {
        ProbeOutput::Ok(text) => Some(parse(&text)),
        ProbeOutput::Unavailable => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAILS: &str = "  Hardware |    manufacturer: QUALCOMM INCORPORATED\n\
           |           model: SIM7600G\n  Status   |           state: connected\n\
           |  signal quality: 78% (recent)\n  3GPP     |   operator name: Example\n\
         Bearer   |         address: 10.0.0.7\n";

    #[test]
    fn a_full_readout_parses() {
        let m = parse(DETAILS);
        assert_eq!(m.name, "SIM7600G");
        assert_eq!(m.operator, "Example");
        assert_eq!(m.signal_strength, 78);
        assert_eq!(m.ip_address, "10.0.0.7");
        assert!(m.online());
    }

    #[test]
    fn an_empty_readout_is_an_unknown_modem() {
        let m = parse("");
        assert_eq!(m.name, "Unknown Modem");
        assert_eq!(m.connection_state, "unknown");
        assert_eq!(m.signal_strength, 0);
        assert!(!m.online());
    }

    #[test]
    fn the_listing_names_the_first_modem() {
        let line = "    /org/freedesktop/ModemManager1/Modem/2 [QUALCOMM] SIM7600G";
        assert_eq!(first_index(line).as_deref(), Some("2"));
        assert_eq!(first_index("No modems were found"), None);
    }
}
