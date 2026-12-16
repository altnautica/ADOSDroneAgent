//! The durable log store: the query proxy, recent entries and the live tail.

use crate::front::FrontState;
use crate::routes::{logs, observability};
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
}
