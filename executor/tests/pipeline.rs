//! `Executor::handle_request` safety pipeline, against an in-memory stub
//! exchange: kill switch, idempotency, pre-trade limits, open-order
//! counting and the audit trail. No network, no Redis.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use executor::control::{ControlState, ShutdownState};
use executor::gateway::ClientMap;
use executor::ops::{AuditSink, Metrics};
use executor::rest::{CancelOutcome, RestOrderClient};
use executor::{Executor, ExecutorBuild};
use protocol::orders::{
    HeartbeatAck, OrderAck, OrderAction, OrderError, OrderKind, OrderRequest, OrderResponse,
    OrderResult, OrderStatus, PlaceOne, Side, Tif,
};
use protocol::ExchangeName;
use tempfile::{tempdir, TempDir};

const EX: ExchangeName = ExchangeName::Polymarket;

/// Stub exchange. `next` is what the next `place` call returns; `None`
/// means "accept, status New".
struct Stub {
    places: AtomicU32,
    next: Mutex<Option<Result<OrderStatus, OrderError>>>,
    /// Exchange ids of accepted orders still "on the book".
    resting: Mutex<Vec<String>>,
}

impl Stub {
    fn answer(&self, r: Result<OrderStatus, OrderError>) {
        *self.next.lock().unwrap() = Some(r);
    }
    fn places(&self) -> u32 {
        self.places.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl RestOrderClient for Stub {
    async fn place(&self, p: &PlaceOne) -> Result<OrderAck, OrderError> {
        self.places.fetch_add(1, Ordering::Relaxed);
        let status = self
            .next
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Ok(OrderStatus::New))?;
        if status == OrderStatus::New && matches!(p.tif, Tif::Gtc | Tif::Gtd) {
            self.resting
                .lock()
                .unwrap()
                .push(format!("ex-{}", p.client_oid));
        }
        Ok(OrderAck {
            client_oid: p.client_oid.clone(),
            exchange_oid: format!("ex-{}", p.client_oid),
            status,
            ex_timestamp: 0,
            recv_timestamp: 0,
            fill: None,
        })
    }
    async fn place_batch(
        &self,
        _os: &[PlaceOne],
    ) -> Result<Vec<Result<OrderAck, OrderError>>, OrderError> {
        Ok(vec![])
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
        self.resting.lock().unwrap().retain(|o| o != exchange_oid);
        Ok(CancelOutcome::one(exchange_oid))
    }
    async fn cancel_all(&self) -> Result<CancelOutcome, OrderError> {
        self.cancel_market("").await
    }
    async fn cancel_market(&self, _symbol: &str) -> Result<CancelOutcome, OrderError> {
        Ok(CancelOutcome {
            canceled: std::mem::take(&mut *self.resting.lock().unwrap()),
            not_canceled: Vec::new(),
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

struct Rig {
    executor: Executor,
    stub: Arc<Stub>,
    control: Arc<ControlState>,
    dir: TempDir,
}

/// Build an executor whose pretrade file is `pretrade_yaml` (or absent → disabled).
async fn rig(pretrade_yaml: Option<&str>) -> Rig {
    let dir = tempdir().unwrap();
    let audit_dir = dir.path().join("audit");
    let audit = Arc::new(AuditSink::open(audit_dir, None, 1000).await.unwrap());
    let stub = Arc::new(Stub {
        places: AtomicU32::new(0),
        next: Mutex::new(None),
        resting: Mutex::new(Vec::new()),
    });
    let mut clients: ClientMap = HashMap::new();
    clients.insert(EX, stub.clone() as Arc<dyn RestOrderClient>);
    let control = Arc::new(ControlState::default());
    if let Some(y) = pretrade_yaml {
        std::fs::write(dir.path().join("pretrade.yaml"), y).unwrap();
    }
    let executor = Executor::new(ExecutorBuild {
        clients,
        audit,
        metrics: Arc::new(Metrics::new()),
        control: control.clone(),
        shutdown: Arc::new(ShutdownState::default()),
        redis: None,
        config_path: dir.path().join("config.yaml"),
        sources: HashMap::new(),
    });
    executor
        .load_pretrade_config()
        .expect("pretrade.yaml in a test must load");
    Rig {
        executor,
        stub,
        control,
        dir,
    }
}

fn place_one(oid: &str, qty: f64, tif: Tif) -> PlaceOne {
    PlaceOne {
        client_oid: oid.into(),
        symbol: "TOK".into(),
        side: Side::Buy,
        kind: OrderKind::Limit,
        px: 0.5,
        qty,
        tif,
        market_version: None,
        tick_size: None,
    }
}

async fn send(rig: &Rig, action: OrderAction) -> OrderResponse {
    let req = OrderRequest {
        req_id: 7,
        exchange: EX,
        action,
    };
    rig.executor
        .handle_request(&rmp_serde::to_vec_named(&req).unwrap())
        .await
}

async fn place(rig: &Rig, oid: &str, qty: f64, tif: Tif) -> OrderResponse {
    send(rig, OrderAction::Place(place_one(oid, qty, tif))).await
}

fn rejected(code: &str) -> OrderError {
    OrderError::ExchangeRejected {
        code: Some(code.into()),
        message: "no".into(),
    }
}

/// The colleague's live limits: 5-share orders, $5 notional, 10 per minute.
const LIVE_LIMITS: &str = "
enabled: true
exchanges:
  polymarket:
    default:
      min_qty: 5
      max_qty: 5
      max_notional: 5
      max_orders_per_min: 10
";

#[tokio::test]
async fn kill_switch_blocks_places_but_not_cancels() {
    let rig = rig(None).await;
    rig.control.kill_switch.store(true, Ordering::Relaxed);

    let r = place(&rig, "a", 5.0, Tif::Gtc).await;
    assert_eq!(r.result, Err(OrderError::KillSwitch));
    assert_eq!(
        rig.stub.places(),
        0,
        "blocked order must not reach the exchange"
    );

    let c = send(
        &rig,
        OrderAction::Cancel {
            exchange_oid: "ex-1".into(),
        },
    )
    .await;
    assert!(c.result.is_ok(), "cancels pass the kill switch: {c:?}");

    // Released: the same client_oid is sent, not answered from cache.
    rig.control.kill_switch.store(false, Ordering::Relaxed);
    assert!(place(&rig, "a", 5.0, Tif::Gtc).await.result.is_ok());
    assert_eq!(rig.stub.places(), 1);
}

#[tokio::test]
async fn pause_and_per_exchange_kill_block_too() {
    let rig = rig(None).await;
    rig.control.paused.store(true, Ordering::Relaxed);
    assert_eq!(
        place(&rig, "a", 5.0, Tif::Gtc).await.result,
        Err(OrderError::KillSwitch)
    );
    rig.control.paused.store(false, Ordering::Relaxed);
    rig.control.per_exchange_kill.insert(EX, true);
    assert_eq!(
        place(&rig, "b", 5.0, Tif::Gtc).await.result,
        Err(OrderError::KillSwitch)
    );
    assert_eq!(rig.stub.places(), 0);
}

#[tokio::test]
async fn accepted_order_is_not_sent_twice() {
    let rig = rig(None).await;
    let first = place(&rig, "dup", 5.0, Tif::Gtc).await;
    let second = place(&rig, "dup", 5.0, Tif::Gtc).await;
    assert!(first.result.is_ok());
    assert_eq!(first.result, second.result, "replayed from cache");
    assert_eq!(rig.stub.places(), 1);
}

#[tokio::test]
async fn uncertain_failure_is_not_resent() {
    // Network errors, timeouts and exchange 5xx may mean the order landed.
    for err in [
        OrderError::Network {
            message: "reset".into(),
        },
        OrderError::Timeout,
        rejected("503"),
    ] {
        let rig = rig(None).await;
        rig.stub.answer(Err(err.clone()));
        assert_eq!(
            place(&rig, "x", 5.0, Tif::Gtc).await.result,
            Err(err.clone())
        );
        rig.stub.answer(Ok(OrderStatus::New));
        assert_eq!(
            place(&rig, "x", 5.0, Tif::Gtc).await.result,
            Err(err),
            "retry must be answered from cache"
        );
        assert_eq!(rig.stub.places(), 1);
    }
}

#[tokio::test]
async fn definitive_rejection_can_be_retried_with_the_same_client_oid() {
    let rig = rig(None).await;
    rig.stub.answer(Err(rejected("400")));
    assert!(place(&rig, "x", 5.0, Tif::Gtc).await.result.is_err());
    rig.stub.answer(Ok(OrderStatus::New));
    assert!(
        place(&rig, "x", 5.0, Tif::Gtc).await.result.is_ok(),
        "a 4xx rejection proves the order is not on the book"
    );
    assert_eq!(rig.stub.places(), 2);
    // Now that it was accepted, a further retry is replayed.
    assert!(place(&rig, "x", 5.0, Tif::Gtc).await.result.is_ok());
    assert_eq!(rig.stub.places(), 2);
}

#[tokio::test]
async fn disabled_pretrade_file_changes_nothing() {
    let rig = rig(Some("enabled: false\nexchanges: {}\n")).await;
    assert!(place(&rig, "big", 1_000_000.0, Tif::Gtc)
        .await
        .result
        .is_ok());
}

#[tokio::test]
async fn live_limits_reject_wrong_size_and_bursts() {
    let rig = rig(Some(LIVE_LIMITS)).await;

    for (oid, qty) in [("small", 4.0), ("large", 6.0)] {
        match place(&rig, oid, qty, Tif::Ioc).await.result {
            Err(OrderError::PretradeRejected { .. }) => {}
            other => panic!("{oid}: expected PretradeRejected, got {other:?}"),
        }
    }
    assert_eq!(rig.stub.places(), 0);

    // A pretrade rejection is definitive: fixing the size and reusing the id works.
    assert!(place(&rig, "small", 5.0, Tif::Ioc).await.result.is_ok());

    // Orders refused for their own shape do not count toward the rate; the
    // window holds the one accepted order, so 9 more fit and the next does not.
    for i in 0..9 {
        let r = place(&rig, &format!("ok-{i}"), 5.0, Tif::Ioc).await;
        assert!(r.result.is_ok(), "order {i}: {r:?}");
    }
    match place(&rig, "eleventh", 5.0, Tif::Ioc).await.result {
        // `max_orders_per_min` is enforced by the rule named `rate_limit`.
        Err(OrderError::PretradeRejected { rule, .. }) => assert_eq!(rule, "rate_limit"),
        other => panic!("expected rate_limit, got {other:?}"),
    }
}

#[tokio::test]
async fn ioc_and_filled_orders_do_not_consume_max_open_orders() {
    let yaml = "
enabled: true
exchanges:
  polymarket:
    default:
      max_open_orders: 2
";
    let rig = rig(Some(yaml)).await;

    // Far more IOC/FOK orders than the cap: none rests, none is counted.
    for i in 0..6 {
        let tif = if i % 2 == 0 { Tif::Ioc } else { Tif::Fok };
        let r = place(&rig, &format!("ioc-{i}"), 5.0, tif).await;
        assert!(r.result.is_ok(), "ioc {i}: {r:?}");
    }
    // A GTC order that fills outright does not rest either.
    rig.stub.answer(Ok(OrderStatus::Filled));
    assert!(place(&rig, "filled", 5.0, Tif::Gtc).await.result.is_ok());

    // Resting GTC orders are counted, and the cap still works.
    rig.stub.answer(Ok(OrderStatus::New));
    assert!(place(&rig, "rest-1", 5.0, Tif::Gtc).await.result.is_ok());
    assert!(place(&rig, "rest-2", 5.0, Tif::Gtc).await.result.is_ok());
    match place(&rig, "rest-3", 5.0, Tif::Gtc).await.result {
        Err(OrderError::PretradeRejected { rule, .. }) => assert_eq!(rule, "max_open_orders"),
        other => panic!("expected max_open_orders, got {other:?}"),
    }

    // Cancel-market releases exactly the orders the exchange cancelled.
    let c = send(
        &rig,
        OrderAction::CancelMarket {
            symbol: "TOK".into(),
        },
    )
    .await;
    assert!(matches!(
        c.result,
        Ok(OrderResult::CancelCount { count: 2 })
    ));
    assert!(place(&rig, "rest-4", 5.0, Tif::Gtc).await.result.is_ok());
}

fn audit_bytes(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len() as usize)
                .sum()
        })
        .unwrap_or(0)
}

#[tokio::test]
async fn every_request_leaves_an_audit_trail() {
    let rig = rig(None).await;
    let audit_dir = rig.dir.path().join("audit");
    place(&rig, "a", 5.0, Tif::Gtc).await;
    rig.control.kill_switch.store(true, Ordering::Relaxed);
    place(&rig, "b", 5.0, Tif::Gtc).await;
    rig.executor.audit().flush().await;
    assert!(
        audit_bytes(&audit_dir) > 0,
        "audit directory {audit_dir:?} is empty"
    );
}
