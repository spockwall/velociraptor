//! Prometheus metrics + axum `/metrics` endpoint on `:5558`.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{response::IntoResponse, routing::get, Router};
use prometheus::{
    Encoder, GaugeVec, Histogram, HistogramOpts, IntCounterVec, IntGauge, IntGaugeVec, Opts,
    Registry, TextEncoder,
};
use tracing::info;

pub struct Metrics {
    pub registry: Registry,
    pub requests_total: IntCounterVec,
    pub request_latency_seconds: Histogram,
    pub inflight: IntGaugeVec,
    pub kill_switch: IntGaugeVec,
    pub circuit_state: IntGaugeVec,
    pub audit_lag_seconds: IntGauge,
    pub open_orders: IntGaugeVec,
    pub pretrade_rejections_total: IntCounterVec,
    /// Orders that broke a rule while the gate was in `observe` mode.
    pub pretrade_would_reject_total: IntCounterVec,
    /// Time one request spends in `Pretrade::admit`, refusals included.
    pub pretrade_admit_seconds: Histogram,
    /// Time one request spends in `Pretrade::settle`.
    pub pretrade_settle_seconds: Histogram,
    /// Unix seconds of the last exchange snapshot the pre-trade module applied.
    pub pretrade_last_sync_unix: IntGaugeVec,
    pub pretrade_sync_failures_total: IntCounterVec,
    /// Orders the pre-trade module tracks, by state (pending / live / unknown).
    pub pretrade_orders: IntGaugeVec,
    /// Collateral balance at the last snapshot.
    pub pretrade_balance: GaugeVec,
    /// User-channel order events by what they did to the local state.
    pub pretrade_user_events_total: IntCounterVec,
}

impl Metrics {
    pub fn new() -> Self {
        let registry = Registry::new();
        let requests_total = IntCounterVec::new(
            Opts::new("executor_requests_total", "Order requests by outcome"),
            &["exchange", "action", "outcome"],
        )
        .unwrap();
        let request_latency_seconds = Histogram::with_opts(HistogramOpts::new(
            "executor_request_latency_seconds",
            "Request latency seconds",
        ))
        .unwrap();
        let inflight = IntGaugeVec::new(
            Opts::new("executor_inflight", "In-flight requests"),
            &["exchange"],
        )
        .unwrap();
        let kill_switch = IntGaugeVec::new(
            Opts::new("executor_kill_switch", "Kill switch state (1=on)"),
            &["scope"],
        )
        .unwrap();
        let circuit_state = IntGaugeVec::new(
            Opts::new(
                "executor_circuit_state",
                "Circuit breaker state (0=closed, 1=open, 2=half_open)",
            ),
            &["exchange"],
        )
        .unwrap();
        let audit_lag_seconds = IntGauge::with_opts(Opts::new(
            "executor_audit_lag_seconds",
            "Audit queue lag in seconds",
        ))
        .unwrap();
        let open_orders = IntGaugeVec::new(
            Opts::new("executor_open_orders", "Open order count"),
            &["exchange", "symbol"],
        )
        .unwrap();
        let pretrade_rejections_total = IntCounterVec::new(
            Opts::new(
                "executor_pretrade_rejections_total",
                "Pretrade rejections by rule",
            ),
            &["rule"],
        )
        .unwrap();
        // The gate works in memory, so the buckets start at microseconds.
        // The top ones catch the reconcile round before a stateful refusal.
        let gate_buckets = vec![
            5e-6, 1e-5, 2.5e-5, 5e-5, 1e-4, 2.5e-4, 5e-4, 1e-3, 2.5e-3, 1e-2, 5e-2, 0.25, 1.0, 5.0,
        ];
        let pretrade_admit_seconds = Histogram::with_opts(
            HistogramOpts::new(
                "executor_pretrade_admit_seconds",
                "Time a request spends in the pre-trade admit step",
            )
            .buckets(gate_buckets.clone()),
        )
        .unwrap();
        let pretrade_settle_seconds = Histogram::with_opts(
            HistogramOpts::new(
                "executor_pretrade_settle_seconds",
                "Time a request spends in the pre-trade settle step",
            )
            .buckets(gate_buckets),
        )
        .unwrap();
        let pretrade_would_reject_total = IntCounterVec::new(
            Opts::new(
                "executor_pretrade_would_reject_total",
                "Orders sent in observe mode that broke a rule, by rule",
            ),
            &["rule"],
        )
        .unwrap();
        let pretrade_last_sync_unix = IntGaugeVec::new(
            Opts::new(
                "executor_pretrade_last_sync_unix",
                "Unix seconds of the last applied exchange snapshot",
            ),
            &["exchange"],
        )
        .unwrap();
        let pretrade_sync_failures_total = IntCounterVec::new(
            Opts::new(
                "executor_pretrade_sync_failures_total",
                "Reconcile rounds that failed",
            ),
            &["exchange"],
        )
        .unwrap();
        let pretrade_orders = IntGaugeVec::new(
            Opts::new("executor_pretrade_orders", "Tracked orders by state"),
            &["exchange", "state"],
        )
        .unwrap();
        let pretrade_balance = GaugeVec::new(
            Opts::new(
                "executor_pretrade_balance",
                "Collateral balance at the last snapshot",
            ),
            &["exchange"],
        )
        .unwrap();
        let pretrade_user_events_total = IntCounterVec::new(
            Opts::new(
                "executor_pretrade_user_events_total",
                "User-channel order events by effect",
            ),
            &["exchange", "effect"],
        )
        .unwrap();

        registry.register(Box::new(requests_total.clone())).unwrap();
        registry
            .register(Box::new(request_latency_seconds.clone()))
            .unwrap();
        registry.register(Box::new(inflight.clone())).unwrap();
        registry.register(Box::new(kill_switch.clone())).unwrap();
        registry.register(Box::new(circuit_state.clone())).unwrap();
        registry
            .register(Box::new(audit_lag_seconds.clone()))
            .unwrap();
        registry.register(Box::new(open_orders.clone())).unwrap();
        registry
            .register(Box::new(pretrade_rejections_total.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_would_reject_total.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_admit_seconds.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_settle_seconds.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_last_sync_unix.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_sync_failures_total.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_orders.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_balance.clone()))
            .unwrap();
        registry
            .register(Box::new(pretrade_user_events_total.clone()))
            .unwrap();

        Self {
            registry,
            requests_total,
            request_latency_seconds,
            inflight,
            kill_switch,
            circuit_state,
            audit_lag_seconds,
            open_orders,
            pretrade_rejections_total,
            pretrade_would_reject_total,
            pretrade_admit_seconds,
            pretrade_settle_seconds,
            pretrade_last_sync_unix,
            pretrade_sync_failures_total,
            pretrade_orders,
            pretrade_balance,
            pretrade_user_events_total,
        }
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

async fn metrics_handler(state: axum::extract::State<Arc<Metrics>>) -> impl IntoResponse {
    let encoder = TextEncoder::new();
    let mut buf = Vec::new();
    if let Err(e) = encoder.encode(&state.registry.gather(), &mut buf) {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("encode error: {e}"),
        )
            .into_response();
    }
    (
        axum::http::StatusCode::OK,
        [("content-type", "text/plain; version=0.0.4")],
        buf,
    )
        .into_response()
}

pub async fn serve(metrics: Arc<Metrics>, addr: SocketAddr) -> anyhow::Result<()> {
    let router = Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(metrics);
    info!("metrics: listening on http://{}/metrics", addr);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trip() {
        let m = Metrics::new();
        m.requests_total
            .with_label_values(&["kalshi", "place", "ok"])
            .inc();
        let encoder = TextEncoder::new();
        let mut buf = Vec::new();
        encoder.encode(&m.registry.gather(), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.contains("executor_requests_total"));
        assert!(s.contains(r#"exchange="kalshi""#));
    }
}
