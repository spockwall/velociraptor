use super::orders::{OrderStatus, Side};
use serde::{Deserialize, Serialize};

/// Private account / trade events emitted on the user WS channels.
///
/// Exchange-agnostic by design. Polymarket's WS user channel only pushes
/// order-lifecycle and fill events; balance/position would need a REST
/// poller, which we don't run today, so the corresponding variants are
/// omitted to keep the enum honest about what actually flows.
///
/// The `Fill` variant carries an opaque `maker_orders` blob (JSON) so
/// per-exchange extension data can ride along without leaking
/// exchange-specific types into `protocol`. Polymarket populates it
/// with the trade's `maker_orders` list; other exchanges leave it `None`.
/// Consumers that don't care about exchange-specific maker info ignore
/// the column; researchers can `json_normalize` it on the reader side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UserEvent {
    OrderUpdate {
        exchange: String,
        client_oid: String,
        exchange_oid: String,
        symbol: String,
        side: Side,
        px: f64,
        qty: f64,
        filled: f64,
        status: OrderStatus,
        /// Exchange-stamped event time in Unix nanoseconds (`0` if the
        /// venue's user-channel event carries no usable timestamp).
        ex_timestamp: i64,
        /// Local receive time in Unix nanoseconds.
        recv_timestamp: i64,
    },
    Fill {
        exchange: String,
        /// Taker order id, when the fill identifies a distinct taker
        /// (Polymarket trade events). `None` for venues that don't.
        taker_oid: Option<String>,
        /// Client-supplied order id, when available. `None` for fills
        /// without a known client_oid (e.g. trades on the taker side
        /// where we only know the taker_oid).
        client_oid: Option<String>,
        /// Exchange-side order id when the venue identifies a single
        /// order on the fill. `None` for venues whose fill event does
        /// not carry an order id (Polymarket trade events report a
        /// trade UUID, not an order id — use `taker_oid` / `maker_orders`
        /// to match the fill to placed orders).
        exchange_oid: Option<String>,
        /// Venue-assigned trade id when available. Polymarket emits a
        /// UUID per matched trade; other venues may leave this `None`.
        /// Distinct from `exchange_oid` (which identifies an order, not
        /// an execution).
        #[serde(default)]
        trade_id: Option<String>,
        symbol: String,
        side: Side,
        px: f64,
        qty: f64,
        fee: f64,
        /// Exchange-stamped fill time in Unix nanoseconds (`0` if the venue's
        /// trade event carries no usable timestamp).
        ex_timestamp: i64,
        /// Local receive time in Unix nanoseconds.
        recv_timestamp: i64,
        /// Exchange-specific trade-lifecycle status. For Polymarket this is
        /// the on-chain settlement progression: `MATCHED` → `MINED` →
        /// `CONFIRMED`, or `RETRYING` / `FAILED`. Stored as the raw
        /// upper-case string the venue emits so new venue states pass
        /// through without a code change. `None` for venues that don't
        /// publish per-trade status.
        #[serde(default)]
        trade_status: Option<String>,
        /// Exchange-specific extension data, JSON-encoded. Polymarket
        /// populates this with the trade's `maker_orders` list (a
        /// `Vec<PolyMakerOrder>`). Kalshi populates it with the raw
        /// contract-side context (`side`, `action`, `is_taker`,
        /// `post_position_fp`, `subaccount`) since the fill's `side`/`px`
        /// are normalised to the YES perspective. Other exchanges set `None`.
        ///
        /// Kept opaque (`serde_json::Value`) so `protocol` stays
        /// exchange-agnostic.
        maker_orders: Option<serde_json::Value>,
    },
}
