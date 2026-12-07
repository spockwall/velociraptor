//! The `Validate` trait: what each struct refuses, and how errors are worded.

use pretrade::utils::checks::{non_negative, one_of, ordered};
use pretrade::{
    AccountLimits, ExchangePretrade, PretradeConfig, PretradeLimits, SyncConfig, Validate,
};

fn limits(body: &str) -> Result<PretradeConfig, String> {
    PretradeConfig::from_yaml(&format!(
        "exchanges: {{ polymarket: {{ default: {{ {body} }} }} }}"
    ))
}

fn account(body: &str) -> Result<PretradeConfig, String> {
    PretradeConfig::from_yaml(&format!(
        "exchanges: {{ polymarket: {{ account: {{ {body} }} }} }}"
    ))
}

#[test]
fn symbol_limits_must_not_be_negative_or_non_finite() {
    for field in [
        "min_qty",
        "max_qty",
        "max_notional",
        "min_px",
        "max_px",
        "price_ref_max_deviation_pct",
        "max_open_notional",
        "max_position",
    ] {
        for value in ["-0.01", ".nan", ".inf", "-.inf"] {
            let err = limits(&format!("{field}: {value}")).unwrap_err();
            assert!(
                err.starts_with(&format!("exchanges.polymarket.default.{field}:")),
                "{field}: {value} → {err}"
            );
        }
        limits(&format!("{field}: 0")).unwrap_or_else(|e| panic!("{field}: 0 refused: {e}"));
    }
}

#[test]
fn account_limits_must_not_be_negative_or_non_finite() {
    for field in [
        "max_notional_per_min",
        "max_open_notional",
        "max_exposure",
        "min_free_balance",
        "max_daily_spend",
    ] {
        for value in ["-1", ".nan", ".inf"] {
            let err = account(&format!("{field}: {value}")).unwrap_err();
            assert!(
                err.starts_with(&format!("exchanges.polymarket.account.{field}:")),
                "{field}: {value} → {err}"
            );
        }
        account(&format!("{field}: 0")).unwrap_or_else(|e| panic!("{field}: 0 refused: {e}"));
    }
}

#[test]
fn a_minimum_may_equal_but_not_exceed_its_maximum() {
    limits("min_qty: 5, max_qty: 5").unwrap();
    limits("min_px: 0.5, max_px: 0.5").unwrap();
    limits("min_qty: 5").unwrap();
    limits("max_qty: 5").unwrap();

    let err = limits("min_qty: 10, max_qty: 5").unwrap_err();
    assert!(err.contains("min_qty 10 is above max_qty 5"), "{err}");
    let err = limits("min_px: 0.9, max_px: 0.1").unwrap_err();
    assert!(err.contains("min_px 0.9 is above max_px 0.1"), "{err}");
}

#[test]
fn allowed_lists_take_known_values_in_any_case() {
    limits("allowed_sides: [BUY, Sell]").unwrap();
    limits("allowed_kinds: [LIMIT, Market]").unwrap();
    limits("allowed_tifs: [gtc, Gtd, IOC, fok]").unwrap();
    limits("allowed_sides: []").unwrap();

    for (bad, field) in [
        ("allowed_sides: [long]", "allowed_sides"),
        ("allowed_sides: [buy, short]", "allowed_sides"),
        ("allowed_kinds: [stop]", "allowed_kinds"),
        ("allowed_tifs: [GTX]", "allowed_tifs"),
        ("allowed_tifs: [FAK]", "allowed_tifs"),
    ] {
        let err = limits(bad).unwrap_err();
        assert!(
            err.starts_with(&format!(
                "exchanges.polymarket.default.{field}: unknown value"
            )),
            "{bad} → {err}"
        );
    }
}

#[test]
fn sync_interval_and_staleness() {
    PretradeConfig::from_yaml("sync: { interval_secs: 1, max_staleness_secs: 1 }").unwrap();

    let err = PretradeConfig::from_yaml("sync: { interval_secs: 0 }").unwrap_err();
    assert!(err.starts_with("sync.interval_secs"), "{err}");
    let err = PretradeConfig::from_yaml("sync: { interval_secs: 10, max_staleness_secs: 5 }")
        .unwrap_err();
    assert!(
        err.starts_with("sync.max_staleness_secs 5 is below"),
        "{err}"
    );
    // The check holds even when reconciliation is switched off.
    assert!(PretradeConfig::from_yaml("sync: { enabled: false, interval_secs: 0 }").is_err());
}

#[test]
fn symbol_keys_must_be_usable() {
    for key in ["''", "' TOK'", "'TOK '", "' '"] {
        let doc = format!("exchanges: {{ kalshi: {{ symbols: {{ {key}: {{}} }} }} }}");
        let err = PretradeConfig::from_yaml(&doc).unwrap_err();
        assert!(
            err.starts_with("exchanges.kalshi.symbols: key"),
            "{key} → {err}"
        );
    }
    PretradeConfig::from_yaml("exchanges: { kalshi: { symbols: { 'A B': {}, '123': {} } } }")
        .unwrap();
}

#[test]
fn errors_name_the_scope_they_come_from() {
    for (doc, path) in [
        (
            "exchanges: { kalshi: { symbols: { T: { max_qty: -1 } } } }",
            "exchanges.kalshi.symbols.T.max_qty",
        ),
        (
            "exchanges: { kalshi: { default: { max_qty: -1 } } }",
            "exchanges.kalshi.default.max_qty",
        ),
        (
            "exchanges: { polymarket: { account: { max_exposure: -1 } } }",
            "exchanges.polymarket.account.max_exposure",
        ),
        (
            "exchanges: { polymarket: { symbols: { T: { allowed_tifs: [X] } } } }",
            "exchanges.polymarket.symbols.T.allowed_tifs",
        ),
    ] {
        let err = PretradeConfig::from_yaml(doc).unwrap_err();
        assert!(err.starts_with(path), "{doc} → {err}");
    }
}

#[test]
fn a_bad_exchange_fails_the_document_even_when_disabled() {
    let doc = "enabled: false\nexchanges: { kalshi: { default: { max_qty: -1 } } }";
    assert!(PretradeConfig::from_yaml(doc).is_err());
}

#[test]
fn each_struct_validates_on_its_own() {
    assert!(PretradeLimits::default().validate("x").is_ok());
    assert!(AccountLimits::default().validate("x").is_ok());
    assert!(ExchangePretrade::default().validate("x").is_ok());
    assert!(SyncConfig::default().validate("sync").is_ok());
    assert!(PretradeConfig::default().validate("").is_ok());

    let bad = PretradeLimits {
        max_position: Some(-1.0),
        ..Default::default()
    };
    assert_eq!(
        bad.validate("here").unwrap_err(),
        "here.max_position: must be a non-negative number, got -1"
    );

    let bad = AccountLimits {
        min_free_balance: Some(f64::NAN),
        ..Default::default()
    };
    assert!(bad
        .validate("acct")
        .unwrap_err()
        .starts_with("acct.min_free_balance:"));

    let bad = SyncConfig {
        interval_secs: 0,
        ..Default::default()
    };
    assert!(bad
        .validate("s")
        .unwrap_err()
        .starts_with("s.interval_secs"));
}

#[test]
fn a_struct_built_in_code_is_checked_by_its_parents() {
    let mut ex = ExchangePretrade::default();
    ex.symbols.insert(
        "T".into(),
        PretradeLimits {
            min_qty: Some(2.0),
            max_qty: Some(1.0),
            ..Default::default()
        },
    );
    assert!(ex
        .validate("exchanges.kalshi")
        .unwrap_err()
        .starts_with("exchanges.kalshi.symbols.T"));

    let mut cfg = PretradeConfig::default();
    cfg.exchanges.insert(protocol::ExchangeName::Kalshi, ex);
    assert!(cfg
        .validate("")
        .unwrap_err()
        .starts_with("exchanges.kalshi.symbols.T"));
}

#[test]
fn range_checks() {
    assert!(non_negative("a", "b", None).is_ok());
    assert!(non_negative("a", "b", Some(0.0)).is_ok());
    assert!(non_negative("a", "b", Some(1e12)).is_ok());
    assert!(non_negative("a", "b", Some(-0.0)).is_ok());
    assert!(non_negative("a", "b", Some(-1e-9)).is_err());
    assert!(non_negative("a", "b", Some(f64::INFINITY)).is_err());
    assert!(non_negative("a", "b", Some(f64::NAN)).is_err());

    assert!(ordered("a", "lo", None, "hi", None).is_ok());
    assert!(ordered("a", "lo", Some(9.0), "hi", None).is_ok());
    assert!(ordered("a", "lo", None, "hi", Some(1.0)).is_ok());
    assert!(ordered("a", "lo", Some(1.0), "hi", Some(1.0)).is_ok());
    assert_eq!(
        ordered("a", "lo", Some(2.0), "hi", Some(1.0)).unwrap_err(),
        "a: lo 2 is above hi 1"
    );

    assert!(one_of("a", "b", &None, &["x"]).is_ok());
    assert!(one_of("a", "b", &Some(vec![]), &["x"]).is_ok());
    assert!(one_of("a", "b", &Some(vec!["X".into(), "x".into()]), &["x"]).is_ok());
    assert!(
        one_of("a", "b", &Some(vec!["x".into(), "y".into()]), &["x"])
            .unwrap_err()
            .starts_with("a.b: unknown value \"y\"")
    );
}
