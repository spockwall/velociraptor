//! What `pretrade.yaml` may contain: defaults, every field, and the keys and
//! types the parser refuses.

use pretrade::{Mode, PretradeConfig, StalePolicy, SyncConfig};
use protocol::ExchangeName::{Kalshi, Polymarket};

const FULL: &str = r#"
enabled: true
sync: { enabled: false, interval_secs: 2, max_staleness_secs: 9, on_stale: allow,
        unknown_grace_secs: 7, fill_settle_secs: 4, sync_before_reject: false,
        user_events_endpoint: "tcp://127.0.0.1:5559" }
exchanges:
  polymarket:
    account: { max_orders_per_min: 60, max_notional_per_min: 500, max_open_orders: 20,
               max_open_notional: 400, max_exposure: 1000, min_free_balance: 10,
               max_daily_spend: 2000 }
    default: { min_qty: 5, max_qty: 100, max_notional: 300, min_px: 0.01, max_px: 0.99,
               allowed_sides: [buy, sell], allowed_kinds: [limit, market],
               allowed_tifs: [GTC, GTD, IOC, FOK], price_ref_max_deviation_pct: 20,
               price_ref_required: true, price_ref_max_age_ms: 5000,
               max_orders_per_min: 30, max_open_orders: 10, max_open_notional: 200,
               max_position: 250 }
    symbols:
      TOK: { max_qty: 50 }
  kalshi: {}
"#;

#[test]
fn empty_document_is_disabled_with_default_sync() {
    let c = PretradeConfig::from_yaml("{}").unwrap();
    assert!(!c.enabled);
    assert!(c.exchanges.is_empty());
    assert_eq!(c.sync, SyncConfig::default());
    assert_eq!(c, PretradeConfig::default());
}

#[test]
fn mode_defaults_to_enforce_and_accepts_observe() {
    assert_eq!(PretradeConfig::from_yaml("{}").unwrap().mode, Mode::Enforce);
    assert_eq!(
        PretradeConfig::from_yaml("mode: observe").unwrap().mode,
        Mode::Observe
    );
    assert!(PretradeConfig::from_yaml("mode: shadow").is_err());
}

#[test]
fn sync_defaults() {
    let s = SyncConfig::default();
    assert!(s.enabled);
    assert_eq!(s.interval_secs, 5);
    assert_eq!(s.max_staleness_secs, 15);
    assert_eq!(s.on_stale, StalePolicy::Reject);
    assert_eq!(s.unknown_grace_secs, 10);
    assert_eq!(s.fill_settle_secs, 3);
    assert!(s.sync_before_reject);
    assert_eq!(s.user_events_endpoint, None);
}

#[test]
fn a_partial_sync_section_keeps_the_other_defaults() {
    let c = PretradeConfig::from_yaml("sync: { interval_secs: 1 }").unwrap();
    assert_eq!(c.sync.interval_secs, 1);
    assert_eq!(c.sync.max_staleness_secs, 15);
    assert!(c.sync.sync_before_reject);
}

#[test]
fn every_field_is_read() {
    let c = PretradeConfig::from_yaml(FULL).unwrap();
    assert!(c.enabled);

    let s = &c.sync;
    assert!(!s.enabled);
    assert_eq!(
        (
            s.interval_secs,
            s.max_staleness_secs,
            s.unknown_grace_secs,
            s.fill_settle_secs
        ),
        (2, 9, 7, 4)
    );
    assert_eq!(s.on_stale, StalePolicy::Allow);
    assert!(!s.sync_before_reject);
    assert_eq!(
        s.user_events_endpoint.as_deref(),
        Some("tcp://127.0.0.1:5559")
    );

    let a = c.account(Polymarket).unwrap();
    assert_eq!(a.max_orders_per_min, Some(60));
    assert_eq!(a.max_notional_per_min, Some(500.0));
    assert_eq!(a.max_open_orders, Some(20));
    assert_eq!(a.max_open_notional, Some(400.0));
    assert_eq!(a.max_exposure, Some(1000.0));
    assert_eq!(a.min_free_balance, Some(10.0));
    assert_eq!(a.max_daily_spend, Some(2000.0));

    let d = &c.exchanges[&Polymarket].default;
    assert_eq!((d.min_qty, d.max_qty), (Some(5.0), Some(100.0)));
    assert_eq!(d.max_notional, Some(300.0));
    assert_eq!((d.min_px, d.max_px), (Some(0.01), Some(0.99)));
    assert_eq!(d.allowed_sides.as_deref().unwrap(), ["buy", "sell"]);
    assert_eq!(d.allowed_kinds.as_deref().unwrap(), ["limit", "market"]);
    assert_eq!(
        d.allowed_tifs.as_deref().unwrap(),
        ["GTC", "GTD", "IOC", "FOK"]
    );
    assert_eq!(d.price_ref_max_deviation_pct, Some(20.0));
    assert_eq!(d.price_ref_required, Some(true));
    assert_eq!(d.price_ref_max_age_ms, Some(5000));
    assert_eq!(d.max_orders_per_min, Some(30));
    assert_eq!(d.max_open_orders, Some(10));
    assert_eq!(d.max_open_notional, Some(200.0));
    assert_eq!(d.max_position, Some(250.0));
}

#[test]
fn an_empty_exchange_entry_sets_no_limits() {
    let c = PretradeConfig::from_yaml(FULL).unwrap();
    let k = &c.exchanges[&Kalshi];
    assert_eq!(*k, Default::default());
    assert_eq!(c.resolve(Kalshi, "ANY").unwrap(), Default::default());
}

#[test]
fn misspelt_keys_fail_the_load_at_every_level() {
    for bad in [
        "enabld: true",
        "unconfigured_exchange: allow",
        "sync: { intervall_secs: 5 }",
        "exchanges: { polymarket: { acount: {} } }",
        "exchanges: { polymarket: { account: { max_open_order: 1 } } }",
        "exchanges: { polymarket: { default: { max_qtty: 1 } } }",
        "exchanges: { polymarket: { symbols: { T: { maxqty: 1 } } } }",
    ] {
        let err = PretradeConfig::from_yaml(bad).unwrap_err();
        assert!(err.contains("unknown field"), "{bad}: {err}");
    }
}

#[test]
fn exchange_keys_must_name_an_exchange() {
    for bad in ["polymarkt", "Polymarket", "POLYMARKET", "nyse", "\"\""] {
        let err = PretradeConfig::from_yaml(&format!("exchanges: {{ {bad}: {{}} }}")).unwrap_err();
        assert!(err.contains("unknown variant"), "{bad}: {err}");
    }
}

#[test]
fn wrong_types_fail_the_load() {
    for bad in [
        "enabled: yes please",
        "sync: { interval_secs: -1 }",
        "sync: { interval_secs: 1.5 }",
        "sync: { on_stale: maybe }",
        "sync: { on_stale: Reject }",
        "exchanges: [polymarket]",
        "exchanges: { polymarket: { default: { max_qty: lots } } }",
        "exchanges: { polymarket: { default: { max_open_orders: -1 } } }",
        "exchanges: { polymarket: { default: { max_open_orders: 1.5 } } }",
        "exchanges: { polymarket: { default: { allowed_sides: buy } } }",
        "exchanges: { polymarket: { default: { price_ref_required: 1 } } }",
        "exchanges: { polymarket: { symbols: [TOK] } }",
        "not: [valid",
    ] {
        assert!(PretradeConfig::from_yaml(bad).is_err(), "accepted: {bad}");
    }
}

#[test]
fn shipped_files_load() {
    let dev =
        PretradeConfig::from_yaml(include_str!("../../../configs/dev/pretrade.yaml")).unwrap();
    assert!(
        !dev.enabled,
        "dev must ship disabled: its orders trade real funds"
    );
    let prod =
        PretradeConfig::from_yaml(include_str!("../../../configs/prod/pretrade.yaml")).unwrap();
    assert!(prod.enabled);
    assert_eq!(
        prod.resolve(Polymarket, "x").unwrap().max_open_orders,
        Some(10)
    );
    assert_eq!(prod.resolve(Kalshi, "x").unwrap().max_qty, Some(200.0));
    // Both exchanges the executor can trade on are covered in both files.
    for cfg in [&dev, &prod] {
        assert!(cfg.exchanges.contains_key(&Polymarket));
        assert!(cfg.exchanges.contains_key(&Kalshi));
    }
}

#[test]
fn the_dev_file_is_a_complete_example() {
    let dev =
        PretradeConfig::from_yaml(include_str!("../../../configs/dev/pretrade.yaml")).unwrap();
    let pm = &dev.exchanges[&Polymarket];
    let (a, d) = (&pm.account, &pm.default);
    let account_fields = [
        a.max_orders_per_min.is_some(),
        a.max_notional_per_min.is_some(),
        a.max_open_orders.is_some(),
        a.max_open_notional.is_some(),
        a.max_exposure.is_some(),
        a.min_free_balance.is_some(),
        a.max_daily_spend.is_some(),
    ];
    let symbol_fields = [
        d.min_qty.is_some(),
        d.max_qty.is_some(),
        d.max_notional.is_some(),
        d.min_px.is_some(),
        d.max_px.is_some(),
        d.allowed_sides.is_some(),
        d.allowed_kinds.is_some(),
        d.allowed_tifs.is_some(),
        d.price_ref_max_deviation_pct.is_some(),
        d.price_ref_required.is_some(),
        d.price_ref_max_age_ms.is_some(),
        d.max_orders_per_min.is_some(),
        d.max_open_orders.is_some(),
        d.max_open_notional.is_some(),
        d.max_position.is_some(),
    ];
    assert!(account_fields.iter().all(|set| *set), "{account_fields:?}");
    assert!(symbol_fields.iter().all(|set| *set), "{symbol_fields:?}");
    assert!(!pm.symbols.is_empty(), "no per-symbol example");
    assert!(!dev.exchanges[&Kalshi].symbols.is_empty());
}
