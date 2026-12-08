//! Applying an exchange snapshot to the local state.
//!
//! A snapshot is the exchange's state at about the time the query was sent
//! (`t0`). Orders keep moving while it is in flight, so it may only overrule
//! what the executor learned *before* `t0`:
//!
//! | local order                         | in snapshot      | not in snapshot          |
//! |-------------------------------------|------------------|--------------------------|
//! | `Live`, last evidence before `t0`   | confirm          | finished: release        |
//! | `Live`, last evidence after `t0`    | confirm          | keep (snapshot is older) |
//! | `Pending`                           | —                | keep (awaiting the ack)  |
//! | `Unknown`, sent before `t0 - grace` | becomes `Live`   | never arrived: release   |
//! | `Unknown`, newer                    | becomes `Live`   | keep until next round    |
//! | not tracked                         | adopt as `Live`  | —                        |
//!
//! An order the executor finished after `t0` can still be in the snapshot;
//! its tombstone stops it being adopted back.

use super::source::RemoteOrder;
use ::pretrade::state::{LocalState, OrderKey, OrderState};
use protocol::ExchangeName;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// A `Pending` order with no answer after this long is treated as `Unknown`:
/// the request path lost track of it.
const PENDING_LOST: Duration = Duration::from_secs(60);
/// Two sizes or prices closer than this are the same order.
const EPS: f64 = 1e-6;

/// One round's view of the exchange.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    pub orders: Vec<RemoteOrder>,
    /// `None` when the round did not read the balance.
    pub balance: Option<f64>,
    /// Shares per symbol for the symbols this round read.
    pub positions: HashMap<String, f64>,
    pub marks: HashMap<String, f64>,
}

/// What applying a snapshot changed, for logging and follow-up queries.
#[derive(Debug, Default, PartialEq)]
pub struct Applied {
    /// Exchange ids found on the book that the executor was not tracking.
    pub adopted: Vec<String>,
    /// Tracked orders that left the book: (exchange id, shares the executor
    /// had seen filled). Why they left is not known from the snapshot.
    pub gone: Vec<Gone>,
    /// `Unknown` orders the snapshot located on the book.
    pub located: Vec<String>,
    /// `Unknown` orders released because the exchange never showed them.
    pub released: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gone {
    pub oid: String,
    pub symbol: String,
    pub side: protocol::orders::Side,
    pub px: f64,
    pub seen_filled: f64,
}

/// Tunables for one application of a snapshot.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// When the snapshot's queries were sent.
    pub t0: Instant,
    pub now: Instant,
    pub unknown_grace: Duration,
    pub fill_settle: Duration,
    /// Unix day, for the spend counter.
    pub day: i64,
}

/// Merge `snap` into `local` for exchange `ex`, by the table in the module
/// docs. Returns what changed.
pub fn apply_snapshot(
    local: &mut LocalState,
    ex: ExchangeName,
    snap: &Snapshot,
    t: Timing,
) -> Applied {
    let mut out = Applied::default();
    let remote: HashMap<&str, &RemoteOrder> =
        snap.orders.iter().map(|o| (o.id.as_str(), o)).collect();
    let mut claimed: HashSet<String> = HashSet::new();

    let keys: Vec<OrderKey> = local
        .orders()
        .filter(|(_, o)| o.exchange == ex)
        .map(|(k, _)| k)
        .collect();

    // Pass 1: orders with a known exchange id.
    for &key in &keys {
        let o = local.get(key).expect("key just listed");
        if o.state != OrderState::Live {
            continue;
        }
        let Some(oid) = o.exchange_oid.clone() else {
            continue;
        };
        match remote.get(oid.as_str()) {
            Some(r) => {
                claimed.insert(oid);
                let more = r.filled - o.filled;
                if more > EPS {
                    let px = o.px();
                    local.record_fill(key, more, more * px, t.now, t.day);
                }
            }
            None if o.last_evidence_at < t.t0 => {
                let o = local.finish(key, t.now).expect("key just read");
                out.gone.push(Gone {
                    oid,
                    symbol: o.symbol.clone(),
                    side: o.side,
                    px: o.px(),
                    seen_filled: o.filled,
                });
            }
            None => {}
        }
    }

    // Pass 2: orders with no id. A lost `Pending` becomes `Unknown`; an
    // `Unknown` is matched to an unclaimed remote order of the same
    // shape, or released once it is old enough.
    for &key in &keys {
        let Some(o) = local.get(key) else {
            continue;
        };
        if o.state == OrderState::Pending
            && t.now.saturating_duration_since(o.sent_at) > PENDING_LOST
        {
            local.mark_unknown(key, o.sent_at);
        }
        let Some(o) = local.get(key) else {
            continue;
        };
        if o.state != OrderState::Unknown {
            continue;
        }
        let twin = snap.orders.iter().find(|r| {
            !claimed.contains(&r.id)
                && local.key_for_oid(ex, &r.id).is_none()
                && local.buried_at(ex, &r.id).is_none()
                && r.symbol == o.symbol
                && r.side == o.side
                && (r.qty - o.shares).abs() < EPS
                && (r.px - o.px()).abs() < EPS
        });
        match twin {
            Some(r) => {
                claimed.insert(r.id.clone());
                out.located.push(r.id.clone());
                let filled = r.filled;
                let px = o.px();
                local.mark_live(key, &r.id, t.now);
                if filled > EPS {
                    local.record_fill(key, filled, filled * px, t.now, t.day);
                }
            }
            None if o.sent_at + t.unknown_grace < t.t0 => {
                local.finish(key, t.now);
                out.released += 1;
            }
            None => {}
        }
    }

    // Pass 3: remote orders nobody claimed. Skip one the executor
    // finished after the snapshot was taken.
    for r in &snap.orders {
        if claimed.contains(&r.id) || local.key_for_oid(ex, &r.id).is_some() {
            continue;
        }
        if local.buried_at(ex, &r.id).is_some_and(|at| at >= t.t0) {
            continue;
        }
        local.adopt(ex, &r.id, &r.symbol, r.side, r.px, r.qty, r.filled, t.t0);
        out.adopted.push(r.id.clone());
    }

    // Account figures. Fills old enough to be in them stop being
    // counted separately.
    let acct = local.account_mut(ex);
    acct.synced_at = Some(t.t0);
    acct.rounds += 1;
    if let Some(b) = snap.balance {
        acct.balance = Some(b);
    }
    for (sym, shares) in &snap.positions {
        acct.positions.insert(sym.clone(), *shares);
    }
    for (sym, mark) in &snap.marks {
        acct.marks.insert(sym.clone(), *mark);
    }
    acct.positions.retain(|_, s| *s > EPS);
    let settled_before = t.t0.checked_sub(t.fill_settle);
    acct.fills
        .retain(|f| settled_before.is_none_or(|cut| f.at >= cut));
    local.prune(t.now);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::orders::Side;

    const EX: ExchangeName = ExchangeName::Polymarket;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// A timeline: `base` is far enough in the past that offsets up to an
    /// hour are valid `Instant`s.
    struct T {
        base: Instant,
    }
    impl T {
        fn new() -> Self {
            Self {
                base: Instant::now() - secs(3600),
            }
        }
        fn at(&self, s: u64) -> Instant {
            self.base + secs(s)
        }
        fn timing(&self, t0: u64, now: u64) -> Timing {
            Timing {
                t0: self.at(t0),
                now: self.at(now),
                unknown_grace: secs(10),
                fill_settle: secs(3),
                day: 1,
            }
        }
    }

    fn remote(id: &str, filled: f64) -> RemoteOrder {
        RemoteOrder {
            id: id.into(),
            symbol: "T".into(),
            side: Side::Buy,
            px: 0.5,
            qty: 10.0,
            filled,
            open: true,
        }
    }
    fn snap(orders: Vec<RemoteOrder>) -> Snapshot {
        Snapshot {
            orders,
            ..Default::default()
        }
    }
    fn live(b: &mut LocalState, t: &T, sent: u64, oid: &str) -> OrderKey {
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, t.at(sent));
        b.mark_live(k, oid, t.at(sent));
        k
    }

    #[test]
    fn live_order_in_the_snapshot_is_confirmed_and_its_fill_recorded() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = live(&mut b, &t, 10, "a");
        let out = apply_snapshot(&mut b, EX, &snap(vec![remote("a", 4.0)]), t.timing(20, 21));
        assert_eq!(out, Applied::default());
        assert_eq!(b.get(k).unwrap().filled, 4.0);
        assert!((b.spent(EX, 1) - 2.0).abs() < 1e-9);
        assert!((b.open_notional(EX, None) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn live_order_missing_from_a_newer_snapshot_is_released() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = live(&mut b, &t, 10, "a");
        let out = apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(20, 21));
        assert_eq!(out.gone.len(), 1);
        assert_eq!(out.gone[0].oid, "a");
        assert!(b.get(k).is_none());
        assert_eq!(b.open_count(EX, None), 0);
    }

    #[test]
    fn live_order_acked_after_the_snapshot_started_is_kept() {
        let t = T::new();
        let mut b = LocalState::default();
        // Snapshot query sent at 20; the order was acked at 21.
        let k = live(&mut b, &t, 21, "a");
        let out = apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(20, 22));
        assert!(out.gone.is_empty());
        assert_eq!(b.get(k).unwrap().state, OrderState::Live);
        // The next round, started after the ack, may release it.
        let out = apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(25, 26));
        assert_eq!(out.gone.len(), 1);
    }

    #[test]
    fn pending_order_is_left_alone() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, t.at(10));
        apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(20, 21));
        assert_eq!(b.get(k).unwrap().state, OrderState::Pending);
        assert_eq!(b.open_count(EX, None), 1);
    }

    #[test]
    fn pending_order_with_no_answer_for_a_minute_becomes_unknown() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, t.at(10));
        apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(69, 70));
        assert_eq!(b.get(k).unwrap().state, OrderState::Pending);
        // 61 s after it was sent: unknown, and old enough to release.
        let out = apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(71, 72));
        assert_eq!(out.released, 1);
        assert!(b.get(k).is_none());
    }

    #[test]
    fn unknown_order_found_on_the_book_becomes_live() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, t.at(10));
        b.mark_unknown(k, t.at(11));
        let out = apply_snapshot(&mut b, EX, &snap(vec![remote("x", 0.0)]), t.timing(12, 13));
        assert_eq!(out.located, vec!["x".to_string()]);
        assert!(out.adopted.is_empty());
        let o = b.get(k).unwrap();
        assert_eq!(o.state, OrderState::Live);
        assert_eq!(o.exchange_oid.as_deref(), Some("x"));
        assert_eq!(b.open_count(EX, None), 1);
    }

    #[test]
    fn unknown_order_is_matched_by_shape_not_to_a_different_order() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, t.at(10));
        b.mark_unknown(k, t.at(11));
        let mut other = remote("x", 0.0);
        other.px = 0.4;
        let out = apply_snapshot(&mut b, EX, &snap(vec![other]), t.timing(12, 13));
        assert!(out.located.is_empty());
        assert_eq!(out.adopted, vec!["x".to_string()]);
        assert_eq!(b.get(k).unwrap().state, OrderState::Unknown);
        assert_eq!(b.open_count(EX, None), 2);
    }

    #[test]
    fn unknown_order_is_released_only_after_the_grace_period() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, true, t.at(10));
        b.mark_unknown(k, t.at(11));
        // Snapshot started 5 s after the send: too soon to conclude.
        let out = apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(15, 16));
        assert_eq!(out.released, 0);
        assert_eq!(b.open_count(EX, None), 1);
        // Started 11 s after the send: the order never arrived.
        let out = apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(21, 22));
        assert_eq!(out.released, 1);
        assert_eq!(b.open_count(EX, None), 0);
    }

    #[test]
    fn untracked_remote_order_is_adopted() {
        let t = T::new();
        let mut b = LocalState::default();
        let out = apply_snapshot(&mut b, EX, &snap(vec![remote("f", 2.0)]), t.timing(20, 21));
        assert_eq!(out.adopted, vec!["f".to_string()]);
        assert_eq!(b.open_count(EX, Some("T")), 1);
        assert!((b.open_notional(EX, None) - 4.0).abs() < 1e-9);
        // Applying the same snapshot again changes nothing.
        let out = apply_snapshot(&mut b, EX, &snap(vec![remote("f", 2.0)]), t.timing(25, 26));
        assert_eq!(out, Applied::default());
        assert_eq!(b.open_count(EX, None), 1);
    }

    #[test]
    fn order_finished_after_the_snapshot_started_is_not_adopted_back() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = live(&mut b, &t, 10, "a");
        // Snapshot query sent at 20 (order still on the book); cancelled at 21.
        b.finish(k, t.at(21));
        let out = apply_snapshot(&mut b, EX, &snap(vec![remote("a", 0.0)]), t.timing(20, 22));
        assert!(out.adopted.is_empty());
        assert_eq!(b.open_count(EX, None), 0);
        // A later snapshot that still shows it means the cancel did not take.
        let out = apply_snapshot(&mut b, EX, &snap(vec![remote("a", 0.0)]), t.timing(25, 26));
        assert_eq!(out.adopted, vec!["a".to_string()]);
        assert_eq!(b.open_count(EX, None), 1);
    }

    #[test]
    fn other_exchanges_are_untouched() {
        let t = T::new();
        let mut b = LocalState::default();
        let k = b.reserve(
            ExchangeName::Kalshi,
            "K",
            None,
            Side::Buy,
            1.0,
            0.5,
            true,
            t.at(10),
        );
        b.mark_live(k, "k1", t.at(10));
        apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(20, 21));
        assert_eq!(b.open_count(ExchangeName::Kalshi, None), 1);
    }

    #[test]
    fn account_figures_replace_local_ones_and_settled_fills_drop_out() {
        let t = T::new();
        let mut b = LocalState::default();
        b.record_fill_for(EX, "T", Side::Buy, 5.0, 2.0, t.at(10), 1);
        b.record_fill_for(EX, "T", Side::Buy, 1.0, 0.5, t.at(19), 1);
        let mut s = snap(vec![]);
        s.balance = Some(50.0);
        s.positions.insert("T".into(), 5.0);
        s.marks.insert("T".into(), 0.3);
        // Snapshot at 20: the fill at 10 is in it; the one at 19 may not be.
        apply_snapshot(&mut b, EX, &s, t.timing(20, 21));
        assert_eq!(b.account(EX).unwrap().synced_at, Some(t.at(20)));
        assert!((b.held(EX, "T") - 6.0).abs() < 1e-9);
        assert!((b.available_balance(EX).unwrap() - 49.5).abs() < 1e-9);
        assert!((b.exposure(EX) - 1.8).abs() < 1e-9);
        // The spend counter is not reset by a snapshot.
        assert!((b.spent(EX, 1) - 2.5).abs() < 1e-9);
        // A position that went to zero is dropped.
        let mut s = snap(vec![]);
        s.positions.insert("T".into(), 0.0);
        apply_snapshot(&mut b, EX, &s, t.timing(30, 31));
        assert_eq!(b.held(EX, "T"), 0.0);
        assert!(b.account(EX).unwrap().positions.is_empty());
    }

    #[test]
    fn a_round_that_did_not_read_the_balance_keeps_the_old_one() {
        let t = T::new();
        let mut b = LocalState::default();
        b.account_mut(EX).balance = Some(7.0);
        apply_snapshot(&mut b, EX, &snap(vec![]), t.timing(20, 21));
        assert_eq!(b.account(EX).unwrap().balance, Some(7.0));
    }
}
