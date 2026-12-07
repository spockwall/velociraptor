//! The [`LocalState`] and the life cycle of an order in it: reserve or adopt,
//! then live / unknown, then finish or release.

use std::collections::HashMap;
use std::time::Instant;

use protocol::orders::Side;
use protocol::ExchangeName;

use super::rates::{Window, WindowKey};
use super::{Account, FillDelta, OrderKey, OrderState, TrackedOrder, SYMBOL_ACTIVE, TOMBSTONE_TTL};

#[derive(Default)]
pub struct LocalState {
    pub(super) next: OrderKey,
    pub(super) orders: HashMap<OrderKey, TrackedOrder>,
    pub(super) by_oid: HashMap<(ExchangeName, String), OrderKey>,
    pub(super) tombstones: HashMap<(ExchangeName, String), Instant>,
    pub(super) windows: HashMap<WindowKey, Window>,
    pub(super) accounts: HashMap<ExchangeName, Account>,
}

impl LocalState {
    /// The account figures for `ex`; `None` until something was recorded
    /// for that exchange.
    pub fn account(&self, ex: ExchangeName) -> Option<&Account> {
        self.accounts.get(&ex)
    }

    /// As [`account`](Self::account), creating an empty account on first
    /// use.
    pub fn account_mut(&mut self, ex: ExchangeName) -> &mut Account {
        self.accounts.entry(ex).or_default()
    }

    // ── orders ──────────────────────────────────────────────────────────

    /// Track a new order in `Pending`. Returns its key.
    #[allow(clippy::too_many_arguments)]
    pub fn reserve(
        &mut self,
        exchange: ExchangeName,
        symbol: &str,
        client_oid: Option<String>,
        side: Side,
        shares: f64,
        notional: f64,
        rests: bool,
        now: Instant,
    ) -> OrderKey {
        self.next += 1;
        let key = self.next;
        self.orders.insert(
            key,
            TrackedOrder {
                exchange,
                symbol: symbol.to_string(),
                client_oid,
                exchange_oid: None,
                side,
                shares,
                notional,
                filled: 0.0,
                rests,
                state: OrderState::Pending,
                sent_at: now,
                last_evidence_at: now,
            },
        );
        self.account_mut(exchange)
            .active
            .insert(symbol.to_string(), now);
        key
    }

    /// Track an order the executor did not send (found on the exchange):
    /// `qty` shares at `px`, `filled` of them matched already. It starts
    /// `Live` under `exchange_oid`.
    #[allow(clippy::too_many_arguments)]
    pub fn adopt(
        &mut self,
        exchange: ExchangeName,
        exchange_oid: &str,
        symbol: &str,
        side: Side,
        px: f64,
        qty: f64,
        filled: f64,
        now: Instant,
    ) -> OrderKey {
        self.next += 1;
        let key = self.next;
        self.orders.insert(
            key,
            TrackedOrder {
                exchange,
                symbol: symbol.to_string(),
                client_oid: None,
                exchange_oid: Some(exchange_oid.to_string()),
                side,
                shares: qty,
                notional: px * qty,
                filled,
                rests: true,
                state: OrderState::Live,
                sent_at: now,
                last_evidence_at: now,
            },
        );
        self.by_oid
            .insert((exchange, exchange_oid.to_string()), key);
        self.account_mut(exchange)
            .active
            .insert(symbol.to_string(), now);
        key
    }

    /// Every tracked order, in no particular order.
    pub fn orders(&self) -> impl Iterator<Item = (OrderKey, &TrackedOrder)> {
        self.orders.iter().map(|(k, o)| (*k, o))
    }

    /// Drop a reservation that never reached the exchange. Unlike
    /// [`finish`](Self::finish) nothing is remembered: there is no exchange
    /// id a later snapshot could bring back.
    pub fn release(&mut self, key: OrderKey) -> Option<TrackedOrder> {
        self.orders.remove(&key)
    }

    /// The tracked order under `key`; `None` once it was finished or
    /// released.
    pub fn get(&self, key: OrderKey) -> Option<&TrackedOrder> {
        self.orders.get(&key)
    }

    /// The key of the order the exchange knows as `oid`. Only orders that
    /// were marked live or adopted have one.
    pub fn key_for_oid(&self, exchange: ExchangeName, oid: &str) -> Option<OrderKey> {
        self.by_oid.get(&(exchange, oid.to_string())).copied()
    }

    /// The order is on the book under `oid`.
    pub fn mark_live(&mut self, key: OrderKey, oid: &str, now: Instant) {
        if let Some(o) = self.orders.get_mut(&key) {
            o.state = OrderState::Live;
            o.exchange_oid = Some(oid.to_string());
            o.last_evidence_at = now;
            let ex = o.exchange;
            self.by_oid.insert((ex, oid.to_string()), key);
        }
    }

    /// Something confirmed the order as it is; a snapshot started before
    /// now cannot overrule that.
    pub fn touch(&mut self, key: OrderKey, now: Instant) {
        if let Some(o) = self.orders.get_mut(&key) {
            o.last_evidence_at = now;
        }
    }

    /// The request failed ambiguously; keep the reservation.
    pub fn mark_unknown(&mut self, key: OrderKey, now: Instant) {
        if let Some(o) = self.orders.get_mut(&key) {
            o.state = OrderState::Unknown;
            o.last_evidence_at = now;
        }
    }

    /// The order is over (filled, cancelled, rejected, expired): release
    /// everything it held and remember its id.
    pub fn finish(&mut self, key: OrderKey, now: Instant) -> Option<TrackedOrder> {
        let o = self.orders.remove(&key)?;
        if let Some(oid) = &o.exchange_oid {
            self.by_oid.remove(&(o.exchange, oid.clone()));
            self.tombstones.insert((o.exchange, oid.clone()), now);
        }
        Some(o)
    }

    /// Remember a finished id for an order that was never tracked.
    pub fn bury(&mut self, exchange: ExchangeName, oid: &str, now: Instant) {
        self.tombstones.insert((exchange, oid.to_string()), now);
    }

    /// When `oid` was last seen finishing, if recently.
    pub fn buried_at(&self, exchange: ExchangeName, oid: &str) -> Option<Instant> {
        self.tombstones.get(&(exchange, oid.to_string())).copied()
    }

    /// Forget what has aged out: finished ids older than `TOMBSTONE_TTL`
    /// and symbols with no activity for `SYMBOL_ACTIVE`. Tracked orders are
    /// never removed here.
    pub fn prune(&mut self, now: Instant) {
        self.tombstones
            .retain(|_, at| now.saturating_duration_since(*at) < TOMBSTONE_TTL);
        for acct in self.accounts.values_mut() {
            acct.active
                .retain(|_, at| now.saturating_duration_since(*at) < SYMBOL_ACTIVE);
        }
    }

    /// Account for `shares` more of `key` having filled: updates the order,
    /// the spend counter and the list of fills a snapshot may not show yet.
    pub fn record_fill(
        &mut self,
        key: OrderKey,
        shares: f64,
        collateral: f64,
        now: Instant,
        day: i64,
    ) {
        let Some(o) = self.orders.get_mut(&key) else {
            return;
        };
        if shares <= 0.0 {
            return;
        }
        o.filled += shares;
        let (ex, symbol, side) = (o.exchange, o.symbol.clone(), o.side);
        self.record_fill_for(ex, &symbol, side, shares, collateral, now, day);
    }

    /// As [`record_fill`](Self::record_fill), for a fill not tied to a tracked order.
    #[allow(clippy::too_many_arguments)]
    pub fn record_fill_for(
        &mut self,
        ex: ExchangeName,
        symbol: &str,
        side: Side,
        shares: f64,
        collateral: f64,
        now: Instant,
        day: i64,
    ) {
        let acct = self.account_mut(ex);
        acct.roll_day(day);
        if side == Side::Buy {
            acct.spent += collateral;
        }
        acct.fills.push(FillDelta {
            at: now,
            symbol: symbol.to_string(),
            side,
            shares,
            collateral,
        });
        acct.active.insert(symbol.to_string(), now);
    }
}
