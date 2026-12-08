//! The pre-trade module driven through `Executor::handle_request`, against
//! an in-memory exchange that both takes orders and answers the reconcile
//! task's questions. No network, no Redis.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use executor::control::{ControlState, ShutdownState};
use executor::gateway::ClientMap;
use executor::ops::{AuditSink, Metrics};
use executor::pretrade::{
    AccountSource, Effect, OrderEvent, OrderState, RemoteOrder, RemotePosition, SourceMap,
};
use executor::rest::{CancelOutcome, RestOrderClient};
use executor::{Executor, ExecutorBuild};
use protocol::orders::{
    FillInfo, HeartbeatAck, OrderAck, OrderAction, OrderError, OrderKind, OrderRequest,
    OrderResponse, OrderResult, OrderStatus, PlaceOne, Side, Tif,
};
use protocol::ExchangeName;
use tempfile::{tempdir, TempDir};

const EX: ExchangeName = ExchangeName::Polymarket;

/// How the exchange treats the next `place`.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Accept; a GTC order rests, an IOC order fills in full at its price.
    Accept,
    /// Accept the order but lose the answer.
    TimeoutAccepted,
    /// Lose the request.
    TimeoutLost,
    /// Refuse with a 400.
    Refuse,
}

struct World {
    mode: Mode,
    /// Orders on the book.
    book: Vec<RemoteOrder>,
    /// Every order ever accepted, with its final state.
    history: HashMap<String, RemoteOrder>,
    balance: f64,
    tokens: HashMap<String, f64>,
    spent_today: f64,
    /// When true every account query fails.
    down: bool,
    seq: u32,
}

struct Exchange {
    w: Mutex<World>,
    places: AtomicU32,
    /// How many times the open orders were read: once per reconcile round.
    rounds: AtomicU32,
    delay: Duration,
}

impl Exchange {
    fn w(&self) -> std::sync::MutexGuard<'_, World> {
        self.w.lock().unwrap()
    }
    fn set(&self, mode: Mode) {
        self.w().mode = mode;
    }
    /// Someone else takes the order off the book, having filled `filled`.
    fn remove(&self, id: &str, filled: f64) {
        let mut w = self.w();
        w.book.retain(|o| o.id != id);
        let o = w.history.get_mut(id).expect("known order");
        o.filled = filled;
        o.open = false;
    }
    /// An order appears that the executor did not send.
    fn foreign(&self, id: &str, symbol: &str, px: f64, qty: f64) {
        let o = RemoteOrder {
            id: id.into(),
            symbol: symbol.into(),
            side: Side::Buy,
            px,
            qty,
            filled: 0.0,
            open: true,
        };
        let mut w = self.w();
        w.history.insert(id.into(), o.clone());
        w.book.push(o);
    }
}

#[async_trait]
impl RestOrderClient for Exchange {
    async fn place(&self, p: &PlaceOne) -> Result<OrderAck, OrderError> {
        self.places.fetch_add(1, Ordering::Relaxed);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let mut w = self.w();
        match w.mode {
            Mode::Refuse => {
                return Err(OrderError::ExchangeRejected {
                    code: Some("400".into()),
                    message: "refused".into(),
                })
            }
            Mode::TimeoutLost => return Err(OrderError::Timeout),
            _ => {}
        }
        w.seq += 1;
        let id = format!("0x{}", w.seq);
        let rests = matches!(p.tif, Tif::Gtc | Tif::Gtd);
        let o = RemoteOrder {
            id: id.clone(),
            symbol: p.symbol.clone(),
            side: p.side,
            px: p.px,
            qty: p.qty,
            filled: if rests { 0.0 } else { p.qty },
            open: rests,
        };
        w.history.insert(id.clone(), o.clone());
        let fill = if rests {
            w.book.push(o);
            None
        } else {
            let (shares, cash) = (p.qty, p.px * p.qty);
            if p.side == Side::Buy {
                w.balance -= cash;
                *w.tokens.entry(p.symbol.clone()).or_default() += shares;
            }
            Some(FillInfo {
                making_amount: if p.side == Side::Buy { cash } else { shares },
                taking_amount: if p.side == Side::Buy { shares } else { cash },
                success: true,
                error_msg: None,
                transaction_hashes: vec![],
                trade_ids: vec![],
            })
        };
        if w.mode == Mode::TimeoutAccepted {
            return Err(OrderError::Timeout);
        }
        Ok(OrderAck {
            client_oid: p.client_oid.clone(),
            exchange_oid: id,
            status: if rests {
                OrderStatus::New
            } else {
                OrderStatus::Filled
            },
            ex_timestamp: 0,
            recv_timestamp: 0,
            fill,
        })
    }
    async fn place_batch(
        &self,
        os: &[PlaceOne],
    ) -> Result<Vec<Result<OrderAck, OrderError>>, OrderError> {
        let mut out = Vec::new();
        for p in os {
            out.push(self.place(p).await);
        }
        Ok(out)
    }
    async fn update(
        &self,
        _client_oid: &str,
        _exchange_oid: &str,
        _new_px: Option<f64>,
        _new_qty: Option<f64>,
    ) -> Result<OrderAck, OrderError> {
        unimplemented!()
    }
    async fn cancel(&self, exchange_oid: &str) -> Result<CancelOutcome, OrderError> {
        let mut w = self.w();
        if w.book.iter().any(|o| o.id == exchange_oid) {
            w.book.retain(|o| o.id != exchange_oid);
            if let Some(o) = w.history.get_mut(exchange_oid) {
                o.open = false;
            }
            Ok(CancelOutcome::one(exchange_oid))
        } else {
            Ok(CancelOutcome {
                canceled: vec![],
                not_canceled: vec![(exchange_oid.to_string(), "order can't be found".into())],
            })
        }
    }
    async fn cancel_all(&self) -> Result<CancelOutcome, OrderError> {
        let mut w = self.w();
        let ids: Vec<String> = w.book.drain(..).map(|o| o.id).collect();
        for id in &ids {
            if let Some(o) = w.history.get_mut(id) {
                o.open = false;
            }
        }
        Ok(CancelOutcome {
            canceled: ids,
            not_canceled: vec![],
        })
    }
    async fn cancel_market(&self, symbol: &str) -> Result<CancelOutcome, OrderError> {
        let mut w = self.w();
        let ids: Vec<String> = w
            .book
            .iter()
            .filter(|o| o.symbol == symbol)
            .map(|o| o.id.clone())
            .collect();
        w.book.retain(|o| o.symbol != symbol);
        Ok(CancelOutcome {
            canceled: ids,
            not_canceled: vec![],
        })
    }
    async fn get_order(&self, _exchange_oid: &str) -> Result<OrderStatus, OrderError> {
        Ok(OrderStatus::New)
    }
    async fn get_orders(&self) -> Result<Vec<OrderAck>, OrderError> {
        Ok(vec![])
    }
    async fn order_status(&self, _exchange_oid: &str) -> Result<OrderStatus, OrderError> {
        Ok(OrderStatus::New)
    }
    async fn heartbeat(&self) -> Result<HeartbeatAck, OrderError> {
        Ok(HeartbeatAck { next_due_ms: 5000 })
    }
}

#[async_trait]
impl AccountSource for Exchange {
    async fn open_orders(&self) -> Result<Vec<RemoteOrder>, String> {
        self.rounds.fetch_add(1, Ordering::Relaxed);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let w = self.w();
        if w.down {
            return Err("exchange unreachable".into());
        }
        Ok(w.book.clone())
    }
    async fn order(&self, id: &str) -> Result<Option<RemoteOrder>, String> {
        let w = self.w();
        if w.down {
            return Err("exchange unreachable".into());
        }
        Ok(w.history.get(id).cloned())
    }
    async fn collateral_balance(&self) -> Result<f64, String> {
        let w = self.w();
        if w.down {
            return Err("exchange unreachable".into());
        }
        Ok(w.balance)
    }
    async fn token_balance(&self, symbol: &str) -> Result<f64, String> {
        let w = self.w();
        if w.down {
            return Err("exchange unreachable".into());
        }
        Ok(w.tokens.get(symbol).copied().unwrap_or(0.0))
    }
    async fn held_positions(&self) -> Result<Vec<RemotePosition>, String> {
        let w = self.w();
        Ok(w.tokens
            .iter()
            .map(|(s, n)| RemotePosition {
                symbol: s.clone(),
                shares: *n,
                mark: None,
            })
            .collect())
    }
    async fn spend_since(&self, _since: i64) -> Result<f64, String> {
        Ok(self.w().spent_today)
    }
}

struct Rig {
    executor: Arc<Executor>,
    ex: Arc<Exchange>,
    dir: TempDir,
}

impl Rig {
    async fn sync(&self) {
        self.executor
            .pretrade()
            .sync()
            .sync_once(EX)
            .await
            .expect("reconcile round");
    }
    fn open(&self) -> u32 {
        self.executor.pretrade().open_orders(EX, None)
    }
    fn write_pretrade(&self, yaml: &str) {
        std::fs::write(self.dir.path().join("pretrade.yaml"), yaml).unwrap();
    }
}

/// An executor over a fresh exchange. `with_source` decides whether the
/// pre-trade module can read the account back.
async fn rig_with(pretrade_yaml: &str, with_source: bool, delay_ms: u64) -> Rig {
    let dir = tempdir().unwrap();
    let audit = Arc::new(
        AuditSink::open(dir.path().join("audit"), None, 1000)
            .await
            .unwrap(),
    );
    let ex = Arc::new(Exchange {
        w: Mutex::new(World {
            mode: Mode::Accept,
            book: vec![],
            history: HashMap::new(),
            balance: 100.0,
            tokens: HashMap::new(),
            spent_today: 0.0,
            down: false,
            seq: 0,
        }),
        places: AtomicU32::new(0),
        rounds: AtomicU32::new(0),
        delay: Duration::from_millis(delay_ms),
    });
    let mut clients: ClientMap = HashMap::new();
    clients.insert(EX, ex.clone() as Arc<dyn RestOrderClient>);
    let mut sources: SourceMap = HashMap::new();
    if with_source {
        sources.insert(EX, ex.clone());
    }
    std::fs::write(dir.path().join("pretrade.yaml"), pretrade_yaml).unwrap();
    let executor = Executor::new(ExecutorBuild {
        clients,
        audit,
        metrics: Arc::new(Metrics::new()),
        control: Arc::new(ControlState::default()),
        shutdown: Arc::new(ShutdownState::default()),
        redis: None,
        config_path: dir.path().join("config.yaml"),
        sources,
    });
    executor
        .load_pretrade_config()
        .expect("pretrade.yaml must load");
    Rig {
        executor: Arc::new(executor),
        ex,
        dir,
    }
}

async fn rig(pretrade_yaml: &str) -> Rig {
    rig_with(pretrade_yaml, true, 0).await
}

fn order(oid: &str, symbol: &str, px: f64, qty: f64, tif: Tif) -> PlaceOne {
    PlaceOne {
        client_oid: oid.into(),
        symbol: symbol.into(),
        side: Side::Buy,
        kind: OrderKind::Limit,
        px,
        qty,
        tif,
        market_version: None,
        tick_size: None,
    }
}

async fn send_to(
    executor: &Executor,
    exchange: ExchangeName,
    action: OrderAction,
) -> OrderResponse {
    let req = OrderRequest {
        req_id: 1,
        exchange,
        action,
    };
    executor
        .handle_request(&rmp_serde::to_vec_named(&req).unwrap())
        .await
}

async fn place(rig: &Rig, p: PlaceOne) -> Result<OrderResult, OrderError> {
    send_to(&rig.executor, EX, OrderAction::Place(p))
        .await
        .result
}

async fn gtc(rig: &Rig, oid: &str) -> Result<OrderResult, OrderError> {
    place(rig, order(oid, "T", 0.5, 10.0, Tif::Gtc)).await
}

fn oid_of(r: &Result<OrderResult, OrderError>) -> String {
    match r {
        Ok(OrderResult::Ack(a)) => a.exchange_oid.clone(),
        other => panic!("expected an ack, got {other:?}"),
    }
}

fn rule_of(r: &Result<OrderResult, OrderError>) -> String {
    match r {
        Err(OrderError::PretradeRejected { rule, .. }) => rule.clone(),
        other => panic!("expected PretradeRejected, got {other:?}"),
    }
}

fn detail_of(r: &Result<OrderResult, OrderError>) -> String {
    match r {
        Err(OrderError::PretradeRejected { detail, .. }) => detail.clone(),
        other => panic!("expected PretradeRejected, got {other:?}"),
    }
}

async fn cancel(rig: &Rig, oid: &str) -> u32 {
    let r = send_to(
        &rig.executor,
        EX,
        OrderAction::Cancel {
            exchange_oid: oid.into(),
        },
    )
    .await;
    match r.result {
        Ok(OrderResult::CancelCount { count }) => count,
        other => panic!("expected CancelCount, got {other:?}"),
    }
}

const CAP_2: &str = "
enabled: true
exchanges:
  polymarket:
    default: { max_open_orders: 2 }
";

/// `CAP_2` without the reconcile task: the module runs on its own
/// bookkeeping.
const CAP_2_LOCAL: &str = "
enabled: true
sync: { enabled: false }
exchanges:
  polymarket:
    default: { max_open_orders: 2 }
";

// ── switch ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn disabled_module_tracks_and_refuses_nothing() {
    let rig = rig("enabled: false\nexchanges: { polymarket: { default: { max_qty: 1 } } }").await;
    assert!(place(&rig, order("a", "T", 0.5, 1e6, Tif::Gtc))
        .await
        .is_ok());
    assert_eq!(rig.open(), 0);
}

/// Everything the audit log holds so far, as text.
fn audit_text(rig: &Rig) -> String {
    fn walk(dir: &std::path::Path, out: &mut String) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    let mut out = String::new();
    walk(&rig.dir.path().join("audit"), &mut out);
    out
}

#[tokio::test]
async fn observe_mode_sends_every_order_and_still_tracks_it() {
    let yaml = "
enabled: true
mode: observe
exchanges:
  polymarket:
    default: { max_open_orders: 1, max_qty: 10 }
";
    let rig = rig(yaml).await;
    rig.sync().await;
    // The second order breaks `max_open_orders`, the third `max_qty` too
    // (rule `qty_bounds`).
    assert!(gtc(&rig, "o1").await.is_ok());
    assert!(gtc(&rig, "o2").await.is_ok());
    assert!(place(&rig, order("o3", "T", 0.5, 50.0, Tif::Gtc))
        .await
        .is_ok());
    assert_eq!(rig.ex.places.load(Ordering::Relaxed), 3);
    // All three are tracked, and a round agrees with the exchange.
    assert_eq!(rig.open(), 3);
    rig.sync().await;
    assert_eq!(rig.open(), 3);
    assert_eq!(rig.ex.w().book.len(), 3);

    let mut audit = String::new();
    for _ in 0..50 {
        audit = audit_text(&rig);
        if audit.contains("qty_bounds") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(audit.contains("pretrade_would_reject"), "{audit}");
    assert!(audit.contains("max_open_orders"), "{audit}");
    assert!(audit.contains("qty_bounds"), "{audit}");
}

#[tokio::test]
async fn observe_mode_tracks_every_leg_of_a_batch() {
    let yaml = "
enabled: true
mode: observe
sync: { enabled: false }
exchanges:
  polymarket:
    default: { max_open_orders: 1 }
";
    let rig = rig_with(yaml, false, 0).await;
    let batch = OrderAction::PlaceBatch {
        orders: vec![
            order("b1", "T", 0.5, 10.0, Tif::Gtc),
            order("b2", "T", 0.5, 10.0, Tif::Gtc),
        ],
    };
    assert!(send_to(&rig.executor, EX, batch).await.result.is_ok());
    assert_eq!(rig.ex.places.load(Ordering::Relaxed), 2);
    assert_eq!(rig.open(), 2);
}

#[tokio::test]
async fn switching_back_to_enforce_refuses_again() {
    let observe = "
enabled: true
mode: observe
sync: { enabled: false }
exchanges:
  polymarket:
    default: { max_open_orders: 1 }
";
    let rig = rig_with(observe, false, 0).await;
    assert!(gtc(&rig, "o1").await.is_ok());
    assert!(gtc(&rig, "o2").await.is_ok());
    std::fs::write(
        rig.dir.path().join("pretrade.yaml"),
        observe.replace("mode: observe", "mode: enforce"),
    )
    .unwrap();
    rig.executor.load_pretrade_config().unwrap();
    assert_eq!(rule_of(&gtc(&rig, "o3").await), "max_open_orders");
    assert_eq!(rig.open(), 2);
}

#[tokio::test]
async fn an_enabled_file_must_list_every_traded_exchange() {
    // The rig trades on Polymarket only.
    let rig = rig("enabled: true\nexchanges: { polymarket: { default: { max_qty: 5 } } }").await;

    // Dropping the exchange would let it trade with no limits: refused,
    // and the previous limits stay.
    rig.write_pretrade("enabled: true\nexchanges: { kalshi: {} }");
    let err = rig.executor.load_pretrade_config().unwrap_err();
    assert!(err.contains("no entry for polymarket"), "{err}");
    assert_eq!(
        rule_of(&place(&rig, order("a", "T", 0.5, 6.0, Tif::Ioc)).await),
        "qty_bounds"
    );

    // An entry without limits says the same thing on purpose.
    rig.write_pretrade("enabled: true\nexchanges: { polymarket: {} }");
    rig.executor.load_pretrade_config().unwrap();
    assert!(place(&rig, order("b", "T", 0.5, 6.0, Tif::Ioc))
        .await
        .is_ok());

    // A disabled file checks nothing, so it has nothing to cover.
    rig.write_pretrade("enabled: false");
    rig.executor.load_pretrade_config().unwrap();
}

#[tokio::test]
async fn a_reload_that_does_not_load_keeps_the_previous_limits() {
    let rig = rig("enabled: true\nexchanges: { polymarket: { default: { max_qty: 5 } } }").await;
    assert_eq!(
        rule_of(&place(&rig, order("a", "T", 0.5, 6.0, Tif::Ioc)).await),
        "qty_bounds"
    );

    // A misspelt key would silently lift the limit if it were accepted.
    rig.write_pretrade("enabled: true\nexchanges: { polymarket: { default: { max_qtty: 5 } } }");
    let err = rig.executor.load_pretrade_config().unwrap_err();
    assert!(err.contains("unknown field"), "{err}");
    assert_eq!(
        rule_of(&place(&rig, order("b", "T", 0.5, 6.0, Tif::Ioc)).await),
        "qty_bounds"
    );

    // A valid file replaces the limits without losing state.
    rig.write_pretrade("enabled: true\nexchanges: { polymarket: { default: { max_qty: 50 } } }");
    rig.executor.load_pretrade_config().unwrap();
    assert!(place(&rig, order("c", "T", 0.5, 6.0, Tif::Ioc))
        .await
        .is_ok());
}

// ── local statekeeping ───────────────────────────────────────────────────

#[tokio::test]
async fn concurrent_orders_cannot_pass_a_cap_together() {
    let yaml = "
enabled: true
sync: { enabled: false }
exchanges:
  polymarket:
    default: { max_open_orders: 1 }
";
    // Each place takes 50 ms at the exchange, so all ten are in flight at once.
    let rig = rig_with(yaml, false, 50).await;
    let mut tasks = Vec::new();
    for i in 0..10 {
        let executor = rig.executor.clone();
        tasks.push(tokio::spawn(async move {
            let p = order(&format!("c{i}"), "T", 0.5, 10.0, Tif::Gtc);
            send_to(&executor, EX, OrderAction::Place(p)).await.result
        }));
    }
    let mut ok = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => ok += 1,
            r => assert_eq!(rule_of(&r), "max_open_orders"),
        }
    }
    assert_eq!(ok, 1);
    assert_eq!(rig.ex.places.load(Ordering::Relaxed), 1);
    assert_eq!(rig.open(), 1);
}

#[tokio::test]
async fn a_single_cancel_releases_exactly_that_order() {
    let rig = rig_with(CAP_2_LOCAL, false, 0).await;
    let a = oid_of(&gtc(&rig, "a").await);
    gtc(&rig, "b").await.unwrap();
    assert_eq!(rule_of(&gtc(&rig, "c").await), "max_open_orders");

    assert_eq!(cancel(&rig, &a).await, 1);
    assert_eq!(rig.open(), 1);
    assert!(gtc(&rig, "c").await.is_ok());
}

#[tokio::test]
async fn cancelling_an_order_that_is_not_there_reports_zero_and_changes_nothing() {
    let rig = rig_with(CAP_2_LOCAL, false, 0).await;
    gtc(&rig, "a").await.unwrap();
    assert_eq!(cancel(&rig, "0xnope").await, 0);
    assert_eq!(rig.open(), 1);
}

#[tokio::test]
async fn an_exchange_rejection_releases_the_reservation() {
    let rig = rig_with(CAP_2_LOCAL, false, 0).await;
    rig.ex.set(Mode::Refuse);
    for i in 0..5 {
        assert!(matches!(
            gtc(&rig, &format!("r{i}")).await,
            Err(OrderError::ExchangeRejected { .. })
        ));
    }
    assert_eq!(rig.open(), 0);
    rig.ex.set(Mode::Accept);
    assert!(gtc(&rig, "ok").await.is_ok());
}

#[tokio::test]
async fn a_failing_batch_leg_releases_the_legs_before_it() {
    let yaml = "
enabled: true
sync: { enabled: false }
exchanges:
  polymarket:
    default: { max_open_orders: 1 }
";
    let rig = rig_with(yaml, false, 0).await;
    let batch = OrderAction::PlaceBatch {
        orders: vec![
            order("b1", "T", 0.5, 10.0, Tif::Gtc),
            order("b2", "T", 0.5, 10.0, Tif::Gtc),
        ],
    };
    let r = send_to(&rig.executor, EX, batch).await.result;
    assert_eq!(rule_of(&r), "max_open_orders");
    assert_eq!(rig.ex.places.load(Ordering::Relaxed), 0);
    assert_eq!(rig.open(), 0);
    assert!(gtc(&rig, "single").await.is_ok());
}

// ── reconcile ───────────────────────────────────────────────────────────

#[tokio::test]
async fn an_order_filled_by_someone_else_is_released_by_the_next_round() {
    let yaml = "
enabled: true
sync: { sync_before_reject: false }
exchanges:
  polymarket:
    account: { max_daily_spend: 1000 }
    default: { max_open_orders: 2 }
";
    let rig = rig(yaml).await;
    rig.sync().await;
    let a = oid_of(&gtc(&rig, "a").await);
    gtc(&rig, "b").await.unwrap();
    assert_eq!(rule_of(&gtc(&rig, "c").await), "max_open_orders");

    // The whole of `a` (10 shares at 0.5) fills against another trader.
    rig.ex.remove(&a, 10.0);
    assert_eq!(rule_of(&gtc(&rig, "c").await), "max_open_orders");
    // Let the snapshot be newer than the ack.
    tokio::time::sleep(Duration::from_millis(20)).await;
    rig.sync().await;
    assert_eq!(rig.open(), 1);
    assert!(gtc(&rig, "c").await.is_ok());
    // The fill the executor never saw still reached the spend counter.
    assert!((rig.executor.pretrade().spent_today(EX) - 5.0).abs() < 1e-9);
}

#[tokio::test]
async fn an_order_placed_elsewhere_counts_after_the_next_round() {
    let rig = rig(CAP_2).await;
    rig.sync().await;
    gtc(&rig, "a").await.unwrap();
    rig.ex.foreign("0xforeign", "T", 0.4, 5.0);
    assert_eq!(rig.open(), 1);
    rig.sync().await;
    assert_eq!(rig.open(), 2);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(rule_of(&gtc(&rig, "b").await), "max_open_orders");
}

#[tokio::test]
async fn a_stateful_refusal_reconciles_once_before_it_stands() {
    let rig = rig(CAP_2).await;
    rig.sync().await;
    let a = oid_of(&gtc(&rig, "a").await);
    gtc(&rig, "b").await.unwrap();
    // `a` is cancelled behind the executor's back.
    rig.ex.remove(&a, 0.0);
    // The last snapshot is over a second old, so the refusal triggers a
    // fresh one, which shows the free slot.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(gtc(&rig, "c").await.is_ok());
    assert_eq!(rig.open(), 2);
}

#[tokio::test]
async fn orders_refused_together_share_one_reconcile_round() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    default: { max_open_orders: 1 }
";
    // Every exchange call takes 50 ms, so the refusals overlap.
    let rig = rig_with(yaml, true, 50).await;
    rig.sync().await;
    gtc(&rig, "held").await.unwrap();
    // Old enough that a refusal reconciles before it stands.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let before = rig.ex.rounds.load(Ordering::Relaxed);

    let mut tasks = Vec::new();
    for i in 0..8 {
        let executor = rig.executor.clone();
        tasks.push(tokio::spawn(async move {
            let p = order(&format!("r{i}"), "T", 0.5, 10.0, Tif::Gtc);
            send_to(&executor, EX, OrderAction::Place(p)).await.result
        }));
    }
    for t in tasks {
        assert_eq!(rule_of(&t.await.unwrap()), "max_open_orders");
    }
    // One round for the orders refused before it started, at most one more
    // for those refused while it was in flight; never one per order.
    let rounds = rig.ex.rounds.load(Ordering::Relaxed) - before;
    assert!((1..=2).contains(&rounds), "{rounds} rounds for 8 refusals");
    assert_eq!(rig.open(), 1);
}

#[tokio::test]
async fn restart_rebuilds_the_open_orders_from_the_exchange() {
    let rig = rig(CAP_2).await;
    // Two orders are already resting when the executor starts.
    rig.ex.foreign("0xold1", "T", 0.5, 10.0);
    rig.ex.foreign("0xold2", "T", 0.5, 10.0);
    // No snapshot yet: the first order triggers one, which finds both.
    assert_eq!(rule_of(&gtc(&rig, "a").await), "max_open_orders");
    assert_eq!(rig.open(), 2);
}

#[tokio::test]
async fn a_timed_out_order_that_was_accepted_is_found_and_keeps_its_slot() {
    let rig = rig(CAP_2).await;
    rig.sync().await;
    rig.ex.set(Mode::TimeoutAccepted);
    assert!(matches!(
        gtc(&rig, "lost-answer").await,
        Err(OrderError::Timeout)
    ));
    rig.ex.set(Mode::Accept);
    let pt = rig.executor.pretrade();
    assert_eq!(pt.order_state(EX, "lost-answer"), Some(OrderState::Unknown));
    assert_eq!(rig.open(), 1);

    rig.sync().await;
    assert_eq!(pt.order_state(EX, "lost-answer"), Some(OrderState::Live));
    assert_eq!(rig.open(), 1);
}

#[tokio::test]
async fn a_timed_out_order_that_never_arrived_is_released_after_the_grace_period() {
    let yaml = "
enabled: true
sync: { unknown_grace_secs: 1, sync_before_reject: false }
exchanges:
  polymarket:
    default: { max_open_orders: 1 }
";
    let rig = rig(yaml).await;
    rig.sync().await;
    rig.ex.set(Mode::TimeoutLost);
    assert!(matches!(gtc(&rig, "lost").await, Err(OrderError::Timeout)));
    rig.ex.set(Mode::Accept);
    // It may be on the book, so it holds the only slot.
    assert_eq!(rule_of(&gtc(&rig, "next").await), "max_open_orders");
    // A snapshot taken straight away proves nothing yet.
    rig.sync().await;
    assert_eq!(rig.open(), 1);
    // One taken after the grace period does.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    rig.sync().await;
    assert_eq!(rig.open(), 0);
    assert!(gtc(&rig, "next").await.is_ok());
}

#[tokio::test]
async fn orders_sent_while_a_round_is_in_flight_survive_it() {
    let rig = rig(CAP_2).await;
    rig.sync().await;
    // Interleave placements with reconcile rounds; every order must still
    // be tracked at the end and none may be counted twice.
    let executor = rig.executor.clone();
    let syncer = tokio::spawn(async move {
        for _ in 0..40 {
            let _ = executor.pretrade().sync().sync_once(EX).await;
            tokio::task::yield_now().await;
        }
    });
    gtc(&rig, "a").await.unwrap();
    tokio::task::yield_now().await;
    gtc(&rig, "b").await.unwrap();
    syncer.await.unwrap();
    rig.sync().await;
    assert_eq!(rig.open(), 2);
    assert_eq!(rig.ex.w().book.len(), 2);
}

// ── stale exchange state ────────────────────────────────────────────────

const TIGHT_SYNC: &str = "
enabled: true
sync: { interval_secs: 1, max_staleness_secs: 1, on_stale: POLICY }
exchanges:
  polymarket:
    default: { max_open_orders: 5 }
";

#[tokio::test]
async fn stale_state_refuses_orders_but_not_cancels_and_recovers() {
    let rig = rig(&TIGHT_SYNC.replace("POLICY", "reject")).await;
    rig.sync().await;
    let a = oid_of(&gtc(&rig, "a").await);

    rig.ex.w().down = true;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let r = gtc(&rig, "b").await;
    assert_eq!(rule_of(&r), "sync_stale");
    // Cancels never depend on the module.
    assert_eq!(cancel(&rig, &a).await, 1);

    rig.ex.w().down = false;
    // The refusal itself triggers the reconcile that clears it.
    assert!(gtc(&rig, "c").await.is_ok());
}

#[tokio::test]
async fn stale_state_is_tolerated_when_the_policy_says_so() {
    let rig = rig(&TIGHT_SYNC.replace("POLICY", "allow")).await;
    rig.ex.w().down = true;
    assert!(gtc(&rig, "a").await.is_ok());
}

#[tokio::test]
async fn rules_that_need_no_exchange_state_work_while_it_is_stale() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    default: { max_qty: 20 }
";
    let rig = rig(yaml).await;
    rig.ex.w().down = true;
    assert!(gtc(&rig, "a").await.is_ok());
    assert_eq!(
        rule_of(&place(&rig, order("b", "T", 0.5, 21.0, Tif::Gtc)).await),
        "qty_bounds"
    );
}

// ── balance, position, spend ────────────────────────────────────────────

#[tokio::test]
async fn free_balance_counts_what_open_buys_can_still_spend() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    account: { min_free_balance: 90 }
";
    let rig = rig(yaml).await;
    // Balance 100: an order of 10.5 would leave 89.5.
    let r = place(&rig, order("big", "T", 0.5, 21.0, Tif::Gtc)).await;
    assert_eq!(rule_of(&r), "min_free_balance");
    assert!(
        detail_of(&r).contains("available 100.0000"),
        "{}",
        detail_of(&r)
    );
    // 6 fits (leaves 94) and stays committed while it rests ...
    assert!(place(&rig, order("a", "T", 0.5, 12.0, Tif::Gtc))
        .await
        .is_ok());
    assert!((rig.executor.pretrade().available_balance(EX).unwrap() - 94.0).abs() < 1e-9);
    // ... so the exchange's unchanged balance does not hide it.
    let r = place(&rig, order("b", "T", 0.5, 10.0, Tif::Gtc)).await;
    assert_eq!(rule_of(&r), "min_free_balance");
    assert!(place(&rig, order("c", "T", 0.5, 8.0, Tif::Gtc))
        .await
        .is_ok());
}

#[tokio::test]
async fn a_fill_lowers_the_free_balance_before_the_exchange_reports_it() {
    let yaml = "
enabled: true
sync: { sync_before_reject: false }
exchanges:
  polymarket:
    account: { min_free_balance: 90 }
";
    let rig = rig(yaml).await;
    rig.sync().await;
    // An IOC BUY spends 6 at once. Freeze the exchange's reported balance
    // at its old value, as it is for about a second after a real fill.
    assert!(place(&rig, order("a", "T", 0.5, 12.0, Tif::Ioc))
        .await
        .is_ok());
    rig.ex.w().balance = 100.0;
    rig.sync().await;
    assert!((rig.executor.pretrade().available_balance(EX).unwrap() - 94.0).abs() < 1e-9);
    let r = place(&rig, order("b", "T", 0.5, 10.0, Tif::Ioc)).await;
    assert_eq!(rule_of(&r), "min_free_balance");
}

#[tokio::test]
async fn balance_rule_without_an_account_source_refuses() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    account: { min_free_balance: 1 }
";
    let rig = rig_with(yaml, false, 0).await;
    let r = gtc(&rig, "a").await;
    assert_eq!(rule_of(&r), "min_free_balance");
    assert!(detail_of(&r).contains("not known"));
}

#[tokio::test]
async fn position_cap_counts_holdings_open_buys_and_fresh_fills() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    default: { max_position: 20 }
";
    let rig = rig(yaml).await;
    rig.ex.w().tokens.insert("T".into(), 8.0);
    // Held 8: a resting BUY of 7 fits and is counted from then on.
    assert!(place(&rig, order("a", "T", 0.5, 7.0, Tif::Gtc))
        .await
        .is_ok());
    assert!((rig.executor.pretrade().position(EX, "T") - 15.0).abs() < 1e-9);
    assert_eq!(
        rule_of(&place(&rig, order("b", "T", 0.5, 6.0, Tif::Gtc)).await),
        "max_position"
    );
    // An IOC BUY of 5 fills at once: 8 + 5 held, 7 still open.
    assert!(place(&rig, order("c", "T", 0.5, 5.0, Tif::Ioc))
        .await
        .is_ok());
    assert!((rig.executor.pretrade().position(EX, "T") - 20.0).abs() < 1e-9);
    assert_eq!(
        rule_of(&place(&rig, order("d", "T", 0.5, 1.0, Tif::Ioc)).await),
        "max_position"
    );
    // Another token is unaffected, and a SELL is never held back.
    assert!(place(&rig, order("e", "U", 0.5, 20.0, Tif::Gtc))
        .await
        .is_ok());
    let mut sell = order("f", "T", 0.5, 13.0, Tif::Gtc);
    sell.side = Side::Sell;
    assert!(place(&rig, sell).await.is_ok());
}

#[tokio::test]
async fn daily_spend_starts_from_what_the_exchange_reports_and_adds_fills() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    account: { max_daily_spend: 10 }
";
    let rig = rig(yaml).await;
    rig.ex.w().spent_today = 7.0;
    // 7 already spent today: 3.5 more does not fit, 2 does.
    assert_eq!(
        rule_of(&place(&rig, order("a", "T", 0.5, 7.0, Tif::Ioc)).await),
        "max_daily_spend"
    );
    assert!(place(&rig, order("b", "T", 0.5, 4.0, Tif::Ioc))
        .await
        .is_ok());
    assert!((rig.executor.pretrade().spent_today(EX) - 9.0).abs() < 1e-9);
    assert_eq!(
        rule_of(&place(&rig, order("c", "T", 0.5, 3.0, Tif::Ioc)).await),
        "max_daily_spend"
    );
    // A resting BUY counts for what it can still spend.
    assert!(place(&rig, order("d", "T", 0.5, 2.0, Tif::Gtc))
        .await
        .is_ok());
    assert_eq!(
        rule_of(&place(&rig, order("e", "T", 0.5, 1.0, Tif::Gtc)).await),
        "max_daily_spend"
    );
}

#[tokio::test]
async fn account_wide_caps_span_symbols() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    account: { max_open_orders: 2, max_open_notional: 12 }
";
    let rig = rig(yaml).await;
    assert!(place(&rig, order("a", "T", 0.5, 10.0, Tif::Gtc))
        .await
        .is_ok());
    let r = place(&rig, order("b", "U", 0.5, 16.0, Tif::Gtc)).await;
    assert_eq!(rule_of(&r), "account_max_open_notional");
    assert!(place(&rig, order("c", "U", 0.5, 10.0, Tif::Gtc))
        .await
        .is_ok());
    let r = place(&rig, order("d", "V", 0.1, 1.0, Tif::Gtc)).await;
    assert_eq!(rule_of(&r), "account_max_open_orders");
}

#[tokio::test]
async fn a_spend_limit_added_by_reload_counts_today_from_its_first_order() {
    let rig =
        rig("enabled: true\nexchanges: { polymarket: { default: { max_open_orders: 5 } } }").await;
    rig.sync().await;
    rig.ex.w().spent_today = 9.5;
    // The limit arrives by hot reload, right after a snapshot that had no
    // reason to read today's spend.
    rig.write_pretrade(
        "enabled: true\nexchanges: { polymarket: { account: { max_daily_spend: 10 } } }",
    );
    rig.executor.load_pretrade_config().unwrap();
    let r = place(&rig, order("a", "T", 0.5, 2.0, Tif::Ioc)).await;
    assert_eq!(rule_of(&r), "max_daily_spend");
    assert!(
        detail_of(&r).contains("spent today 9.5000"),
        "{}",
        detail_of(&r)
    );
    assert!(place(&rig, order("b", "T", 0.5, 1.0, Tif::Ioc))
        .await
        .is_ok());
}

// ── user-channel events ─────────────────────────────────────────────────

fn event(oid: &str, filled: f64, status: OrderStatus) -> OrderEvent {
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

/// `CAP_2` with rounds too far apart to help, and no reconcile on refusal:
/// only an event can free a slot within the test.
const CAP_2_EVENTS_ONLY: &str = "
enabled: true
sync: { interval_secs: 600, max_staleness_secs: 600, sync_before_reject: false }
exchanges:
  polymarket:
    account: { max_daily_spend: 1000 }
    default: { max_open_orders: 2 }
";

#[tokio::test]
async fn an_event_frees_a_slot_without_waiting_for_a_round() {
    let rig = rig(CAP_2_EVENTS_ONLY).await;
    rig.sync().await;
    let a = oid_of(&gtc(&rig, "a").await);
    let b = oid_of(&gtc(&rig, "b").await);
    assert_eq!(rule_of(&gtc(&rig, "c").await), "max_open_orders");
    let pt = rig.executor.pretrade();
    let events = rig.executor.pretrade().sync();

    // `a` is cancelled elsewhere; `b` fills in full against another trader.
    assert_eq!(
        events.on_order_event(EX, &event(&a, 0.0, OrderStatus::Canceled)),
        Effect::Finished
    );
    assert_eq!(rig.open(), 1);
    assert_eq!(
        events.on_order_event(EX, &event(&b, 4.0, OrderStatus::PartiallyFilled)),
        Effect::Filled
    );
    assert_eq!(
        events.on_order_event(EX, &event(&b, 10.0, OrderStatus::Filled)),
        Effect::Finished
    );
    assert_eq!(rig.open(), 0);
    assert!((pt.spent_today(EX) - 5.0).abs() < 1e-9);
    assert!((pt.position(EX, "T") - 10.0).abs() < 1e-9);
    assert!(gtc(&rig, "c").await.is_ok());
}

#[tokio::test]
async fn events_are_ignored_where_nothing_reconciles_them() {
    // No account source: a wrong event could never be corrected.
    let rig = rig_with(CAP_2_LOCAL, false, 0).await;
    let a = oid_of(&gtc(&rig, "a").await);
    let pt = rig.executor.pretrade().sync();
    assert_eq!(
        pt.on_order_event(EX, &event(&a, 0.0, OrderStatus::Canceled)),
        Effect::Ignored
    );
    assert_eq!(rig.open(), 1);
}

#[tokio::test]
async fn an_event_for_an_order_placed_elsewhere_waits_for_the_round() {
    let rig = rig(CAP_2).await;
    rig.sync().await;
    rig.ex.foreign("0xforeign", "T", 0.5, 10.0);
    let pt = rig.executor.pretrade().sync();
    assert_eq!(
        pt.on_order_event(EX, &event("0xforeign", 0.0, OrderStatus::New)),
        Effect::Ignored
    );
    assert_eq!(rig.open(), 0);
    rig.sync().await;
    assert_eq!(rig.open(), 1);
    // Once tracked, events about it apply.
    assert_eq!(
        pt.on_order_event(EX, &event("0xforeign", 0.0, OrderStatus::Canceled)),
        Effect::Finished
    );
    assert_eq!(rig.open(), 0);
}
