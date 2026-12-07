//! Every rule: passes, the boundary, and the refusal with its name.

use std::time::Instant;

use pretrade::rules::*;
use pretrade::state::{LocalState, Rates};
use pretrade::{AccountLimits, PretradeLimits};
use protocol::orders::{OrderKind, PlaceOne, Side, Tif};
use protocol::ExchangeName;

const EX: ExchangeName = ExchangeName::Polymarket;

fn order(side: Side, kind: OrderKind, px: f64, qty: f64, tif: Tif) -> PlaceOne {
    PlaceOne {
        client_oid: "c".into(),
        symbol: "T".into(),
        side,
        kind,
        px,
        qty,
        tif,
        market_version: None,
        tick_size: None,
    }
}
fn gtc(px: f64, qty: f64) -> PlaceOne {
    order(Side::Buy, OrderKind::Limit, px, qty, Tif::Gtc)
}
fn limits(yaml: &str) -> PretradeLimits {
    serde_yaml::from_str(yaml).unwrap()
}
fn account(yaml: &str) -> AccountLimits {
    serde_yaml::from_str(yaml).unwrap()
}
fn check(l: &PretradeLimits, p: &PlaceOne, r: Option<ReferencePrice>) -> Result<(), Rejection> {
    stateless::check(l, p, size_order(EX, p, r.map(|r| r.px)), r)
}
fn rule(r: Result<(), Rejection>) -> &'static str {
    r.unwrap_err().rule
}

#[test]
fn sizing_follows_the_order_kind() {
    let s = size_order(EX, &gtc(0.4, 10.0), None);
    assert_eq!((s.shares, s.notional), (10.0, 4.0));
    // Polymarket market BUY: qty is collateral.
    let m = order(Side::Buy, OrderKind::Market, 0.0, 5.0, Tif::Fok);
    let s = size_order(EX, &m, Some(0.5));
    assert_eq!((s.shares, s.notional), (10.0, 5.0));
    let s = size_order(EX, &m, None);
    assert_eq!((s.shares, s.notional), (500.0, 5.0));
    // Market SELL: qty is shares.
    let m = order(Side::Sell, OrderKind::Market, 0.0, 5.0, Tif::Fok);
    assert_eq!(size_order(EX, &m, Some(0.5)).notional, 2.5);
    assert_eq!(size_order(EX, &m, None).notional, 5.0);
}

#[test]
fn unset_limits_pass_everything() {
    assert!(check(&PretradeLimits::default(), &gtc(0.5, 1e9), None).is_ok());
}

#[test]
fn qty_bounds() {
    let l = limits("{ min_qty: 5, max_qty: 10 }");
    assert!(check(&l, &gtc(0.5, 5.0), None).is_ok());
    assert!(check(&l, &gtc(0.5, 10.0), None).is_ok());
    assert_eq!(rule(check(&l, &gtc(0.5, 4.99), None)), "qty_bounds");
    assert_eq!(rule(check(&l, &gtc(0.5, 10.01), None)), "qty_bounds");
    assert_eq!(
        rule(check(&PretradeLimits::default(), &gtc(0.5, 0.0), None)),
        "qty_bounds"
    );
    assert_eq!(
        rule(check(&PretradeLimits::default(), &gtc(0.5, f64::NAN), None)),
        "qty_bounds"
    );
}

#[test]
fn max_notional() {
    let l = limits("{ max_notional: 5 }");
    assert!(check(&l, &gtc(0.5, 10.0), None).is_ok());
    assert_eq!(rule(check(&l, &gtc(0.51, 10.0), None)), "max_notional");
    // Market BUY: the qty itself is the notional.
    let m = order(Side::Buy, OrderKind::Market, 0.0, 5.01, Tif::Fok);
    assert_eq!(rule(check(&l, &m, None)), "max_notional");
}

#[test]
fn price_bounds_apply_to_limit_orders_only() {
    let l = limits("{ min_px: 0.05, max_px: 0.95 }");
    assert!(check(&l, &gtc(0.05, 1.0), None).is_ok());
    assert!(check(&l, &gtc(0.95, 1.0), None).is_ok());
    assert_eq!(rule(check(&l, &gtc(0.04, 1.0), None)), "price_bounds");
    assert_eq!(rule(check(&l, &gtc(0.96, 1.0), None)), "price_bounds");
    let m = order(Side::Buy, OrderKind::Market, 0.0, 1.0, Tif::Fok);
    assert!(check(&l, &m, None).is_ok());
}

#[test]
fn allowed_lists() {
    let l = limits("{ allowed_sides: [buy], allowed_kinds: [limit], allowed_tifs: [gtc, IOC] }");
    assert!(check(&l, &gtc(0.5, 1.0), None).is_ok());
    assert!(check(
        &l,
        &order(Side::Buy, OrderKind::Limit, 0.5, 1.0, Tif::Ioc),
        None
    )
    .is_ok());
    assert_eq!(
        rule(check(
            &l,
            &order(Side::Sell, OrderKind::Limit, 0.5, 1.0, Tif::Gtc),
            None
        )),
        "allowed_sides"
    );
    assert_eq!(
        rule(check(
            &l,
            &order(Side::Buy, OrderKind::Market, 0.0, 1.0, Tif::Ioc),
            None
        )),
        "allowed_kinds"
    );
    assert_eq!(
        rule(check(
            &l,
            &order(Side::Buy, OrderKind::Limit, 0.5, 1.0, Tif::Fok),
            None
        )),
        "allowed_tifs"
    );
}

#[test]
fn price_sanity_with_and_without_a_reference() {
    let fresh = Some(ReferencePrice {
        px: 0.50,
        age_ms: 100,
    });
    let l = limits("{ price_ref_max_deviation_pct: 20 }");
    assert!(check(&l, &gtc(0.60, 1.0), fresh).is_ok());
    assert_eq!(rule(check(&l, &gtc(0.61, 1.0), fresh)), "price_sanity");
    // No reference: let through unless one is required.
    assert!(check(&l, &gtc(0.99, 1.0), None).is_ok());
    let req = limits("{ price_ref_max_deviation_pct: 20, price_ref_required: true }");
    assert_eq!(rule(check(&req, &gtc(0.5, 1.0), None)), "price_sanity");
    // A stale reference counts as missing.
    let aged = limits("{ price_ref_max_deviation_pct: 20, price_ref_max_age_ms: 1000 }");
    let stale = Some(ReferencePrice {
        px: 0.50,
        age_ms: 1001,
    });
    assert!(check(&aged, &gtc(0.99, 1.0), stale).is_ok());
    let aged_req = limits(
        "{ price_ref_max_deviation_pct: 20, price_ref_max_age_ms: 1000, price_ref_required: true }",
    );
    assert_eq!(
        rule(check(&aged_req, &gtc(0.5, 1.0), stale)),
        "price_sanity"
    );
    assert!(check(
        &aged_req,
        &gtc(0.5, 1.0),
        Some(ReferencePrice {
            px: 0.5,
            age_ms: 1000
        })
    )
    .is_ok());
}

#[test]
fn rate_rules() {
    let r = |s, a, n| Rates {
        symbol_orders: s,
        account_orders: a,
        account_notional: n,
    };
    let l = limits("{ max_orders_per_min: 2 }");
    let a = account("{ max_orders_per_min: 3, max_notional_per_min: 10 }");
    assert!(rate::check(&l, &a, r(2, 3, 10.0)).is_ok());
    assert_eq!(rule(rate::check(&l, &a, r(3, 3, 1.0))), "rate_limit");
    assert_eq!(
        rule(rate::check(&l, &a, r(1, 4, 1.0))),
        "account_rate_limit"
    );
    assert_eq!(
        rule(rate::check(&l, &a, r(1, 1, 10.01))),
        "account_notional_rate"
    );
}

fn st(
    l: &PretradeLimits,
    a: &AccountLimits,
    b: &mut LocalState,
    p: &PlaceOne,
) -> Result<(), Rejection> {
    stateful::check(b, EX, l, a, 1, p, size_order(EX, p, None))
}

#[test]
fn open_order_caps_count_resting_orders_only() {
    let now = Instant::now();
    let l = limits("{ max_open_orders: 1 }");
    let a = account("{ max_open_orders: 2 }");
    let mut b = LocalState::default();
    assert!(st(&l, &a, &mut b, &gtc(0.5, 1.0)).is_ok());
    b.reserve(EX, "T", None, Side::Buy, 1.0, 0.5, true, now);
    assert_eq!(rule(st(&l, &a, &mut b, &gtc(0.5, 1.0))), "max_open_orders");
    // An IOC does not rest, so it is neither counted nor checked.
    let ioc = order(Side::Buy, OrderKind::Limit, 0.5, 1.0, Tif::Ioc);
    assert!(st(&l, &a, &mut b, &ioc).is_ok());
    // Another symbol is free of the per-symbol cap but not the account's.
    let mut other = gtc(0.5, 1.0);
    other.symbol = "U".into();
    assert!(st(&l, &a, &mut b, &other).is_ok());
    b.reserve(EX, "U", None, Side::Buy, 1.0, 0.5, true, now);
    other.symbol = "V".into();
    assert_eq!(rule(st(&l, &a, &mut b, &other)), "account_max_open_orders");
    assert!(st(&l, &a, &mut b, &other).unwrap_err().is_stateful);
}

#[test]
fn open_notional_caps() {
    let now = Instant::now();
    let l = limits("{ max_open_notional: 5 }");
    let a = account("{ max_open_notional: 8 }");
    let mut b = LocalState::default();
    b.reserve(EX, "T", None, Side::Sell, 10.0, 3.0, true, now);
    assert!(st(&l, &a, &mut b, &gtc(0.2, 10.0)).is_ok());
    assert_eq!(
        rule(st(&l, &a, &mut b, &gtc(0.21, 10.0))),
        "max_open_notional"
    );
    b.reserve(EX, "U", None, Side::Buy, 10.0, 4.0, true, now);
    assert_eq!(
        rule(st(&l, &a, &mut b, &gtc(0.2, 10.0))),
        "account_max_open_notional"
    );
}

#[test]
fn position_cap_counts_holdings_and_open_buys() {
    let now = Instant::now();
    let l = limits("{ max_position: 20 }");
    let a = AccountLimits::default();
    let mut b = LocalState::default();
    b.account_mut(EX).positions.insert("T".into(), 8.0);
    b.reserve(EX, "T", None, Side::Buy, 7.0, 3.5, true, now);
    assert!(st(&l, &a, &mut b, &gtc(0.5, 5.0)).is_ok());
    assert_eq!(rule(st(&l, &a, &mut b, &gtc(0.5, 5.01))), "max_position");
    // A SELL is never held back by the position cap.
    let sell = order(Side::Sell, OrderKind::Limit, 0.5, 1000.0, Tif::Gtc);
    assert!(st(&l, &a, &mut b, &sell).is_ok());
}

#[test]
fn exposure_balance_and_daily_spend() {
    let now = Instant::now();
    let none = PretradeLimits::default();
    let mut b = LocalState::default();
    {
        let acct = b.account_mut(EX);
        acct.positions.insert("H".into(), 10.0);
        acct.marks.insert("H".into(), 0.5);
        acct.balance = Some(20.0);
    }
    b.reserve(EX, "T", None, Side::Buy, 10.0, 4.0, true, now);

    let a = account("{ max_exposure: 12 }");
    assert!(st(&none, &a, &mut b, &gtc(0.3, 10.0)).is_ok());
    assert_eq!(
        rule(st(&none, &a, &mut b, &gtc(0.31, 10.0))),
        "max_exposure"
    );

    let a = account("{ min_free_balance: 10 }");
    assert!(st(&none, &a, &mut b, &gtc(0.6, 10.0)).is_ok());
    assert_eq!(
        rule(st(&none, &a, &mut b, &gtc(0.61, 10.0))),
        "min_free_balance"
    );

    b.record_fill_for(EX, "X", Side::Buy, 1.0, 2.0, now, 1);
    let a = account("{ max_daily_spend: 10 }");
    assert!(st(&none, &a, &mut b, &gtc(0.4, 10.0)).is_ok());
    assert_eq!(
        rule(st(&none, &a, &mut b, &gtc(0.41, 10.0))),
        "max_daily_spend"
    );
}

#[test]
fn balance_rule_refuses_when_the_balance_was_never_read() {
    let a = account("{ min_free_balance: 0 }");
    let mut b = LocalState::default();
    let r = st(&PretradeLimits::default(), &a, &mut b, &gtc(0.5, 1.0)).unwrap_err();
    assert_eq!(r.rule, "min_free_balance");
    assert!(r.detail.contains("not known"));
}

// ── single rules: each is a pure function of its limit and its figures ──

#[test]
fn a_rule_without_a_limit_passes_whatever_the_figures() {
    assert!(rate::symbol_orders(None, u32::MAX).is_ok());
    assert!(rate::account_orders(None, u32::MAX).is_ok());
    assert!(rate::account_notional(None, f64::MAX).is_ok());
    assert!(stateful::open_orders("max_open_orders", "symbol", None, u32::MAX).is_ok());
    assert!(stateful::open_notional("max_open_notional", "symbol", None, 1e12, 1e12).is_ok());
    assert!(stateful::max_position(None, 1e12, 1e12, 1e12).is_ok());
    assert!(stateful::max_exposure(None, 1e12, 1e12).is_ok());
    assert!(stateful::min_free_balance(None, None, 1e12).is_ok());
    assert!(stateful::max_daily_spend(None, 1e12, 1e12, 1e12).is_ok());
}

#[test]
fn rate_rules_allow_the_limit_itself() {
    assert!(rate::symbol_orders(Some(3), 3).is_ok());
    assert_eq!(rule(rate::symbol_orders(Some(3), 4)), "rate_limit");
    assert!(rate::account_orders(Some(3), 3).is_ok());
    assert_eq!(rule(rate::account_orders(Some(3), 4)), "account_rate_limit");
    assert!(rate::account_notional(Some(10.0), 10.0).is_ok());
    assert_eq!(
        rule(rate::account_notional(Some(10.0), 10.01)),
        "account_notional_rate"
    );
}

#[test]
fn open_order_rule_counts_the_new_order_as_one_more() {
    // `open` is the count before the order: max 2 has room at 1, not at 2.
    assert!(stateful::open_orders("max_open_orders", "symbol", Some(2), 1).is_ok());
    let e = stateful::open_orders("max_open_orders", "symbol", Some(2), 2).unwrap_err();
    assert_eq!(e.rule, "max_open_orders");
    assert!(e.is_stateful);
    assert_eq!(e.detail, "2 open orders on the symbol, max 2");
    // The same function serves the account-wide rule under its own name.
    let e = stateful::open_orders("account_max_open_orders", "exchange", Some(0), 0).unwrap_err();
    assert_eq!(e.rule, "account_max_open_orders");
    assert_eq!(e.detail, "0 open orders on the exchange, max 0");
}

#[test]
fn sum_rules_allow_landing_exactly_on_the_limit() {
    assert!(stateful::open_notional("max_open_notional", "symbol", Some(1.0), 0.7, 0.3).is_ok());
    assert!(stateful::open_notional("max_open_notional", "symbol", Some(1.0), 0.7, 0.31).is_err());
    assert!(stateful::max_position(Some(10.0), 4.0, 3.0, 3.0).is_ok());
    assert_eq!(
        rule(stateful::max_position(Some(10.0), 4.0, 3.0, 3.01)),
        "max_position"
    );
    assert!(stateful::max_exposure(Some(5.0), 4.9, 0.1).is_ok());
    assert_eq!(
        rule(stateful::max_exposure(Some(5.0), 4.9, 0.2)),
        "max_exposure"
    );
    assert!(stateful::max_daily_spend(Some(9.0), 5.0, 3.0, 1.0).is_ok());
    assert_eq!(
        rule(stateful::max_daily_spend(Some(9.0), 5.0, 3.0, 1.01)),
        "max_daily_spend"
    );
}

#[test]
fn balance_rule_needs_a_balance() {
    assert!(stateful::min_free_balance(Some(10.0), Some(15.0), 5.0).is_ok());
    assert_eq!(
        rule(stateful::min_free_balance(Some(10.0), Some(15.0), 5.01)),
        "min_free_balance"
    );
    let e = stateful::min_free_balance(Some(10.0), None, 0.0).unwrap_err();
    assert_eq!(e.detail, "balance is not known");
    assert!(e.is_stateful);
}

#[test]
fn stateless_rules_can_be_called_one_at_a_time() {
    let l = limits("{ min_qty: 5, max_qty: 10, max_notional: 4, min_px: 0.1, max_px: 0.9, allowed_sides: [buy] }");
    let p = gtc(0.5, 20.0);
    // The whole group stops at the first failure …
    assert_eq!(rule(check(&l, &p, None)), "qty_bounds");
    // … while each rule answers for itself.
    assert_eq!(rule(stateless::qty_bounds(&l, &p)), "qty_bounds");
    assert_eq!(
        rule(stateless::max_notional(&l, size_order(EX, &p, None))),
        "max_notional"
    );
    assert!(stateless::price_bounds(&l, &p).is_ok());
    assert!(stateless::allowed_sides(&l, &p).is_ok());
    assert!(stateless::allowed_kinds(&l, &p).is_ok());
    assert!(stateless::allowed_tifs(&l, &p).is_ok());
    assert!(stateless::price_sanity(&l, &p, None).is_ok());
    let stateless_reject = stateless::qty_bounds(&l, &p).unwrap_err();
    assert!(!stateless_reject.is_stateful);
}
