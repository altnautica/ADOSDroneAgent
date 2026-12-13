//! Which radio backend drives the link (`video.wfb.backend`), and whether the
//! userspace radio driver's unit runs.
//!
//! The choice is read by the link services, the supervisor (which starts the
//! driver's unit only when it is wanted) and the installer (which masks the
//! unit otherwise). It lives in the shared config crate so the three agree by
//! construction rather than through three parsers.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Which radio backend drives the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendChoice {
    /// The kernel monitor-mode driver with the wfb-ng binaries (Linux only).
    Kernel,
    /// The userspace USB radio driver (`ados-radiod`) with the built-in link
    /// engine, on every host.
    Userspace,
    /// The userspace driver when it offers a free adapter; otherwise the
    /// kernel driver on Linux and the userspace driver (waiting for one)
    /// elsewhere. The default.
    #[default]
    Auto,
}

impl BackendChoice {
    /// Parse the wire string. Anything other than `kernel` / `userspace`
    /// (case-insensitive) reads as `auto`, so a fresh or malformed value is
    /// permissive rather than fail-closed.
    pub fn from_wire(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "kernel" => BackendChoice::Kernel,
            "userspace" => BackendChoice::Userspace,
            _ => BackendChoice::Auto,
        }
    }

    /// The wire string persisted in config and surfaced on the sidecar.
    pub fn as_wire(self) -> &'static str {
        match self {
            BackendChoice::Kernel => "kernel",
            BackendChoice::Userspace => "userspace",
            BackendChoice::Auto => "auto",
        }
    }

    /// Whether the userspace driver's unit runs on a Linux node. Only an
    /// explicit `userspace` runs it: under `auto` a running driver with a free
    /// adapter takes the link from the kernel driver, so the unit starting by
    /// default would switch every node over before the userspace path has
    /// passed its rig gates.
    pub fn runs_radio_driver(self) -> bool {
        self == BackendChoice::Userspace
    }
}

impl<'de> Deserialize<'de> for BackendChoice {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Ok(BackendChoice::from_wire(&s))
    }
}

impl Serialize for BackendChoice {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_wire())
    }
}

/// `video.wfb.backend` from a config body; absent or malformed is `auto`.
pub fn choice_from(text: &str) -> BackendChoice {
    #[derive(Deserialize, Default)]
    struct Raw {
        #[serde(default)]
        video: Video,
    }
    #[derive(Deserialize, Default)]
    struct Video {
        #[serde(default)]
        wfb: Wfb,
    }
    #[derive(Deserialize, Default)]
    struct Wfb {
        #[serde(default)]
        backend: BackendChoice,
    }
    crate::yaml_or_default::<Raw>(text, "video.wfb.backend")
        .video
        .wfb
        .backend
}

/// `video.wfb.backend` from a config file; a missing file is a fresh node
/// (`auto`).
pub fn choice(path: &Path) -> BackendChoice {
    std::fs::read_to_string(path)
        .map(|t| choice_from(&t))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_string_round_trips_and_unknown_values_are_auto() {
        for c in [
            BackendChoice::Kernel,
            BackendChoice::Userspace,
            BackendChoice::Auto,
        ] {
            assert_eq!(BackendChoice::from_wire(c.as_wire()), c);
        }
        assert_eq!(
            BackendChoice::from_wire(" USERSPACE "),
            BackendChoice::Userspace
        );
        assert_eq!(BackendChoice::from_wire("devourer"), BackendChoice::Auto);
    }

    #[test]
    fn only_an_explicit_userspace_runs_the_driver() {
        let runs = |body: &str| choice_from(body).runs_radio_driver();
        assert!(runs("video:\n  wfb:\n    backend: userspace\n"));
        assert!(!runs("video:\n  wfb:\n    backend: auto\n"));
        assert!(!runs("video:\n  wfb:\n    backend: kernel\n"));
        assert!(
            !runs("agent:\n  name: x\n"),
            "a fresh node keeps the kernel path"
        );
        assert!(!runs(": : not yaml"));
    }
}
