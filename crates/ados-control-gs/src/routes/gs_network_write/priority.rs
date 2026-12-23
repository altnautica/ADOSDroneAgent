//! The uplink-priority write route.

use super::*;

/// The `PUT .../network/priority` request body: the ordered uplink list. There is no
/// schema pre-validation, so an empty (or non-string) list reaches the handler and is
/// rejected by the guard below with a 400. The valid path is a non-empty list of
/// strings.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UplinkPriorityUpdate {
    pub priority: Vec<Value>,
}

/// `PUT .../network/priority` → `{"priority": [...]}`.
///
/// Gates on the ground-station profile (404 on a drone), validates the requested
/// order (a non-empty list of distinct uplinks the router manages, else 400
/// `E_UPLINK_PRIORITY_INVALID`), atomically persists `{"priority": [...]}` to the
/// uplink file, and echoes the persisted list. The `ados-net` daemon reads the
/// same file, so the persist is the whole effect. A file-write failure degrades
/// to the 500 `E_UPLINK_PRIORITY_FAILED` rather than panicking.
pub async fn put_network_priority(
    State(_state): State<AppState>,
    Json(update): Json<UplinkPriorityUpdate>,
) -> crate::routes::wire::Reply<crate::routes::gs_network::UplinkPriority> {
    let strings = match validate_priority(&update.priority) {
        Ok(s) => s,
        Err(msg) => {
            return Err(ados_control_core::routes::error::coded(
                StatusCode::BAD_REQUEST,
                "E_UPLINK_PRIORITY_INVALID",
                &msg,
            ));
        }
    };

    if let Err(msg) = save_priority(&gs_uplink_json(), &strings) {
        return Err(ados_control_core::routes::error::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_UPLINK_PRIORITY_FAILED",
            &msg,
        ));
    }

    Ok(Json(crate::routes::gs_network::UplinkPriority {
        priority: strings,
    }))
}

/// Validate the requested priority list, returning the list of strings on
/// success. Each entry must be an uplink the router manages (its default chain
/// names every one) and may appear once.
pub(super) fn validate_priority(priority: &[Value]) -> Result<Vec<String>, String> {
    use ados_net::router::failover::DEFAULT_PRIORITY;
    if priority.is_empty() {
        return Err("priority must be a non-empty list of strings".to_string());
    }
    let mut out: Vec<String> = Vec::with_capacity(priority.len());
    for entry in priority {
        let Some(name) = entry.as_str() else {
            return Err("priority must be a non-empty list of strings".to_string());
        };
        if !DEFAULT_PRIORITY.contains(&name) {
            return Err(format!(
                "unknown uplink {name:?}; expected one of {}",
                DEFAULT_PRIORITY.join(", ")
            ));
        }
        if out.iter().any(|seen| seen == name) {
            return Err(format!("uplink {name:?} is listed twice"));
        }
        out.push(name.to_string());
    }
    Ok(out)
}

/// Atomically and durably persist the priority list to `path` as
/// `{"priority": [...]}`: write a tmp sibling unique to this write, fsync it,
/// then rename it over the target, so concurrent PUTs never share or rename
/// each other's half-written file.
pub(super) fn save_priority(path: &Path, priority: &[String]) -> Result<(), String> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        WRITE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(tmp_name);
    let body = json!({ "priority": priority }).to_string();
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(body.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}
