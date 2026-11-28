//! Grant re-checks: what a revoke tears down, and the per-push capability
//! check that keeps a queued frame from outliving its grant.

use super::*;

impl<H: HostServices> Connection<H> {
    /// Drop every subscription the adopted `token` no longer covers.
    ///
    /// A revoke re-mints the token, but a stream armed under the old grant
    /// would keep running: its forwarder pulls frames whatever the token now
    /// says. So each forwarder whose subscribe method needs a capability the
    /// token lacks is aborted, and its subscription state is cleared so a
    /// later re-grant can subscribe again. Event subscriptions are re-checked
    /// pattern by pattern, since a topic can need its own capability.
    pub(super) fn prune_revoked(&self, token: &CapabilityToken, state: &mut ConnState) {
        let holds = |m: Method| Self::holds(token, m);
        state.forwarders.abort_where(|m| !holds(m));
        state.subs.retain(|sub| match sub {
            Subscription::Event(pattern) => {
                holds(Method::EventSubscribe)
                    && handlers::is_subscribe_allowed(
                        &self.plugin_id,
                        pattern,
                        &token.granted_caps,
                        &self.shared_topics,
                    )
            }
            other => holds(other.method()),
        });
    }

    /// Whether `token` still carries the capability `method` needs. Every
    /// push re-checks it, so nothing already queued for a stream leaks out
    /// after a revoke.
    pub(super) fn holds(token: &CapabilityToken, method: Method) -> bool {
        method
            .required_cap()
            .is_none_or(|c| token.granted_caps.contains(c))
    }
}
