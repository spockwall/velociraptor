---
name: velociraptor-zmq-protocol
description: Complete ZMQ wire protocol for velociraptor — socket addresses, topic formats, msgpack payload schemas, OrderRequest/OrderResponse, OrderAction variants, ControlMessage, ExchangeName enum encoding. Use when implementing or debugging any ZMQ client or server.
---

# Velociraptor — ZMQ Wire Protocol

All payloads are **msgpack** (`rmp-serde` on Rust, `msgpack` on Python). All IPC sockets live under `/tmp/trading/`; trust boundary is the machine. No CURVE auth. Socket path constants live in `libs::constants`. Type defs live in `libs/src/protocol/`.

## Socket map

| Constant | Path / endpoint | Pattern | Direction | Encoding |
|---|---|---|---|---|
| `MARKET_DATA_SOCKET` | `ipc:///tmp/trading/market_data.sock` (also `tcp://*:5555` in compose) | PUB/SUB | server → sub | msgpack |
| `router_endpoint` | `tcp://*:5556` | ROUTER/DEALER | client ↔ server | **JSON** |
| `WS_STATUS_SOCKET` | `ipc:///tmp/trading/ws_status.sock` | PUB/SUB | server → sub | msgpack |
| `EXECUTOR_ORDER_SOCKET` | `ipc:///tmp/trading/executor_orders.sock` (also `tcp://*:5557`) | REQ/REP | engine → executor | msgpack |
| `CONTROL_SOCKET` | `ipc:///tmp/trading/control.sock` | PUB/SUB | backend → all | msgpack |
| `ENGINE_METRICS_SOCKET` | `ipc:///tmp/trading/engine_metrics.sock` | PUB/SUB | engine → backend | msgpack |

## ExchangeName encoding

`rmp-serde` serializes Rust enum variants as a single-key msgpack map — `{"binance": 0}`. Python clients must unwrap: `exchange = next(iter(raw["exchange"]))`. The `bba` payload uses a plain string instead.

---

## Market PUB — `MARKET_DATA_SOCKET`

Frame: `[topic_bytes, msgpack_payload]`. Topic is the STABLE identifier — so subscribers don't have to resubscribe on rollover:

| Exchange class | Topic format | Example |
|---|---|---|
| Static (`binance`/`binance_spot`/`okx`/`hyperliquid`) | `{exchange}:{symbol}` | `binance:btcusdt` |
| Polymarket rolling | `polymarket:{base_slug}` | `polymarket:btc-updown-15m` |
| Kalshi rolling | `kalshi:{series}` | `kalshi:KXBTC15M` |
| Last-trade variant | `{topic}:last_trade` | `polymarket:btc-updown-15m:last_trade` |
| Real-time best bid/ask (Binance Spot `@bookTicker`) | `{exchange}_bbo:{symbol}` | `binance_spot_bbo:btcusdt` |

For rolling markets, only the UP side is published (Polymarket DOWN tokens are a mirror image of UP; Kalshi has no up/down split). The current window's per-window identifier is carried inside the payload as `full_slug` — see below — so a subscriber on the stable topic detects rollover from the payload, no resubscribe needed.

Clients set a ZMQ `SUBSCRIBE` filter AND send a subscribe request on ROUTER so the server records the payload type. Two payload types, selected at subscribe via the `"type"` field:

**`snapshot` (OrderbookSnapshot):**
```
exchange   : ExchangeName    # single-key map e.g. {"binance": 0}
symbol     : str             # exchange-native unit:
                             #   static — the symbol
                             #   Polymarket — asset_id of the UP token
                             #   Kalshi — the current window's ticker
full_slug  : str | null      # rolling markets only — current window's
                             # full_slug (Polymarket) or ticker (Kalshi).
                             # null/absent for static exchanges.
                             # Encoded as `#[serde(default)] Option<String>`
                             # so old captures decode under the new schema.
sequence     : u64
ex_timestamp   : i64         # exchange-stamped Unix ns (0 when venue sends none)
recv_timestamp : i64         # local receive Unix ns
best_bid   : [price, qty] | null
best_ask   : [price, qty] | null
spread     : f64 | null
mid        : f64 | null
wmid       : f64             # quantity-weighted mid
bids       : [[price, qty]]  # best first
asks       : [[price, qty]]
```

**`bba` (BbaPayload):**
```
exchange   : str             # plain string
symbol     : str
full_slug  : str | null      # mirrors OrderbookSnapshot.full_slug
sequence     : u64
ex_timestamp   : i64         # exchange-stamped Unix ns (0 when unavailable)
recv_timestamp : i64         # local receive Unix ns
best_bid   : [price, qty] | null
best_ask   : [price, qty] | null
spread     : f64 | null
```

**Best bid/ask (`BookTicker`):** `{exchange, symbol, sequence, ex_timestamp, recv_timestamp, best_bid:[px,qty], best_ask:[px,qty]}`. One frame per `@bookTicker` message, published without a ROUTER handshake when `binance_spot.book_ticker: true`. `sequence` is the Binance update id `u`; repeated and older ids are dropped per symbol. `ex_timestamp` is `0`. The topic deliberately does not start with `binance_spot:{symbol}`, so depth subscribers do not receive it through ZeroMQ prefix matching.

**`last_trade` (LastTradePrice):** same `full_slug` field; published on the `:last_trade` topic suffix above.

### Internal event variants

The Rust-side `StreamEvent` enum carries the dispatch info needed to pick the static topic. Don't remove the rolling variants — server dispatch (`zmq_server/src/server.rs`) needs `base_slug` from the variant to pick `RollingSnapshotTopic` / `RollingLastTradeTopic` over the per-symbol topic:

```rust
StreamEvent::OrderbookSnapshot(OrderbookSnapshot)       // static exchanges
StreamEvent::RollingSnapshot { base_slug, snap }        // rolling — publishes on `{exchange}:{base_slug}`
StreamEvent::LastTradePrice(LastTradePrice)             // static
StreamEvent::BookTicker(BookTicker)                     // Binance Spot @bookTicker — publishes on `{exchange}_bbo:{symbol}`
StreamEvent::RollingLastTradePrice { base_slug, trade } // rolling — publishes on `{exchange}:{base_slug}:last_trade`
```

The per-window forward hook in `spawn_polymarket_window` / `spawn_kalshi_window` is what stamps `full_slug` into the payload and publishes the rolling variant via `engine_bus.publish(...)`. Static exchanges go through the engine's normal hook path.

---

## ROUTER — `router_endpoint` (control plane, JSON)

Clients connect a DEALER. The ROUTER never sends market data — only acks.

**Subscribe / Unsubscribe:**
```json
{"action":"subscribe",  "exchange":"binance","symbol":"btcusdt","type":"snapshot"}
{"action":"unsubscribe","exchange":"binance","symbol":"btcusdt"}
```

| Field | Values |
|---|---|
| `action` | `subscribe` \| `unsubscribe` |
| `exchange` | `binance` \| `binance_spot` \| `okx` \| `polymarket` \| `hyperliquid` \| `kalshi` |
| `symbol` | Exchange-native (`btcusdt`, `BTC-USDT`, `<token_id>`, `KXBTC15M-…`) |
| `type` | `snapshot` \| `bba` (required on subscribe) |

**Ack:**
```json
{"status":"ok","exchange":"binance","symbol":"btcusdt","type":"snapshot"}
{"status":"error","message":"parse error: ..."}
```

---

## User-event PUB — `WS_STATUS_SOCKET`

No handshake. Frame: `[topic_bytes, msgpack_payload]`. Topic: `"user.{exchange}.{kind}"` — `fill`, `order_update`, `balance`, `position`. Subscribe to `b"user."` for all.

**`UserEvent`** — tagged union, discriminated by `"type"`:

```
Fill:        type, exchange, client_oid, exchange_oid, symbol, side, px, qty, fee, ex_timestamp, recv_timestamp
OrderUpdate: type, exchange, client_oid, exchange_oid, symbol, side, px, qty, filled, status, ex_timestamp, recv_timestamp
Balance:     type, exchange, asset, free, locked, ex_timestamp, recv_timestamp
Position:    type, exchange, symbol, size, avg_px, ex_timestamp, recv_timestamp
```

`side` ∈ `"buy"|"sell"`. `status` ∈ `"new"|"partiallyfilled"|"filled"|"canceled"|"rejected"|"expired"`.

---

## Executor REQ/REP — `EXECUTOR_ORDER_SOCKET`

Point-to-point, no topic frame. Engine sends `OrderRequest`, blocks on `OrderResponse`.

**`OrderRequest`:**
```
req_id   : u64
exchange : ExchangeName
action   : OrderAction   # tagged by "action" field
```

**`OrderAction` variants:**

| `action` | Extra fields |
|---|---|
| `place` | `client_oid`, `symbol`, `side`, `kind`(`limit`\|`market`), `px`, `qty`, `tif`(`GTC`\|`IOC`\|`FOK`\|`GTD`), optional `market_version`(`v1`\|`v2`), optional `tick_size` |
| `place_batch` | `orders: [PlaceOne]` |
| `update` | `client_oid`, `exchange_oid`, `new_px?`, `new_qty?` |
| `cancel` | `exchange_oid` |
| `cancel_all` | — |
| `cancel_market` | `symbol` |
| `heartbeat` | — (returns a static `heartbeat_ok`; no dead-man timer behind it) |

`PlaceOne = { client_oid, symbol, side, kind, px, qty, tif, market_version?, tick_size? }`

`tick_size` is Polymarket-only: the market's minimum tick size as a number (Gamma `orderPriceMinTickSize`, one of `0.1`, `0.01`, `0.005`, `0.0025`, `0.001`, `0.0001`). When present the executor skips the `/tick-size` lookup on the first order for a token. The executor keeps the value for that token until a later order carries a different one, so the caller must keep it current (it changes when the price nears 0.04 or 0.96). A value finer than the market's lets off-tick prices through to the exchange, which rejects them (`price … breaks minimum tick size rule`); a coarser value makes the executor reject finer prices without sending. A number that is not a Polymarket tick size is ignored.

`client_oid` is an idempotency key for 60 s: reusing one that was accepted, or whose outcome is uncertain, returns the earlier answer without sending. Use a unique id per order.

`market_version` is Polymarket-only and mirrors Gamma's `version`. `v2` markets (Protocol V2: all new crypto markets since 2026-12-01) are signed for ExchangeV3 with EIP-712 domain version `"3"`; `v1` markets keep the CTF exchange and domain version `"2"`. The same decimal id goes in `symbol` either way. When the field is omitted the executor reads the version from the CLOB order book (`GET /book`, whose `version` is `"v2"` or absent) and caches it per symbol, so only the first order on a symbol pays the extra round trip. A failed or unrecognised lookup rejects the order.

`tif` semantics per venue: `IOC` → Polymarket `FAK` (partial fill, rest
cancelled) / Kalshi `immediate_or_cancel`; `FOK` is all-or-nothing on both.
Polymarket market orders accept only `IOC`/`FOK`. Full table in
`velociraptor-executor`.

`qty` on Polymarket is shares, with two exceptions on the BUY side. A market
BUY takes `qty` as USDC to spend. A limit BUY with `IOC`/`FOK` is treated by
the CLOB as a budget of `px * qty`: matched below `px` it buys more than `qty`
shares (BUY 5 @ ≤ 0.35 matched at 0.25 bought 7). Read the shares actually
bought from `fill.taking_amount`. In the ack, `partiallyfilled` on an `IOC`
order means the remainder was cancelled.

**`OrderResponse`:**
```
req_id : u64
result : Ok(OrderResult) | Err(OrderError)
```

`OrderResult` (tagged by `"result"`): `ack` (`client_oid`,`exchange_oid`,`status`,`ex_timestamp`,`recv_timestamp`), `batch_ack` (`results:[...]`), `cancel_count` (`count`), `heartbeat_ok` (`next_due_ms`).

`OrderError` (tagged by `"kind"`): `pretrade_rejected` · `kill_switch` · `duplicate_client_oid` · `exchange_rejected` · `network` · `timeout` · `not_found` · `internal`.

**Heartbeat / dead-man:** `heartbeat` returns `heartbeat_ok { next_due_ms: u64::MAX }` from a static ack on every exchange. Missed heartbeats trigger nothing — no auto `cancel_all`, no kill switch. The executor's only dead-man input is the Redis key `executor:backend_heartbeat`, which has no writer. To flush orders, `SET executor:cancel_all 1`.

**Gating status:** `kill_switch` is returned while a kill or pause key is set, and `pretrade_rejected { rule, detail }` when `pretrade.yaml` is enabled and a limit is hit (see `velociraptor-executor`). A repeated `client_oid` is answered from cache rather than with `duplicate_client_oid`.

**Cancel counts:** `cancel_count.count` is the number of orders actually removed from the book. Cancelling an order that is already filled, already cancelled or unknown returns `count: 0`, not an error (Polymarket; Kalshi still reports 1 for an order that is already gone).

Symbol conventions per exchange:
- **Kalshi:** `"{ticker}.YES"` or `"{ticker}.NO"` — suffix selects yes/no.
- **Polymarket:** decimal token-id string.

---

## Control PUB — `CONTROL_SOCKET`

Subscribers connect with no filter (receive all). Frame: `[topic_bytes, msgpack_payload]` where topic is the type.

**`ControlMessage`** (tagged by `"type"`):

| `type` | Fields | Effect |
|---|---|---|
| `shutdown` | — | All services stop cleanly |
| `pause` | `service: str` | Named service pauses |
| `resume` | `service: str` | Named service resumes |
| `strategy_params` | JSON | Engine reloads strategy params |
| `terminate_strategy` | — | Engine stops current strategy |

---

## `libs/src/protocol/` module layout

| Module | Types |
|---|---|
| `mod.rs` | `ExchangeName`, `OrderbookSnapshot`, `PriceLevelTuple` |
| `events.rs` | `UserEvent` |
| `orders.rs` | `OrderRequest`, `OrderResponse`, `OrderAction`, `OrderResult`, `OrderError`, `OrderAck`, `HeartbeatAck`, `PlaceOne`, `Side`, `OrderKind`, `Tif`, `OrderStatus` |
| `control.rs` | `ControlMessage` |

Keep Python pydantic models in lockstep with these Rust enums — any change must be reflected before deployment.
