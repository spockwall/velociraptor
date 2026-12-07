//! The local state: reservations, fills, balance, exposure, rates.

use std::time::{Duration, Instant};

use pretrade::state::*;
use protocol::orders::Side;
use protocol::ExchangeName;

const EX: ExchangeName = ExchangeName::Polymarket;

fn book_with(now: Instant) -> (LocalState, OrderKey) {
    let mut b = LocalState::default();
    let k = b.reserve(EX, "T", Some("c1".into()), Side::Buy, 10.0, 5.0, true, now);
    (b, k)
}

#[test]
fn a_reservation_counts_from_the_moment_it_is_made() {
    let now = Instant::now();
    let (b, _) = book_with(now);
    assert_eq!(b.open_count(EX, Some("T")), 1);
    assert_eq!(b.open_count(EX, None), 1);
    assert_eq!(b.open_count(EX, Some("OTHER")), 0);
    assert_eq!(b.open_count(ExchangeName::Kalshi, None), 0);
    assert!((b.open_notional(EX, None) - 5.0).abs() < 1e-9);
    assert!((b.buy_commitment(EX) - 5.0).abs() < 1e-9);
    assert!((b.buy_pending_shares(EX, "T") - 10.0).abs() < 1e-9);
}

#[test]
fn immediate_orders_commit_collateral_but_do_not_occupy_the_book() {
    let now = Instant::now();
    let mut b = LocalState::default();
    b.reserve(EX, "T", None, Side::Buy, 10.0, 5.0, false, now);
    assert_eq!(b.open_count(EX, None), 0);
    assert_eq!(b.open_notional(EX, None), 0.0);
    assert!((b.buy_commitment(EX) - 5.0).abs() < 1e-9);
}

#[test]
fn a_partial_fill_shrinks_what_the_order_still_holds() {
    let now = Instant::now();
    let (mut b, k) = book_with(now);
    b.record_fill(k, 4.0, 2.0, now, 1);
    assert!((b.open_notional(EX, None) - 3.0).abs() < 1e-9);
    assert!((b.buy_pending_shares(EX, "T") - 6.0).abs() < 1e-9);
    assert!((b.held(EX, "T") - 4.0).abs() < 1e-9);
    assert!((b.spent(EX, 1) - 2.0).abs() < 1e-9);
}

#[test]
fn finishing_releases_the_order_and_remembers_its_id() {
    let now = Instant::now();
    let (mut b, k) = book_with(now);
    b.mark_live(k, "0xabc", now);
    assert_eq!(b.key_for_oid(EX, "0xabc"), Some(k));
    assert!(b.finish(k, now).is_some());
    assert_eq!(b.open_count(EX, None), 0);
    assert_eq!(b.key_for_oid(EX, "0xabc"), None);
    assert_eq!(b.buried_at(EX, "0xabc"), Some(now));
    assert!(b.finish(k, now).is_none());
}

#[test]
fn available_balance_subtracts_unsettled_buys_and_open_buys() {
    let now = Instant::now();
    let (mut b, k) = book_with(now);
    assert_eq!(b.available_balance(EX), None);
    b.account_mut(EX).balance = Some(100.0);
    assert!((b.available_balance(EX).unwrap() - 95.0).abs() < 1e-9);
    b.record_fill(k, 4.0, 2.0, now, 1);
    // 100 - 2 already spent but not yet in the balance - 3 still committed.
    assert!((b.available_balance(EX).unwrap() - 95.0).abs() < 1e-9);
    // A SELL fill does not raise it until the exchange reports it.
    b.record_fill_for(EX, "T", Side::Sell, 1.0, 0.9, now, 1);
    assert!((b.available_balance(EX).unwrap() - 95.0).abs() < 1e-9);
}

#[test]
fn exposure_values_positions_at_their_mark_and_defaults_to_one() {
    let now = Instant::now();
    let mut b = LocalState::default();
    let a = b.account_mut(EX);
    a.positions.insert("A".into(), 10.0);
    a.positions.insert("B".into(), 10.0);
    a.marks.insert("A".into(), 0.25);
    assert!((b.exposure(EX) - 12.5).abs() < 1e-9);
    b.reserve(EX, "C", None, Side::Buy, 10.0, 4.0, true, now);
    assert!((b.exposure(EX) - 16.5).abs() < 1e-9);
}

#[test]
fn the_spend_counter_restarts_on_a_new_day() {
    let now = Instant::now();
    let mut b = LocalState::default();
    b.record_fill_for(EX, "T", Side::Buy, 5.0, 2.0, now, 10);
    assert!((b.spent(EX, 10) - 2.0).abs() < 1e-9);
    assert_eq!(b.spent(EX, 11), 0.0);
}

#[test]
fn rates_count_per_symbol_and_per_account_within_a_minute() {
    let t = Instant::now();
    let mut b = LocalState::default();
    b.record_rate(EX, "A", 1.0, t);
    b.record_rate(EX, "B", 2.0, t);
    let r = b.record_rate(EX, "A", 3.0, t + Duration::from_secs(1));
    assert_eq!(r.symbol_orders, 2);
    assert_eq!(r.account_orders, 3);
    assert!((r.account_notional - 6.0).abs() < 1e-9);
    let r = b.record_rate(EX, "A", 1.0, t + Duration::from_secs(62));
    assert_eq!(r.symbol_orders, 1);
    assert_eq!(r.account_orders, 1);
}
