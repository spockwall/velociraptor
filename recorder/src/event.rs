pub use protocol::BookTicker;
pub use protocol::LastTradePrice;
pub use protocol::OrderbookSnapshot;
pub use protocol::UserEvent;

/// Recorder's own event type.
///
/// Snapshots and trades are per-(exchange, symbol) → daily file per pair.
/// User events are account-wide → daily file per kind (`fills`, `orders`,
/// `balance`, `position`).
#[derive(Clone, Debug)]
pub enum RecorderEvent {
    Snapshot(OrderbookSnapshot),
    Trade(LastTradePrice),
    /// Real-time best bid/ask update → `{date}-bbo.mpack` per (exchange, symbol).
    BookTicker(BookTicker),
    UserEvent(UserEvent),
    //RawUpdate, // Non-snapshot events are carried as a unit — writer ignores them.
}
