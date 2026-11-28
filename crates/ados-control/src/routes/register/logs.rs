//! The durable log store: the query proxy, recent entries, the live tail and
//! the operator cloud-export trigger.

use crate::front::FrontState;
use crate::routes::{logs, logs_write, observability};
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // The logging store's query API, forwarded over its local socket.
    r.get_typed(
        "/api/v2/observability/{*upstream_path}",
        observability::observability_proxy,
    )
    // Recent log entries and their live SSE tail.
    .get_typed("/api/logs", logs::get_logs)
    .get_typed("/api/logs/stream", logs::get_logs_stream)
    // Writes a push-request file the cloud service consumes and reports the
    // outcome.
    .post_typed("/api/logs/push", logs_write::push_logs)
}
