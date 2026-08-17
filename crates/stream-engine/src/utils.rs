use libs::protocol::OrderbookSnapshot;
use orderbook_core::Orderbook;
use tracing::debug;

pub fn log_orderbook_bba(key: &str, book: &Orderbook) {
    if book.sequence % 100 != 0 {
        return;
    }
    if let (Some(bid), Some(ask)) = (book.best_bid(), book.best_ask()) {
        debug!(
            "{} - Bid: {:.2} x {:.2}, Ask: {:.2} x {:.2}, Spread: {:.2}",
            key,
            bid.0,
            bid.1,
            ask.0,
            ask.1,
            ask.0 - bid.0
        );
    }
}

/// Build a `OrderbookSnapshot` from an `Orderbook` at the given depth.
pub fn snapshot_from(book: &Orderbook, depth: usize) -> OrderbookSnapshot {
    let (bids, asks) = book.depth(depth);
    OrderbookSnapshot {
        exchange: book.exchange.clone(),
        symbol: book.symbol.clone(),
        full_slug: None,
        sequence: book.sequence,
        ex_timestamp: book.last_ex_timestamp,
        recv_timestamp: book.last_recv_timestamp,
        best_bid: book.best_bid(),
        best_ask: book.best_ask(),
        spread: book.spread(),
        mid: book.mid_price(),
        wmid: book.wmid(),
        bids,
        asks,
    }
}
