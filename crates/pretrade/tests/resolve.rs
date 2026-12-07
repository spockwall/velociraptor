//! Lookups on a loaded config: per-symbol limits, account limits, what the
//! reconcile task has to read, and which exchanges are covered.

use pretrade::{PretradeConfig, PretradeLimits};
use protocol::ExchangeName::{Binance, Kalshi, Okx, Polymarket};

fn cfg() -> PretradeConfig {
    PretradeConfig::from_yaml(
        r#"
enabled: true
exchanges:
  polymarket:
    account: { max_open_orders: 20 }
    default: { max_qty: 100, max_notional: 500, allowed_sides: [buy, sell] }
    symbols:
      TOK: { max_qty: 50, allowed_sides: [buy] }
      OTHER: { min_px: 0.1 }
  kalshi: {}
"#,
    )
    .unwrap()
}

/// Limits with every field set, all derived from `n` so two calls differ.
fn all_set(n: f64) -> PretradeLimits {
    PretradeLimits {
        min_qty: Some(n),
        max_qty: Some(n + 1.0),
        max_notional: Some(n + 2.0),
        min_px: Some(n + 3.0),
        max_px: Some(n + 4.0),
        allowed_sides: Some(vec![format!("side{n}")]),
        allowed_kinds: Some(vec![format!("kind{n}")]),
        allowed_tifs: Some(vec![format!("tif{n}")]),
        price_ref_max_deviation_pct: Some(n + 5.0),
        price_ref_required: Some(n > 50.0),
        price_ref_max_age_ms: Some(n as u64 + 6),
        max_orders_per_min: Some(n as u32 + 7),
        max_open_orders: Some(n as u32 + 8),
        max_open_notional: Some(n + 9.0),
        max_position: Some(n + 10.0),
    }
}

#[test]
fn an_exchange_without_an_entry_resolves_to_none() {
    assert!(cfg().resolve(Binance, "anything").is_none());
    assert!(cfg().account(Binance).is_none());
    assert!(!cfg().needs_positions(Binance));
}

#[test]
fn a_symbol_without_an_override_gets_the_default() {
    let c = cfg();
    let l = c.resolve(Polymarket, "UNLISTED").unwrap();
    assert_eq!(l, c.exchanges[&Polymarket].default);
}

#[test]
fn an_override_replaces_only_the_fields_it_sets() {
    let l = cfg().resolve(Polymarket, "TOK").unwrap();
    assert_eq!(l.max_qty, Some(50.0));
    assert_eq!(l.allowed_sides.as_deref().unwrap(), ["buy"]);
    assert_eq!(l.max_notional, Some(500.0));

    let l = cfg().resolve(Polymarket, "OTHER").unwrap();
    assert_eq!(l.min_px, Some(0.1));
    assert_eq!(l.max_qty, Some(100.0));
}

#[test]
fn symbol_lookup_is_exact() {
    let c = cfg();
    for near in ["tok", "TOK ", "TO"] {
        assert_eq!(
            c.resolve(Polymarket, near).unwrap().max_qty,
            Some(100.0),
            "{near:?}"
        );
    }
}

#[test]
fn overrides_do_not_leak_between_exchanges() {
    assert_eq!(
        cfg().resolve(Kalshi, "TOK").unwrap(),
        PretradeLimits::default()
    );
}

#[test]
fn merging_covers_every_field() {
    let (base, over) = (all_set(1.0), all_set(100.0));
    // Everything set in the override wins …
    assert_eq!(base.merged_with(&over), over);
    // … an empty override changes nothing …
    assert_eq!(base.merged_with(&PretradeLimits::default()), base);
    // … and an empty base takes the override whole.
    assert_eq!(PretradeLimits::default().merged_with(&over), over);
}

#[test]
fn merging_leaves_both_inputs_untouched() {
    let (base, over) = (all_set(1.0), all_set(100.0));
    let _ = base.merged_with(&over);
    assert_eq!(base, all_set(1.0));
    assert_eq!(over, all_set(100.0));
}

#[test]
fn account_limits_belong_to_their_exchange() {
    let c = cfg();
    assert_eq!(c.account(Polymarket).unwrap().max_open_orders, Some(20));
    assert_eq!(c.account(Kalshi).unwrap().max_open_orders, None);
}

#[test]
fn positions_are_needed_only_by_position_and_exposure_limits() {
    let needs = |body: &str| {
        PretradeConfig::from_yaml(&format!("exchanges: {{ polymarket: {{ {body} }} }}"))
            .unwrap()
            .needs_positions(Polymarket)
    };
    assert!(!needs(""));
    assert!(!needs("default: { max_qty: 5, max_open_orders: 2 }"));
    assert!(!needs(
        "account: { min_free_balance: 5, max_daily_spend: 9 }"
    ));
    assert!(needs("default: { max_position: 5 }"));
    assert!(needs("symbols: { T: { max_position: 5 } }"));
    assert!(needs("account: { max_exposure: 5 }"));
}

#[test]
fn the_balance_is_needed_only_by_min_free_balance() {
    let needs = |body: &str| {
        PretradeConfig::from_yaml(&format!(
            "exchanges: {{ polymarket: {{ account: {{ {body} }} }} }}"
        ))
        .unwrap()
        .account(Polymarket)
        .unwrap()
        .needs_balance()
    };
    assert!(!needs(""));
    assert!(!needs("max_daily_spend: 5, max_exposure: 5"));
    assert!(needs("min_free_balance: 0"));
}

#[test]
fn an_enabled_config_must_cover_every_traded_exchange() {
    let c = cfg();
    assert!(c.uncovered(&[Polymarket, Kalshi]).is_empty());
    assert!(c.ensure_covers(&[Polymarket, Kalshi]).is_ok());
    assert!(c.ensure_covers(&[]).is_ok());

    assert_eq!(
        c.uncovered(&[Polymarket, Okx, Binance, Okx]),
        [Binance, Okx]
    );
    let err = c.ensure_covers(&[Polymarket, Okx, Binance]).unwrap_err();
    assert!(
        err.starts_with("exchanges: no entry for binance, okx"),
        "{err}"
    );
}

#[test]
fn an_entry_without_limits_counts_as_covered() {
    let c = PretradeConfig::from_yaml("enabled: true\nexchanges: { kalshi: {} }").unwrap();
    assert!(c.ensure_covers(&[Kalshi]).is_ok());
    assert!(c.ensure_covers(&[Polymarket]).is_err());
}

#[test]
fn a_disabled_config_covers_everything() {
    let c = PretradeConfig::from_yaml("enabled: false").unwrap();
    assert!(c.uncovered(&[Polymarket, Kalshi]).is_empty());
    assert!(c.ensure_covers(&[Polymarket, Kalshi]).is_ok());
}
