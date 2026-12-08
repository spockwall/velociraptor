//! Reconcile rounds: read one exchange account, merge it into the local state, and
//! look up the orders the snapshot could not explain.

use super::{apply_snapshot, AccountSource, AccountSync, Applied, Snapshot, Timing};
use crate::control::ShutdownState;
use crate::pretrade::reference_price;
use ::pretrade::state::{unix_day, OrderKey, OrderState};
use protocol::ExchangeName;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// An order whose request failed ambiguously is looked up by id; "not
/// found" is believed only once the request is this old.
const NOT_FOUND_AFTER: Duration = Duration::from_secs(2);
/// No single read of the exchange may take longer than this. A request on a
/// dead connection can otherwise hang for a minute, and the round holds the
/// exchange's gate for as long as it runs.
const QUERY_TIMEOUT: Duration = Duration::from_secs(8);
/// Positions are re-discovered from the exchange every this many rounds.
const DISCOVERY_EVERY: u64 = 60;
/// Ceilings on per-round follow-up queries.
const MAX_SYMBOLS_PER_ROUND: usize = 40;
const MAX_LOOKUPS_PER_ROUND: usize = 20;

/// `query`, cut off after [`QUERY_TIMEOUT`].
async fn within<T>(query: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
    match tokio::time::timeout(QUERY_TIMEOUT, query).await {
        Ok(answer) => answer,
        Err(_) => Err(format!("no answer within {} s", QUERY_TIMEOUT.as_secs())),
    }
}

impl AccountSync {
    /// One reconcile round for `ex`: read the exchange, merge the result.
    /// A round that cannot read everything it needs changes nothing.
    pub async fn sync_once(&self, ex: ExchangeName) -> Result<Applied, String> {
        self.run_round(ex, None)
            .await
            .map(Option::unwrap_or_default)
    }

    /// Make sure a snapshot of `ex` started at or after `since` has been
    /// applied.
    ///
    /// Rounds for one exchange run one at a time. A caller that waited for
    /// its turn while another round, started after `since`, was applied
    /// uses that round instead of running its own: orders refused together
    /// share one round rather than queueing one each.
    pub async fn sync_newer_than(&self, ex: ExchangeName, since: Instant) -> Result<(), String> {
        self.run_round(ex, Some(since)).await.map(|_| ())
    }

    /// One round under the exchange's gate. `Ok(None)` when `fresh_since`
    /// was given and a snapshot that new is already applied.
    async fn run_round(
        &self,
        ex: ExchangeName,
        fresh_since: Option<Instant>,
    ) -> Result<Option<Applied>, String> {
        let src = self
            .sources
            .get(&ex)
            .ok_or_else(|| format!("no account source for {ex}"))?
            .clone();
        let _gate = self.gates[&ex].lock().await;
        if let Some(since) = fresh_since {
            if self.synced_at(ex).is_some_and(|at| at >= since) {
                return Ok(None);
            }
        }
        let result = self.sync_round(ex, src.as_ref()).await.map(Some);
        if let Err(e) = &result {
            warn!("account sync: reconcile {ex} failed: {e}");
            self.metrics
                .pretrade_sync_failures_total
                .with_label_values(&[ex.to_str()])
                .inc();
        }
        result
    }

    async fn sync_round(
        &self,
        ex: ExchangeName,
        src: &dyn AccountSource,
    ) -> Result<Applied, String> {
        let cfg = self.ledger.config();
        let ex_str = ex.to_str();
        let account = cfg.account(ex).cloned().unwrap_or_default();
        let want_positions = cfg.needs_positions(ex);
        let day = unix_day();

        self.resolve_unknown(ex, src, day).await;

        // What to read this round.
        let (symbols, discover, seed_spend) = {
            let mut local = self.ledger.local();
            let mut symbols = local.open_symbols(ex);
            let acct = local.account_mut(ex);
            acct.roll_day(day);
            symbols.extend(acct.active.keys().cloned());
            symbols.sort();
            symbols.dedup();
            symbols.truncate(MAX_SYMBOLS_PER_ROUND);
            (
                if want_positions { symbols } else { Vec::new() },
                want_positions && acct.rounds.is_multiple_of(DISCOVERY_EVERY),
                account.max_daily_spend.is_some() && !acct.spend_seeded,
            )
        };

        let t0 = Instant::now();
        let midnight = day * 86_400;
        let (orders, balance, tokens, held, seed) = tokio::join!(
            within(src.open_orders()),
            async {
                match account.needs_balance() {
                    true => within(src.collateral_balance()).await.map(Some),
                    false => Ok(None),
                }
            },
            async {
                let mut out = HashMap::new();
                for s in &symbols {
                    out.insert(s.clone(), within(src.token_balance(s)).await?);
                }
                Ok::<_, String>(out)
            },
            async {
                match discover {
                    true => within(src.held_positions()).await.map(Some),
                    false => Ok(None),
                }
            },
            async {
                match seed_spend {
                    true => within(src.spend_since(midnight)).await.map(Some),
                    false => Ok(None),
                }
            },
        );
        let mut snap = Snapshot {
            orders: orders.map_err(|e| format!("open orders: {e}"))?,
            balance: balance.map_err(|e| format!("balance: {e}"))?,
            positions: tokens.map_err(|e| format!("token balance: {e}"))?,
            marks: HashMap::new(),
        };
        // Discovery fills in tokens this round did not read directly.
        for p in held
            .map_err(|e| format!("positions: {e}"))?
            .unwrap_or_default()
        {
            snap.positions.entry(p.symbol.clone()).or_insert(p.shares);
            if let Some(m) = p.mark {
                snap.marks.insert(p.symbol, m);
            }
        }
        let seed = seed.map_err(|e| format!("spend today: {e}"))?;
        // A live mid beats the exchange's delayed valuation.
        for s in &symbols {
            if let Some(r) = reference_price(self.redis.as_ref(), ex_str, s).await {
                snap.marks.insert(s.clone(), r.px);
            }
        }

        let (applied, mut lookups) = {
            let mut local = self.ledger.local();
            let applied = apply_snapshot(
                &mut local,
                ex,
                &snap,
                Timing {
                    t0,
                    now: Instant::now(),
                    unknown_grace: Duration::from_secs(cfg.sync.unknown_grace_secs),
                    fill_settle: Duration::from_secs(cfg.sync.fill_settle_secs),
                    day,
                },
            );
            if let Some(seed) = seed {
                let acct = local.account_mut(ex);
                acct.spent = acct.spent.max(seed);
                acct.spend_seeded = true;
            }
            self.ledger.publish(&local, ex);
            let lookups = applied.gone.clone();
            (applied, lookups)
        };
        self.metrics
            .pretrade_last_sync_unix
            .with_label_values(&[ex_str])
            .set(chrono::Utc::now().timestamp());

        // Orders that left the book: ask how much of each filled, so fills
        // the executor never saw still reach the spend counter.
        {
            let mut q = self.unclassified.lock().expect("unclassified poisoned");
            let (mine, rest): (Vec<_>, Vec<_>) = q.drain(..).partition(|(e, _)| *e == ex);
            *q = rest;
            lookups.extend(mine.into_iter().map(|(_, g)| g));
        }
        for g in lookups.iter().take(MAX_LOOKUPS_PER_ROUND) {
            if let Ok(Some(r)) = within(src.order(&g.oid)).await {
                let more = r.filled - g.seen_filled;
                if more > 1e-6 {
                    self.ledger.local().record_fill_for(
                        ex,
                        &g.symbol,
                        g.side,
                        more,
                        more * g.px,
                        Instant::now(),
                        day,
                    );
                }
            }
        }

        if !applied.adopted.is_empty() || !applied.gone.is_empty() || applied.released > 0 {
            info!(
                "pretrade: reconcile {ex}: adopted {} gone {} located {} released {}",
                applied.adopted.len(),
                applied.gone.len(),
                applied.located.len(),
                applied.released
            );
            self.audit
                .log_synthetic(
                    "pretrade_reconcile",
                    json!({
                        "exchange": ex_str,
                        "adopted": applied.adopted,
                        "gone": applied.gone.iter().map(|g| &g.oid).collect::<Vec<_>>(),
                        "located": applied.located,
                        "released": applied.released,
                    }),
                )
                .await;
        } else {
            debug!("pretrade: reconcile {ex}: no change");
        }
        Ok(applied)
    }

    /// Look up, by id, orders whose request failed without an answer.
    async fn resolve_unknown(&self, ex: ExchangeName, src: &dyn AccountSource, day: i64) {
        let pending: Vec<(OrderKey, String, Instant)> = self
            .ledger
            .local()
            .orders()
            .filter(|(_, o)| o.exchange == ex && o.state == OrderState::Unknown)
            .filter_map(|(k, o)| {
                let oid = src.order_id_for(o.client_oid.as_deref()?)?;
                Some((k, oid, o.sent_at))
            })
            .take(MAX_LOOKUPS_PER_ROUND)
            .collect();
        for (key, oid, sent_at) in pending {
            let found = within(src.order(&oid)).await;
            let now = Instant::now();
            let mut local = self.ledger.local();
            let Some(o) = local.get(key) else { continue };
            if o.state != OrderState::Unknown {
                continue;
            }
            let px = o.px();
            match found {
                Ok(Some(r)) => {
                    local.mark_live(key, &oid, now);
                    if r.filled > 1e-6 {
                        local.record_fill(key, r.filled, r.filled * px, now, day);
                    }
                    if !r.open {
                        local.finish(key, now);
                    }
                }
                Ok(None) if now.saturating_duration_since(sent_at) > NOT_FOUND_AFTER => {
                    local.finish(key, now);
                }
                _ => {}
            }
        }
    }

    /// Start one reconcile loop per exchange that has an account source.
    /// Each loop idles while the module or sync is switched off, so a
    /// config reload can turn it on.
    pub fn spawn(self: &Arc<Self>, shutdown: Arc<ShutdownState>) {
        for ex in self.sources.keys().copied() {
            let this = self.clone();
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                loop {
                    if shutdown.is_draining() {
                        return;
                    }
                    let cfg = this.ledger.config();
                    if cfg.enabled && cfg.sync.enabled && cfg.exchanges.contains_key(&ex) {
                        let _ = this.sync_once(ex).await;
                    }
                    tokio::time::sleep(Duration::from_secs(cfg.sync.interval_secs.max(1))).await;
                }
            });
        }
    }
}
