//! `video.wfb.backend` to a backend.
//!
//! - `kernel` runs the kernel monitor backend.
//! - `auto` runs the userspace USB backend when the radio driver daemon
//!   offers a free adapter, else the kernel backend; off Linux, where the
//!   kernel backend cannot run, it stays on the userspace backend and waits
//!   for an adapter.
//! - `userspace` runs the userspace backend; when it is not ready the reason
//!   is logged and the bring-up retries until the daemon offers an adapter.
//!
//! Where a role has no userspace backend yet (the ground receive plane), any
//! choice runs the kernel backend and a `userspace` request is logged as
//! unavailable.

use std::sync::Arc;

use ados_config::radio_backend::BackendChoice;
use ados_link_model::config::WfbConfig;

use super::{BackendAvailability, BackendKind, DynBackend, KernelMonitorBackend, RadioBackend};

/// Why a `userspace` choice falls back where no userspace backend is built.
const USERSPACE_NOT_BUILT: &str = "userspace USB backend is not available for this role";

/// The backend a choice resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub kind: BackendKind,
    /// Set when the requested backend is not ready or not built: the reason.
    pub unavailable: Option<&'static str>,
}

/// Whether this host can run the kernel monitor backend.
pub const KERNEL_HOST: bool = cfg!(target_os = "linux");

/// Resolve the configured choice. `userspace` is the userspace backend's
/// probe verdict, `None` where the role has no userspace backend;
/// `kernel_host` is whether the kernel backend can run here. Pure.
pub fn resolve(
    choice: BackendChoice,
    userspace: Option<BackendAvailability>,
    kernel_host: bool,
) -> Selection {
    let kernel = Selection {
        kind: BackendKind::KernelMonitor,
        unavailable: None,
    };
    let reason = |a: BackendAvailability| match a {
        BackendAvailability::Ready => None,
        BackendAvailability::Unavailable(r) | BackendAvailability::Impossible(r) => Some(r),
    };
    match (choice, userspace) {
        (BackendChoice::Kernel, _) => kernel,
        (BackendChoice::Auto, Some(BackendAvailability::Ready)) => Selection {
            kind: BackendKind::UserspaceUsb,
            unavailable: None,
        },
        (BackendChoice::Auto, Some(a)) if !kernel_host => Selection {
            kind: BackendKind::UserspaceUsb,
            unavailable: reason(a),
        },
        (BackendChoice::Auto, _) => kernel,
        (BackendChoice::Userspace, Some(a)) => Selection {
            kind: BackendKind::UserspaceUsb,
            unavailable: reason(a),
        },
        (BackendChoice::Userspace, None) => Selection {
            kind: BackendKind::KernelMonitor,
            unavailable: Some(USERSPACE_NOT_BUILT),
        },
    }
}

/// Log a selection with the chosen backend's probe verdict.
pub fn log_resolved(choice: BackendChoice, sel: Selection, chosen: BackendAvailability) {
    let requested = choice.as_wire();
    let backend = sel.kind.as_wire();
    if let Some(reason) = sel.unavailable {
        tracing::warn!(requested, reason, backend, "radio.backend.unavailable");
    }
    match chosen {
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

/// Selection logging for a role without a userspace backend (the ground
/// receive plane), with the kernel backend's probe verdict.
pub fn log_selection(choice: BackendChoice, kernel: BackendAvailability) {
    log_resolved(choice, resolve(choice, None, KERNEL_HOST), kernel);
}

/// The drone radio service's backend for `cfg`.
pub fn select_backend(cfg: &WfbConfig) -> DynBackend {
    #[cfg(feature = "userspace-usb")]
    {
        use super::userspace::backend::UserspaceUsbBackend;
        // `kernel` never asks the daemon.
        let userspace =
            (cfg.backend != BackendChoice::Kernel).then(|| UserspaceUsbBackend::probe(cfg));
        let sel = resolve(cfg.backend, userspace, KERNEL_HOST);
        if sel.kind == BackendKind::UserspaceUsb {
            let verdict = userspace.unwrap_or(BackendAvailability::Ready);
            log_resolved(cfg.backend, sel, verdict);
            return Arc::new(UserspaceUsbBackend::new(cfg.clone()));
        }
        log_resolved(cfg.backend, sel, KernelMonitorBackend::probe(cfg));
        Arc::new(KernelMonitorBackend::new(cfg.clone()))
    }
    #[cfg(not(feature = "userspace-usb"))]
    {
        log_selection(cfg.backend, KernelMonitorBackend::probe(cfg));
        Arc::new(KernelMonitorBackend::new(cfg.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use BackendAvailability::{Ready, Unavailable};

    const DOWN: BackendAvailability = Unavailable("radio driver daemon not reachable");

    #[test]
    fn auto_takes_userspace_only_when_ready() {
        assert_eq!(
            resolve(BackendChoice::Auto, Some(Ready), true).kind,
            BackendKind::UserspaceUsb
        );
        assert_eq!(
            resolve(BackendChoice::Auto, Some(DOWN), true),
            Selection {
                kind: BackendKind::KernelMonitor,
                unavailable: None
            }
        );
        assert_eq!(
            resolve(BackendChoice::Auto, None, true).kind,
            BackendKind::KernelMonitor
        );
    }

    #[test]
    fn auto_off_linux_waits_on_the_userspace_backend() {
        assert_eq!(
            resolve(BackendChoice::Auto, Some(DOWN), false),
            Selection {
                kind: BackendKind::UserspaceUsb,
                unavailable: Some("radio driver daemon not reachable")
            }
        );
        assert_eq!(
            resolve(BackendChoice::Auto, None, false).kind,
            BackendKind::KernelMonitor,
            "a role with no userspace backend has only the kernel one"
        );
    }

    #[test]
    fn kernel_choice_is_always_kernel() {
        for u in [Some(Ready), Some(DOWN), None] {
            assert_eq!(
                resolve(BackendChoice::Kernel, u, true).kind,
                BackendKind::KernelMonitor
            );
        }
    }

    #[test]
    fn userspace_choice_stays_userspace_with_the_reason_or_falls_back_where_not_built() {
        let s = resolve(BackendChoice::Userspace, Some(DOWN), true);
        assert_eq!(s.kind, BackendKind::UserspaceUsb);
        assert_eq!(s.unavailable, Some("radio driver daemon not reachable"));
        assert_eq!(
            resolve(BackendChoice::Userspace, Some(Ready), true).unavailable,
            None
        );
        let g = resolve(BackendChoice::Userspace, None, true);
        assert_eq!(g.kind, BackendKind::KernelMonitor);
        assert!(g.unavailable.is_some());
    }
}
