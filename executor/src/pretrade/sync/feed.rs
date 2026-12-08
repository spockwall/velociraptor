//! The user-event feed: a ZMQ subscriber that turns order events from the
//! user channel into updates of the local state.

use super::{apply_order_event, AccountSync, Effect, OrderEvent};
use crate::control::ShutdownState;
use ::pretrade::state::unix_day;
use protocol::ExchangeName;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

impl AccountSync {
    /// Apply one order event. Only exchanges that are reconciled take
    /// events: an event may release a reservation, and without a reconcile
    /// round behind it a wrong or missed event would never be corrected.
    pub fn on_order_event(&self, ex: ExchangeName, ev: &OrderEvent) -> Effect {
        let cfg = self.ledger.config();
        if !cfg.enabled || !self.covers(&cfg, ex) {
            return Effect::Ignored;
        }
        let mut local = self.ledger.local();
        let effect = apply_order_event(&mut local, ex, ev, Instant::now(), unix_day());
        self.ledger.publish(&local, ex);
        drop(local);
        self.metrics
            .pretrade_user_events_total
            .with_label_values(&[ex.to_str(), effect.as_str()])
            .inc();
        effect
    }

    /// Subscribe to user-channel events on `endpoint` (ZMQ PUB, topics
    /// `user.{exchange}.order_update`, msgpack `UserEvent`) and apply the
    /// order events. Runs on its own thread: the socket is blocking.
    pub fn spawn_user_events(self: &Arc<Self>, endpoint: String, shutdown: Arc<ShutdownState>) {
        let this = self.clone();
        std::thread::spawn(move || {
            let ctx = zmq::Context::new();
            let sock = match ctx.socket(zmq::SUB) {
                Ok(s) => s,
                Err(e) => return warn!("pretrade: user events: socket: {e}"),
            };
            if let Err(e) = sock
                .connect(&endpoint)
                .and_then(|_| sock.set_subscribe(b"user."))
                .and_then(|_| sock.set_rcvtimeo(500))
            {
                return warn!("pretrade: user events: connect {endpoint}: {e}");
            }
            info!("pretrade: user events: subscribed on {endpoint}");
            while !shutdown.is_draining() {
                let parts = match sock.recv_multipart(0) {
                    Ok(p) => p,
                    Err(zmq::Error::EAGAIN) => continue,
                    Err(e) => {
                        warn!("pretrade: user events: recv: {e}");
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                };
                let Some(payload) = parts.last() else {
                    continue;
                };
                let Ok(protocol::UserEvent::OrderUpdate {
                    exchange,
                    exchange_oid,
                    symbol,
                    side,
                    px,
                    qty,
                    filled,
                    status,
                    ..
                }) = rmp_serde::from_slice::<protocol::UserEvent>(payload)
                else {
                    continue;
                };
                let Some(ex) = this
                    .sources
                    .keys()
                    .copied()
                    .find(|e| e.to_str() == exchange)
                else {
                    continue;
                };
                let ev = OrderEvent {
                    exchange_oid,
                    symbol,
                    side,
                    px,
                    qty,
                    filled,
                    status,
                };
                let effect = this.on_order_event(ex, &ev);
                debug!(
                    "pretrade: user event {} {:?} filled {} -> {}",
                    ev.exchange_oid,
                    ev.status,
                    ev.filled,
                    effect.as_str()
                );
            }
        });
    }
}
