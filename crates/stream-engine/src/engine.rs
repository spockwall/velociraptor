use crate::hooks::HookRegistry;
use crate::utils::{log_orderbook_bba, snapshot_from};
use crate::{StreamEvent, StreamEventSource, StreamMessage};
use msg::SystemControl;
use orderbook_core::Orderbook;
use protocol::{ExchangeName, OrderbookSnapshot};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

/// Self-contained event-processing engine.
///
/// Demuxes `StreamMessage`s pushed on its mpsc into event kinds and
/// broadcasts them on a single `StreamEvent` channel. Callers can also
/// register typed hooks via `hooks_mut().on::<T>(...)` — these fire
/// synchronously after broadcast, in registration order.
pub struct StreamEngine {
    orderbooks: Arc<dashmap::DashMap<String, Arc<Orderbook>>>,
    /// Inbound `StreamMessage`s from clients (handed to clients via `message_sender()`).
    message_tx: mpsc::UnboundedSender<StreamMessage>,
    message_rx: mpsc::UnboundedReceiver<StreamMessage>,
    /// Outbound `StreamEvent`s broadcast to all subscribers (transport, hooks runners, etc).
    event_broadcast_tx: broadcast::Sender<StreamEvent>,
    snapshot_depth: usize,
    hooks: HookRegistry,
}

/// Handle to the running `StreamEngine` task.
pub struct StreamEngineHandle {
    pub handle: tokio::task::JoinHandle<()>,
}

/// Cloneable `StreamEventSource` — hand this to transport layers so they can
/// subscribe without holding a direct reference to the engine.
#[derive(Clone)]
pub struct StreamEngineBus {
    event_broadcast_tx: broadcast::Sender<StreamEvent>,
}

impl StreamEventSource for StreamEngineBus {
    fn subscribe(&self) -> broadcast::Receiver<StreamEvent> {
        self.event_broadcast_tx.subscribe()
    }
}

impl StreamEngineBus {
    /// Publish a fully-formed `StreamEvent` directly onto the broadcast bus.
    ///
    /// Used by per-window schedulers (Polymarket/Kalshi) to forward
    /// snapshots from their isolated engines onto the main engine's bus so
    /// transport layers (ZMQ PUB) see them.
    ///
    /// Returns the receiver count after sending, or 0 when no subscribers
    /// are connected (the send is dropped — not an error).
    pub fn publish(&self, event: StreamEvent) -> usize {
        self.event_broadcast_tx.send(event).unwrap_or(0)
    }
}

impl StreamEngine {
    pub fn new(event_broadcast_capacity: usize, snapshot_depth: usize) -> Self {
        let (message_tx, message_rx) = mpsc::unbounded_channel();
        let (event_broadcast_tx, _) = broadcast::channel(event_broadcast_capacity);
        Self {
            orderbooks: Arc::new(dashmap::DashMap::new()),
            message_tx,
            message_rx,
            event_broadcast_tx,
            snapshot_depth,
            hooks: HookRegistry::new(),
        }
    }

    /// Returns a sender that clients use to push `StreamMessage`s in.
    pub fn get_message_sender(&self) -> mpsc::UnboundedSender<StreamMessage> {
        self.message_tx.clone()
    }

    /// Subscribe directly to the event broadcast stream.
    pub fn subscribe_event(&self) -> broadcast::Receiver<StreamEvent> {
        self.event_broadcast_tx.subscribe()
    }

    /// Cheap cloneable handle that implements `StreamEventSource`.
    pub fn bus(&self) -> StreamEngineBus {
        StreamEngineBus {
            event_broadcast_tx: self.event_broadcast_tx.clone(),
        }
    }

    /// Returns a shared handle to the live orderbook map.
    pub fn get_orderbooks(&self) -> Arc<dashmap::DashMap<String, Arc<Orderbook>>> {
        self.orderbooks.clone()
    }

    /// Mutable access to the hook registry. Register hooks before `start()`:
    /// `engine.hooks_mut().on::<OrderbookSnapshot>(|s| { ... });`
    pub fn hooks_mut(&mut self) -> &mut HookRegistry {
        &mut self.hooks
    }

    /// Consume the engine, spawn the processing task, and return a handle.
    pub fn start(self, system_control: SystemControl) -> StreamEngineHandle {
        let orderbooks = self.orderbooks;
        let mut message_rx = self.message_rx;
        let event_broadcast_tx = self.event_broadcast_tx;
        let snapshot_depth = self.snapshot_depth;
        let hooks = self.hooks;

        let handle = tokio::spawn(async move {
            info!("Stream engine started");

            // Highest book-ticker update id seen per (exchange, symbol). Every
            // connection feeds this one task, so with redundant connections
            // the first copy of an id wins and later copies are dropped.
            let mut last_ticker_id: HashMap<ExchangeName, HashMap<String, u64>> = HashMap::new();

            loop {
                if system_control.is_shutdown() {
                    break;
                }

                match message_rx.recv().await {
                    Some(StreamMessage::OrderbookUpdate(update)) => {
                        let key = format!("{}:{}", update.exchange, update.symbol);

                        // Raw update hooks + broadcast BEFORE apply.
                        hooks.fire(&update);
                        let _ = event_broadcast_tx.send(StreamEvent::OrderbookRaw(update.clone()));

                        // Get or create the orderbook entry.
                        let mut entry = orderbooks.entry(key.clone()).or_insert_with(|| {
                            info!("Creating new orderbook for {key}");
                            Arc::new(Orderbook::new(
                                update.symbol.clone(),
                                update.exchange,
                            ))
                        });

                        // Apply update — get a mutable Orderbook via Arc::make_mut.
                        Arc::make_mut(&mut entry).apply_update(update);

                        log_orderbook_bba(&key, &entry);

                        // Snapshot hooks + broadcast AFTER apply.
                        let snapshot: OrderbookSnapshot = snapshot_from(&entry, snapshot_depth);
                        hooks.fire(&snapshot);
                        let _ = event_broadcast_tx.send(StreamEvent::OrderbookSnapshot(snapshot));
                    }
                    Some(StreamMessage::UserEvent(ev)) => {
                        hooks.fire(&ev);
                        let _ = event_broadcast_tx.send(StreamEvent::User(ev));
                    }
                    Some(StreamMessage::LastTradePrice(trade)) => {
                        hooks.fire(&trade);
                        let _ = event_broadcast_tx.send(StreamEvent::LastTradePrice(trade));
                    }
                    Some(StreamMessage::BookTicker(ticker)) => {
                        let per_symbol = last_ticker_id.entry(ticker.exchange).or_default();
                        match per_symbol.get_mut(ticker.symbol.as_str()) {
                            Some(last) if ticker.sequence <= *last => continue,
                            Some(last) => *last = ticker.sequence,
                            None => {
                                per_symbol.insert(ticker.symbol.clone(), ticker.sequence);
                            }
                        }
                        hooks.fire(&ticker);
                        let _ = event_broadcast_tx.send(StreamEvent::BookTicker(ticker));
                    }
                    Some(StreamMessage::Base(b)) => {
                        debug!(?b, "Base connection message");
                    }
                    None => {
                        warn!("Channel closed, stopping stream engine");
                        break;
                    }
                }
            }

            info!("Stream engine stopped");
        });

        StreamEngineHandle { handle }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::BookTicker;

    fn ticker(exchange: ExchangeName, symbol: &str, sequence: u64) -> StreamMessage {
        StreamMessage::BookTicker(BookTicker {
            exchange,
            symbol: symbol.into(),
            sequence,
            ex_timestamp: 0,
            recv_timestamp: 1,
            best_bid: (100.0, 1.0),
            best_ask: (100.1, 2.0),
        })
    }

    /// Repeated and older update ids are dropped per (exchange, symbol); the
    /// first copy of an id wins. Other symbols and exchanges are independent.
    #[tokio::test]
    async fn book_ticker_drops_repeated_and_older_update_ids() {
        let engine = StreamEngine::new(64, 5);
        let tx = engine.get_message_sender();
        let mut rx = engine.subscribe_event();
        let control = SystemControl::new();
        let handle = engine.start(control.clone());

        let spot = ExchangeName::BinanceSpot;
        for msg in [
            ticker(spot, "btcusdt", 10),
            ticker(spot, "btcusdt", 10), // duplicate from a second connection
            ticker(spot, "btcusdt", 9),  // older
            ticker(spot, "ethusdt", 5),  // other symbol, lower id — kept
            ticker(ExchangeName::Binance, "btcusdt", 3), // other exchange — kept
            ticker(spot, "btcusdt", 11),
        ] {
            tx.send(msg).unwrap();
        }
        drop(tx);
        let _ = handle.handle.await;

        let mut seen = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let StreamEvent::BookTicker(t) = ev {
                seen.push((t.exchange, t.symbol, t.sequence));
            }
        }
        assert_eq!(
            seen,
            vec![
                (spot, "btcusdt".to_string(), 10),
                (spot, "ethusdt".to_string(), 5),
                (ExchangeName::Binance, "btcusdt".to_string(), 3),
                (spot, "btcusdt".to_string(), 11),
            ]
        );
    }
}
