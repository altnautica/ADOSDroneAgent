//! `video.wfb.backend` to a backend. The kernel backend is the only one built:
//! `kernel` and `auto` select it, and `userspace` is logged as unavailable and
//! runs on the kernel backend, the same radio a `userspace` value has always
//! brought up.

use crate::config::{BackendChoice, WfbConfig};

use super::{BackendAvailability, BackendKind, KernelMonitorBackend, RadioBackend};

/// Why a `userspace` choice falls back.
const USERSPACE_UNAVAILABLE: &str = "userspace USB backend is not available in this build";

/// The backend a choice resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub kind: BackendKind,
    /// Set when the requested backend could not be honoured: the reason.
    pub unavailable: Option<&'static str>,
}

/// Resolve the configured choice. Pure.
pub fn resolve(choice: BackendChoice) -> Selection {
    match choice {
        BackendChoice::Kernel | BackendChoice::Auto => Selection {
            kind: BackendKind::KernelMonitor,
            unavailable: None,
        },
        BackendChoice::Userspace => Selection {
            kind: BackendKind::KernelMonitor,
            unavailable: Some(USERSPACE_UNAVAILABLE),
        },
    }
}

/// Log the selection for `choice`, with the kernel backend's probe verdict.
/// Shared by the drone radio service and the ground receive plane.
pub fn log_selection(choice: BackendChoice, kernel: BackendAvailability) {
    let sel = resolve(choice);
    let requested = choice.as_wire();
    let backend = sel.kind.as_wire();
    if let Some(reason) = sel.unavailable {
        tracing::warn!(
            requested,
            reason,
            fallback = backend,
            "radio.backend.unavailable"
        );
    }
    match kernel {
        BackendAvailability::Ready => {
            tracing::info!(requested, backend, "radio.backend.selected");
        }
        BackendAvailability::Unavailable(reason) | BackendAvailability::Impossible(reason) => {
            tracing::warn!(
                requested,
                backend,
                reason,
                "radio.backend.selected_not_ready"
            );
        }
    }
}

/// The drone radio service's backend for `cfg`.
pub fn select_backend(cfg: &WfbConfig) -> KernelMonitorBackend {
    log_selection(cfg.backend, KernelMonitorBackend::probe(cfg));
    KernelMonitorBackend::new(cfg.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn userspace_choice_runs_on_the_kernel_backend_with_a_reason() {
        for choice in [BackendChoice::Kernel, BackendChoice::Auto] {
            assert_eq!(
                resolve(choice),
                Selection {
                    kind: BackendKind::KernelMonitor,
                    unavailable: None
                }
            );
        }
        let sel = resolve(BackendChoice::Userspace);
        assert_eq!(sel.kind, BackendKind::KernelMonitor);
        assert!(sel.unavailable.is_some());
    }
}
