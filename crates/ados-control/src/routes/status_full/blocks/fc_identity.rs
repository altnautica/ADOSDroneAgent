//! FC identity: the reconciler's last verdict, verbatim from its sidecar.

use serde_json::Value;
use std::path::Path;

/// The FC identity reconciler's last verdict, verbatim from its sidecar
/// (`{version, enabled, outcome, wanted_system_id, current_system_id, at_ms}`),
/// or null when the file is absent or not a JSON object.
pub(crate) fn read_fc_identity(run_dir: &Path) -> Value {
    ados_control_core::sidecar::read_object(
        &run_dir.join(ados_protocol::paths::FC_IDENTITY_JSON),
        "fc-identity",
        std::time::SystemTime::now(),
    )
    .map_or(Value::Null, Value::Object)
}
