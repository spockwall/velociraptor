//! The gate itself: what happens to an order on its way to the exchange.
//!
//! ```text
//!   admit(req)  ── stateless rules ─ rate rules ─ stateful rules ─▶ reservation
//!   settle(..)  ── the exchange's answer updates the reservation
//!   on_cancel   ── cancelled ids are released
//! ```
//!
//! Everything here is local: it reads and writes the local state, and the only
//! request it can cause is the one extra reconcile round before a stateful
//! refusal.

use super::sync::Gone;
use super::{reference_price, Pretrade, Reservation};
use crate::rest::CancelOutcome;
use ::pretrade::rules::{self, OrderSize};
use ::pretrade::state::{unix_day, LocalState, OrderKey};
use ::pretrade::{Mode, PretradeConfig, PretradeLimits, Rejection, StalePolicy};
use protocol::orders::{
    OrderAck, OrderAction, OrderError, OrderRequest, OrderResult, OrderStatus, PlaceOne, Side,
};
use protocol::ExchangeName;
use std::time::{Duration, Instant};

/// A stateful refusal triggers at most one extra reconcile, and only when
/// the last snapshot is at least this old.
const RESYNC_MIN_AGE: Duration = Duration::from_secs(1);
/// Rule name for "the daily spend has not been read yet". Unlike other
/// stateful refusals it always warrants a reconcile, however recent the
/// last snapshot.
const SPEND_UNKNOWN: &str = "spend_unknown";
/// Longest a refusal waits for that reconcile. A round that takes longer
/// keeps running, and the refusal stands on the state it had.
const RESYNC_MAX_WAIT: Duration = Duration::from_secs(3);

impl Pretrade {
    /// Check every `Place` leg of `req` and reserve what it needs. Other
    /// actions pass untouched.
    pub async fn admit(&self, req: &OrderRequest) -> Result<Reservation, Rejection> {
        let places: Vec<&PlaceOne> = match &req.action {
            OrderAction::Place(p) => vec![p],
            OrderAction::PlaceBatch { orders } => orders.iter().collect(),
            _ => return Ok(Reservation::default()),
        };
        let none = || Reservation {
            legs: vec![None; places.len()],
            ..Reservation::default()
        };
        let cfg = self.ledger.config();
        if !cfg.enabled {
            return Ok(none());
        }
        let ex = req.exchange;
        let ex_str = ex.to_str();
        if !cfg.exchanges.contains_key(&ex) {
            // Loading the file checks every exchange the executor has a
            // client for, so this is an exchange it cannot trade on anyway.
            return Err(Rejection::new(
                "unconfigured_exchange",
                format!("no pretrade limits configured for {ex_str}"),
                false,
            ));
        }

        let observe = cfg.mode == Mode::Observe;
        let mut would_reject: Vec<Rejection> = Vec::new();

        // Stateless rules first: they need no lock and no exchange state.
        let mut legs = Vec::with_capacity(places.len());
        for p in places {
            let limits = cfg.resolve(ex, &p.symbol).unwrap_or_default();
            let needs_reference = limits.price_ref_max_deviation_pct.is_some()
                || p.kind == protocol::orders::OrderKind::Market;
            let reference = if needs_reference {
                reference_price(self.redis.as_ref(), ex_str, &p.symbol).await
            } else {
                None
            };
            let size = rules::size_order(ex, p, reference.map(|r| r.px));
            match rules::stateless::check(&limits, p, size, reference) {
                Err(reject) if observe => would_reject.push(reject),
                verdict => verdict?,
            }
            legs.push((p, limits, size));
        }

        // Observe mode: every leg is tracked whatever the rules say, and the
        // order is never held up by an extra reconcile round.
        if observe {
            let legs = self.try_reserve(&cfg, ex, &legs, true, Some(&mut would_reject))?;
            return Ok(Reservation { legs, would_reject });
        }

        let asked = Instant::now();
        let first = self.try_reserve(&cfg, ex, &legs, true, None);
        let reject = match first {
            Ok(keys) => {
                return Ok(Reservation {
                    legs: keys,
                    ..Reservation::default()
                })
            }
            Err(r) => r,
        };
        // A refusal that rests on exchange state may be out of date: bring
        // the state up to date once and look again. Orders refused together
        // share that one round (`sync_newer_than`).
        if !(reject.is_stateful && cfg.sync.sync_before_reject && self.sync.covers(&cfg, ex)) {
            return Err(reject);
        }
        // A snapshot that is seconds old would show the same thing, unless
        // the refusal was for a figure no snapshot has supplied yet.
        let recent = reject.rule != SPEND_UNKNOWN
            && self
                .sync
                .synced_at(ex)
                .is_some_and(|at| at.elapsed() < RESYNC_MIN_AGE);
        if recent {
            return Err(reject);
        }
        // Spawned, so that giving up on the wait does not cut the round off
        // half-way.
        let sync = self.sync.clone();
        let round = tokio::spawn(async move { sync.sync_newer_than(ex, asked).await });
        match tokio::time::timeout(RESYNC_MAX_WAIT, round).await {
            Ok(Ok(Ok(()))) => {}
            _ => return Err(reject),
        }
        self.try_reserve(&cfg, ex, &legs, false, None)
            .map(|keys| Reservation {
                legs: keys,
                ..Reservation::default()
            })
    }

    /// Rate and stateful rules plus the reservation, as one step under the
    /// local-state lock. A failing leg undoes the legs reserved before it,
    /// unless `observed` is given: then the failure is pushed there and the
    /// leg is reserved all the same.
    fn try_reserve(
        &self,
        cfg: &PretradeConfig,
        ex: ExchangeName,
        legs: &[(&PlaceOne, PretradeLimits, OrderSize)],
        count_rate: bool,
        mut observed: Option<&mut Vec<Rejection>>,
    ) -> Result<Vec<Option<OrderKey>>, Rejection> {
        let account = cfg.account(ex).cloned().unwrap_or_default();
        let now = Instant::now();
        let mut local = self.ledger.local();
        let mut keys: Vec<Option<OrderKey>> = Vec::with_capacity(legs.len());
        for (p, limits, size) in legs {
            let verdict = (|| {
                if count_rate {
                    let rates = local.record_rate(ex, &p.symbol, size.notional, now);
                    rules::rate::check(limits, &account, rates)?;
                }
                if rules::stateful::any(limits, &account) {
                    let day = unix_day();
                    if self.sync.covers(cfg, ex) {
                        let acct = local.account(ex);
                        health(cfg, acct.and_then(|a| a.synced_at), now)?;
                        // The spend counter starts from what the exchange
                        // reports for today. Until a round has read that
                        // (after start-up, a reload that adds the limit, or
                        // midnight UTC) the counter would read too low.
                        let seeded = acct.is_some_and(|a| a.spend_seeded && a.spend_day == day);
                        if account.max_daily_spend.is_some()
                            && !seeded
                            && cfg.sync.on_stale == StalePolicy::Reject
                        {
                            return Err(Rejection::new(
                                SPEND_UNKNOWN,
                                "today's spend has not been read from the exchange yet".to_string(),
                                true,
                            ));
                        }
                    }
                    rules::stateful::check(&mut local, ex, limits, &account, day, p, *size)?;
                }
                Ok(())
            })();
            if let Err(reject) = verdict {
                match observed.as_deref_mut() {
                    Some(seen) => seen.push(reject),
                    None => {
                        for k in keys.into_iter().flatten() {
                            local.release(k);
                        }
                        return Err(reject);
                    }
                }
            }
            keys.push(Some(local.reserve(
                ex,
                &p.symbol,
                Some(p.client_oid.clone()),
                p.side,
                size.shares,
                size.notional,
                rules::rests(p),
                now,
            )));
        }
        Ok(keys)
    }

    /// Fold the exchange's answer to a `Place` / `PlaceBatch` back into the
    /// reservations `admit` made for it.
    pub fn settle(
        &self,
        reservation: Reservation,
        req: &OrderRequest,
        result: &Result<OrderResult, OrderError>,
    ) {
        let places: Vec<&PlaceOne> = match &req.action {
            OrderAction::Place(p) => vec![p],
            OrderAction::PlaceBatch { orders } => orders.iter().collect(),
            _ => return,
        };
        let now = Instant::now();
        let day = unix_day();
        let mut local = self.ledger.local();
        for (i, (p, key)) in places.iter().zip(reservation.legs).enumerate() {
            let Some(key) = key else { continue };
            let leg: Result<&OrderAck, &OrderError> = match result {
                Ok(OrderResult::Ack(ack)) => Ok(ack),
                Ok(OrderResult::BatchAck { results }) => match results.get(i) {
                    Some(Ok(ack)) => Ok(ack),
                    Some(Err(e)) => Err(e),
                    None => {
                        local.mark_unknown(key, now);
                        continue;
                    }
                },
                Ok(_) => {
                    local.mark_unknown(key, now);
                    continue;
                }
                Err(e) => Err(e),
            };
            match leg {
                Ok(ack) => settle_ack(&mut local, key, p, ack, now, day),
                Err(e) if is_definitive_rejection(e) => {
                    local.release(key);
                }
                Err(_) => local.mark_unknown(key, now),
            }
        }
        self.ledger.publish(&local, req.exchange);
    }

    /// Release what a cancel removed from the book.
    pub fn on_cancel(&self, ex: ExchangeName, outcome: &CancelOutcome) {
        let now = Instant::now();
        let mut later = Vec::new();
        let mut local = self.ledger.local();
        for oid in &outcome.canceled {
            match local.key_for_oid(ex, oid) {
                Some(key) => {
                    local.finish(key, now);
                }
                None => local.bury(ex, oid, now),
            }
        }
        // "Not cancelled" means the order was already gone: filled, or
        // cancelled elsewhere. Release it and find out which later.
        for (oid, _) in &outcome.not_canceled {
            if let Some(o) = local
                .key_for_oid(ex, oid)
                .and_then(|k| local.finish(k, now))
            {
                later.push((
                    ex,
                    Gone {
                        oid: oid.clone(),
                        symbol: o.symbol.clone(),
                        side: o.side,
                        px: o.px(),
                        seen_filled: o.filled,
                    },
                ));
            }
        }
        self.ledger.publish(&local, ex);
        drop(local);
        self.sync.look_up_later(later);
    }
}

/// Refuse when the exchange state the stateful rules need is missing or too old.
fn health(cfg: &PretradeConfig, synced_at: Option<Instant>, now: Instant) -> Result<(), Rejection> {
    if cfg.sync.on_stale == StalePolicy::Allow {
        return Ok(());
    }
    let max = Duration::from_secs(cfg.sync.max_staleness_secs);
    match synced_at {
        None => Err(Rejection::new(
            "sync_stale",
            "no snapshot of the exchange yet".to_string(),
            true,
        )),
        Some(at) if now.saturating_duration_since(at) > max => Err(Rejection::new(
            "sync_stale",
            format!(
                "last snapshot of the exchange is {} s old (max {})",
                now.saturating_duration_since(at).as_secs(),
                max.as_secs()
            ),
            true,
        )),
        Some(_) => Ok(()),
    }
}

/// Apply an ack to its reservation: record what filled, then either keep
/// the order as resting or release it.
fn settle_ack(
    local: &mut LocalState,
    key: OrderKey,
    p: &PlaceOne,
    ack: &OrderAck,
    now: Instant,
    day: i64,
) {
    let Some(o) = local.get(key) else { return };
    let (shares, collateral) = match (&ack.fill, ack.status) {
        // The exchange said how much moved: maker gives, taker receives.
        (Some(f), _) => match p.side {
            Side::Buy => (f.taking_amount, f.making_amount),
            Side::Sell => (f.making_amount, f.taking_amount),
        },
        (None, OrderStatus::Filled) => (o.shares, o.notional),
        (None, _) => (0.0, 0.0),
    };
    let (ex, rests) = (o.exchange, o.rests);
    if shares > 0.0 {
        local.record_fill(key, shares, collateral, now, day);
    }
    let on_book = rests && matches!(ack.status, OrderStatus::New | OrderStatus::PartiallyFilled);
    if on_book && !ack.exchange_oid.is_empty() {
        local.mark_live(key, &ack.exchange_oid, now);
    } else {
        // The order finished on its first ack, so its id was never
        // recorded on the reservation; remember it here.
        local.finish(key, now);
        if !ack.exchange_oid.is_empty() {
            local.bury(ex, &ack.exchange_oid, now);
        }
    }
}

/// True when `err` proves the order is not on the exchange, so its
/// reservation can be dropped and the same `client_oid` may be sent again:
/// our own gates refused it, or the exchange answered with a client-error
/// rejection. Network failures, timeouts, internal errors and exchange 5xx
/// answers are not definitive — the order may have been accepted.
pub fn is_definitive_rejection(err: &OrderError) -> bool {
    match err {
        OrderError::PretradeRejected { .. } | OrderError::KillSwitch => true,
        OrderError::ExchangeRejected { code, .. } => !code
            .as_deref()
            .and_then(|c| c.parse::<u16>().ok())
            .is_some_and(|c| c >= 500),
        _ => false,
    }
}
