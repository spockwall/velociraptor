//! Applying user-channel order events to the local state.
//!
//! Events are an accelerator, not a source of truth. They arrive a few
//! hundred milliseconds after the change, they can be lost while the feed is
//! down, and an order the exchange refused never produces one. So an event
//! may only *add* knowledge about an order the local state already tracks:
//!
//! - more of it filled → record the fill;
//! - it is over (cancelled, filled) → release it now instead of at the next
//!   reconcile round;
//! - an order with an unknown outcome shows up → it is on the book.
//!
//! An event never creates an order. One the executor did not send is picked
//! up by the reconcile round, which sees the whole book at once; adopting it
//! here could duplicate an order of ours whose ack is still in flight.

use ::pretrade::state::{LocalState, OrderState};
use protocol::orders::{OrderStatus, Side};
use protocol::ExchangeName;
use std::time::Instant;

const EPS: f64 = 1e-6;

/// One `order` event from an exchange's user channel.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderEvent {
    pub exchange_oid: String,
    pub symbol: String,
    pub side: Side,
    pub px: f64,
    /// Original size in shares.
    pub qty: f64,
    /// Shares matched so far (cumulative).
    pub filled: f64,
    pub status: OrderStatus,
}

/// What an event did to the local state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// The order is over and its reservation was released.
    Finished,
    /// More of a resting order filled.
    Filled,
    /// An order with an unknown outcome was found on the book.
    Located,
    /// Nothing new about a tracked order.
    Confirmed,
    /// The order is not tracked; left to the reconcile round.
    Ignored,
}

impl Effect {
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Finished => "finished",
            Effect::Filled => "filled",
            Effect::Located => "located",
            Effect::Confirmed => "confirmed",
            Effect::Ignored => "ignored",
        }
    }
}

/// Apply one event to `local`. Returns what it did.
pub fn apply_order_event(
    local: &mut LocalState,
    ex: ExchangeName,
    ev: &OrderEvent,
    now: Instant,
    day: i64,
) -> Effect {
    let over = matches!(
        ev.status,
        OrderStatus::Canceled | OrderStatus::Filled | OrderStatus::Rejected | OrderStatus::Expired
    ) || (ev.qty > 0.0 && ev.filled >= ev.qty - EPS);

    let (key, located) = match local.key_for_oid(ex, &ev.exchange_oid) {
        Some(k) => (k, false),
        None => {
            // Finished already, or never ours. Remember a terminal id so
            // an older snapshot cannot adopt the order.
            if local.buried_at(ex, &ev.exchange_oid).is_some() {
                return Effect::Ignored;
            }
            let twin = local
                .orders()
                .find(|(_, o)| {
                    o.exchange == ex
                        && o.state == OrderState::Unknown
                        && o.exchange_oid.is_none()
                        && o.symbol == ev.symbol
                        && o.side == ev.side
                        && (o.shares - ev.qty).abs() < EPS
                        && (o.px() - ev.px).abs() < EPS
                })
                .map(|(k, _)| k);
            match twin {
                Some(k) => {
                    local.mark_live(k, &ev.exchange_oid, now);
                    (k, true)
                }
                None => {
                    if over {
                        local.bury(ex, &ev.exchange_oid, now);
                    }
                    return Effect::Ignored;
                }
            }
        }
    };

    let Some(o) = local.get(key) else {
        return Effect::Ignored;
    };
    // `filled` is cumulative, so a repeated or late event adds nothing.
    let more = ev.filled - o.filled;
    let px = o.px();
    let grew = more > EPS;
    if grew {
        local.record_fill(key, more, more * px, now, day);
    }
    if over {
        local.finish(key, now);
        return Effect::Finished;
    }
    local.touch(key, now);
    match (located, grew) {
        (true, _) => Effect::Located,
        (false, true) => Effect::Filled,
        (false, false) => Effect::Confirmed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pretrade::sync::snapshot::{apply_snapshot, Snapshot, Timing};
    use crate::pretrade::sync::source::RemoteOrder;
    use std::time::Duration;

    const EX: ExchangeName = ExchangeName::Polymarket;

    fn ev(oid: &str, filled: f64, status: OrderStatus) -> OrderEvent {
        OrderEvent {
            exchange_oid: oid.into(),
            symbol: "T".into(),
            side: Side::Buy,
            px: 0.5,
            qty: 10.0,
            filled,
            status,
        }
    }
    fn live(b: &mut LocalState, oid: &str, at: Instant) -> ::pretrade::OrderKey {
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, at);
        b.mark_live(k, oid, at);
        k
    }

    #[test]
    fn a_cancellation_releases_the_order_at_once() {
        let now = Instant::now();
        let mut b = LocalState::default();
        live(&mut b, "a", now);
        assert_eq!(
            apply_order_event(&mut b, EX, &ev("a", 0.0, OrderStatus::Canceled), now, 1),
            Effect::Finished
        );
        assert_eq!(b.open_count(EX, None), 0);
        // The same event again changes nothing.
        assert_eq!(
            apply_order_event(&mut b, EX, &ev("a", 0.0, OrderStatus::Canceled), now, 1),
            Effect::Ignored
        );
    }

    #[test]
    fn a_partial_fill_is_recorded_once_however_often_it_is_reported() {
        let now = Instant::now();
        let mut b = LocalState::default();
        let k = live(&mut b, "a", now);
        let e = ev("a", 4.0, OrderStatus::PartiallyFilled);
        assert_eq!(apply_order_event(&mut b, EX, &e, now, 1), Effect::Filled);
        assert_eq!(apply_order_event(&mut b, EX, &e, now, 1), Effect::Confirmed);
        // An older event (less filled) arriving late does not undo it.
        assert_eq!(
            apply_order_event(
                &mut b,
                EX,
                &ev("a", 1.0, OrderStatus::PartiallyFilled),
                now,
                1
            ),
            Effect::Confirmed
        );
        assert_eq!(b.get(k).unwrap().filled, 4.0);
        assert!((b.spent(EX, 1) - 2.0).abs() < 1e-9);
        assert!((b.open_notional(EX, None) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn a_full_fill_releases_the_order_whatever_the_status_says() {
        let now = Instant::now();
        let mut b = LocalState::default();
        live(&mut b, "a", now);
        // Reported as a mere update, but nothing is left to fill.
        assert_eq!(
            apply_order_event(
                &mut b,
                EX,
                &ev("a", 10.0, OrderStatus::PartiallyFilled),
                now,
                1
            ),
            Effect::Finished
        );
        assert_eq!(b.open_count(EX, None), 0);
        assert!((b.spent(EX, 1) - 5.0).abs() < 1e-9);
        assert!((b.held(EX, "T") - 10.0).abs() < 1e-9);
    }

    #[test]
    fn an_event_never_creates_an_order() {
        let now = Instant::now();
        let mut b = LocalState::default();
        // Our own order, sent but not yet acknowledged.
        b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, now);
        assert_eq!(
            apply_order_event(&mut b, EX, &ev("x", 0.0, OrderStatus::New), now, 1),
            Effect::Ignored
        );
        assert_eq!(b.open_count(EX, None), 1);
    }

    #[test]
    fn an_order_with_an_unknown_outcome_is_located_by_its_placement_event() {
        let now = Instant::now();
        let mut b = LocalState::default();
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, now);
        b.mark_unknown(k, now);
        assert_eq!(
            apply_order_event(&mut b, EX, &ev("x", 0.0, OrderStatus::New), now, 1),
            Effect::Located
        );
        let o = b.get(k).unwrap();
        assert_eq!(o.state, OrderState::Live);
        assert_eq!(o.exchange_oid.as_deref(), Some("x"));
        // A different shape is not ours.
        let k2 = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, now);
        b.mark_unknown(k2, now);
        let mut other = ev("y", 0.0, OrderStatus::New);
        other.qty = 7.0;
        assert_eq!(
            apply_order_event(&mut b, EX, &other, now, 1),
            Effect::Ignored
        );
        assert_eq!(b.get(k2).unwrap().state, OrderState::Unknown);
    }

    #[test]
    fn a_terminal_event_stops_an_older_snapshot_adopting_the_order() {
        let base = Instant::now() - Duration::from_secs(100);
        let at = |s: u64| base + Duration::from_secs(s);
        let mut b = LocalState::default();
        // Someone else's order: cancelled at 21, after a snapshot query sent at 20.
        assert_eq!(
            apply_order_event(&mut b, EX, &ev("f", 0.0, OrderStatus::Canceled), at(21), 1),
            Effect::Ignored
        );
        let snap = Snapshot {
            orders: vec![RemoteOrder {
                id: "f".into(),
                symbol: "T".into(),
                side: Side::Buy,
                px: 0.5,
                qty: 10.0,
                filled: 0.0,
                open: true,
            }],
            ..Default::default()
        };
        let timing = Timing {
            t0: at(20),
            now: at(22),
            unknown_grace: Duration::from_secs(10),
            fill_settle: Duration::from_secs(3),
            day: 1,
        };
        assert!(apply_snapshot(&mut b, EX, &snap, timing).adopted.is_empty());
        assert_eq!(b.open_count(EX, None), 0);
    }

    #[test]
    fn an_event_makes_the_order_newer_than_an_in_flight_snapshot() {
        let base = Instant::now() - Duration::from_secs(100);
        let at = |s: u64| base + Duration::from_secs(s);
        let mut b = LocalState::default();
        let k = live(&mut b, "a", at(10));
        // Snapshot query sent at 20 misses the order (say, a lagging read);
        // an event at 21 says it is alive.
        assert_eq!(
            apply_order_event(&mut b, EX, &ev("a", 0.0, OrderStatus::New), at(21), 1),
            Effect::Confirmed
        );
        let timing = Timing {
            t0: at(20),
            now: at(22),
            unknown_grace: Duration::from_secs(10),
            fill_settle: Duration::from_secs(3),
            day: 1,
        };
        assert!(apply_snapshot(&mut b, EX, &Snapshot::default(), timing)
            .gone
            .is_empty());
        assert!(b.get(k).is_some());
    }
}
