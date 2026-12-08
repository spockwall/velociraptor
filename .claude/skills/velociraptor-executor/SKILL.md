---
name: velociraptor-executor
description: Velociraptor executor crate — order REST gateway. Ports, run command, REST action mapping per exchange, Redis kill-switch / dead-man-switch / audit stream, pre-trade gates, tests. Use whenever working on order placement, pre-trade limits, or executor operations.
---

# Velociraptor — Executor (Order REST Gateway)

Order-side counterpart to `orderbook_server`. Accepts msgpack `OrderRequest` frames on a ZMQ ROUTER socket and dispatches to per-exchange REST clients (currently **Kalshi** and **Polymarket CLOB v2**). The trading engine connects a `DEALER` socket and gets typed `OrderResponse` replies.

For the wire types see `velociraptor-zmq-protocol`.

> **Request pipeline.** `Executor::handle_request`
> (`executor/src/executor.rs`) runs every request through: decode → audit →
> idempotency replay → kill / pause / dead-man gate → pre-trade →
> dispatch → open-order count, registry, audit, idempotency stash. Covered by
> `executor/tests/pipeline.rs`.
>
> - **Idempotency** is keyed on `client_oid` for 60 s. An accepted order, and
>   any failure that may have reached the exchange (network error, timeout,
>   internal error, exchange 5xx), is answered from cache and not resent. A
>   definitive rejection (pretrade gate, kill switch, exchange 4xx) is not
>   replayed, so the same `client_oid` can be retried.
> - **`max_open_orders`** counts only orders that rest: GTC/GTD acked as
>   `new` or `partiallyfilled`. IOC/FOK and outright fills are not counted.
>   A single `cancel` and a later fill do not decrement it; `cancel_market`
>   resets the symbol and `cancel_all` resets the exchange.
> - **Audit** writes are awaited on the order path (about 7 ms per request
>   measured locally with Redis on the same host).

Ports are set by `executor.router_endpoint` / `executor.metrics_addr` in
`configs/<env>/config.yaml`; docker-compose publishes them on `127.0.0.1` only.

## Ports

| Service | Port | Protocol | Notes |
|---|---|---|---|
| ROUTER (orders) | 5557 | ZMQ | DEALER → ROUTER, msgpack `OrderRequest` |
| Metrics | 5558 | HTTP | Prometheus text format on `/metrics` |

## Run

```bash
cargo run --bin executor --release -- \
  --config configs/dev/config.yaml \
  --credentials credentials/polymarket.yaml \
  --kalshi-credentials credentials/kalshi.yaml
```

`--credentials` holds the `polymarket:` section; **Kalshi creds are a separate
file** (`--kalshi-credentials`, default `credentials/kalshi.yaml`) because they
live apart from Polymarket. The Kalshi REST client is built only when that file
has a `kalshi:` section — absent → logged and skipped, startup still succeeds.
Both credential files are checked for `chmod 600` at startup; pass
`--skip-chmod-check` in dev.

## Action → REST mapping

Dispatch is exchange-generic: `Executor::dispatch` looks up
`clients.get(&req.exchange)` and calls the `RestOrderClient` trait. Send
`exchange: "kalshi"` (lowercase, `ExchangeName` is `rename_all="lowercase"`) to
hit the Kalshi client.

| `OrderAction` | Kalshi (`external-api` v2) | Polymarket v2 |
|---|---|---|
| `Place` | `POST /portfolio/events/orders` (limit only) | `POST /order` (EIP-712 signed) |
| `PlaceBatch` | `POST /portfolio/events/orders/batched` | iterate `place` |
| `Update` | `GET` order → `POST /portfolio/events/orders/{id}/amend` | Internal — emulate via cancel+place |
| `Cancel` | `DELETE /portfolio/events/orders/{id}` (V2; idempotent: 404 → Canceled) | SDK `cancel_order` |
| `CancelAll` | list `GET /portfolio/orders?status=resting` → DELETE each | `DELETE /cancel-all` |
| `CancelMarket` | list → DELETE each row matching the ticker | `DELETE /cancel-market-orders` |
| `Heartbeat` | static ack (Kalshi REST has no heartbeat) | static ack |

Kalshi conventions (`executor/src/rest/kalshi.rs`):
- **symbol** = UPPERCASE Kalshi **market** ticker (e.g. `KXBTC15M-…-15` or
  `KXMENWORLDCUP-26-AR`), NOT the event ticker — a wrong/event ticker 404s
  `market_not_found`.
- **side** `Buy`→`bid`, `Sell`→`ask`. Amend recovers the side from the order
  row preferring `book_side` (already bid/ask) → `outcome_side` (yes/no) →
  the deprecated `side` field (Kalshi is removing `side`/`action`).
- **px** in dollars, 4-dp string (`"0.5600"`); **qty** = contract count, 2-dp.
- `self_trade_prevention_type` is **required** (sent as `taker_at_cross`).
- **kind**: every order is sent as a limit on the wire (`price` + `time_in_force`,
  both required; no `type` field). `OrderKind::Limit` uses the caller's px;
  `OrderKind::Market` sends an aggressive limit at the worst-acceptable price
  (`0.99` buy / `0.01` sell — the in-range extremes; `1.00`/`0.00` are rejected
  `invalid_price`) with IOC/FOK, so it crosses and fills immediately.
- **Polymarket:** decimal token-id string. `client_oid` is **not** sent to the
  CLOB (no salt derivation); it exists only in the executor's registry/audit.

## Polymarket order path

- **Version routing.** `PlaceOne.market_version` (`v1`/`v2`, from Gamma `version`) selects the exchange: `v2` → SDK `.position_id()` → ExchangeV3, EIP-712 domain version `"3"`; `v1` → `.token_id()` → CTF exchange, version `"2"`. When omitted, the executor reads `version` from `GET /book` and caches it per symbol. A wrong version is rejected by the CLOB as `invalid … signature`.
- **Direct post.** The SDK (`polymarket_client_sdk_v2` 0.9.1) only builds and signs. `post_signed` sends `POST /order` itself with L2 HMAC headers, because the SDK's `post_order` polls `/trades` for up to 30 s after a match to collect settlement hashes. Consequence: status and matched amounts are always in the ack, but `FillInfo.transaction_hashes` and `trade_ids` are best-effort and either may be empty (a live fill returned one hash and no trade id). Do not key reconciliation on them; use the `exchange_oid` and the user channel.
- **Ack status.** The CLOB answers `matched` for any synchronous match. The executor reports `filled` when the order's target is reached and `partiallyfilled` otherwise; on an IOC order `partially_filled` means the remainder was cancelled.
- **Immediate BUY is a budget.** For a limit BUY with `IOC`/`FOK`, the CLOB treats `px * qty` as collateral to spend, not `qty` as a share count ("FOK/FAK BUY targets are collateral"). Matching below `px` therefore buys more than `qty` shares: BUY 5 @ ≤ 0.35 matched at 0.25 bought 7 shares for 1.75. Spend never exceeds `px * qty` plus fees. `GTC`/`GTD` BUYs and all SELLs target shares.
- **Host.** Always `https://clob.polymarket.com`. There is no testnet; every environment trades real funds.
- **Wallet.** `signature_type` `eoa` / `proxy` / `gnosis_safe` / `deposit_wallet`. Raw EOAs are refused by the CLOB (`maker address not allowed`). `deposit_wallet` (accounts created since 2026-05-04, SDK `Poly1271`) requires an explicit `funder`; the Safe and proxy addresses are derived when `funder` is absent. V2 needs its own approvals on the funder: pUSD → ExchangeV3, PositionManager `setApprovalForAll(ExchangeV3)`.
- **API key.** `api_key`, `secret` and `passphrase` must all be in the credentials file; they are used as-is and checked with one authenticated read at start. If any of the three is missing (blank, or still an `example.yaml` placeholder), `api_key` is not a UUID, or the read is refused, the executor exits. It never creates or derives a key (`POST /auth/api-key`).
- **Latency.** A background task touches both HTTP pools every 20 s (the two pings run side by side, each cut off after 5 s) so orders and cancels do not pay for a new connection after an idle spell (without it, the first order after 75–120 s idle took 1.5–1.8 s instead of 0.4 s). An optional `PlaceOne.tick_size` seeds the SDK's tick-size cache and removes the `/tick-size` round trip on the first order per token (V2 tokens over a VPN: 0.8–0.9 s → 0.39 s). On V1 markets the SDK makes other per-token lookups, so the first order is still slower than later ones. Market orders still fetch the order book on every call, because no price is passed.

## Time-in-force mapping

| `tif` | Polymarket limit | Polymarket market | Kalshi limit | Kalshi market |
|---|---|---|---|---|
| `GTC` | `GTC` | rejected | `good_till_canceled` | `immediate_or_cancel` |
| `GTD` | `GTD` | rejected | rejected | `immediate_or_cancel` |
| `IOC` | `FAK` (fill what crosses, cancel rest) | `FAK` | `immediate_or_cancel` | `immediate_or_cancel` |
| `FOK` | `FOK` | `FOK` | `fill_or_kill` | `fill_or_kill` |

Polymarket CLOB v2 has no `IOC` token; `FAK` (Fill-And-Kill) is its IOC.
Source: `to_sdk_order_type` / `to_sdk_market_order_type` in
`executor/src/rest/polymarket.rs`, `tif_to_kalshi` / `market_tif_to_kalshi` in
`executor/src/rest/kalshi.rs`.

## Redis control plane

| Key | Purpose |
|---|---|
| `executor:kill_switch` | `"1"` blocks all non-cancel actions globally. Block only — it does **not** cancel resting orders (use `cancel_all`). Polled every 250 ms |
| `executor:kill_switch:{exchange}` | Per-exchange tier (e.g. `executor:kill_switch:kalshi`) |
| `executor:cancel_all` | One-shot trigger — executor calls `cancel_all()` per client and `DEL`s the key. Works today (watcher path). Account-wide on the exchange, and consumed by whichever executor polls first if several share one Redis |
| `executor:backend_heartbeat` | Unix secs; stale >30s sets `deadman_engaged` (block only, no cancel). **No writer exists** — the backend only reads it — so it never fires |
| `executor:log` | Append-only audit stream (XADD, MAXLEN ~100k default) |

Operator runbook:

```bash
redis-cli SET executor:kill_switch 1     # block new orders (cancels still pass)
redis-cli DEL executor:kill_switch       # resume
redis-cli SET executor:cancel_all 1      # flush every open order; auto-DEL once consumed
redis-cli XLEN executor:log
redis-cli XRANGE executor:log - + COUNT 5
```

## Audit trail (dual-sinked)

Every request and response is written to two places:

1. **Redis stream** `executor:log` (`XADD MAXLEN ~ <cap>`).
2. **Disk** `./data/executor/{date}.mpack` — length-prefixed msgpack frames, identical bytes to the stream payload.

Each entry carries `seq` and `prev_hash` (BLAKE3 over the prior entry's encoded bytes) — tampering between executor and backend is detectable. **Critical entries** (errors, kill-switch transitions, cancel-all triggers) are **fsynced immediately**; routine entries ride the buffer.

## Pre-trade module

Three parts: the `pretrade` crate (`crates/pretrade/`: config, the local
`LocalState`, the rules; no I/O), the gate on the order path
(`executor/src/pretrade/gate.rs`: `admit` / `settle` / `on_cancel`), and the
account sync (`executor/src/pretrade/sync/`: reconcile rounds and user
events that fold the exchange's state into the `LocalState`; reached as
`executor.pretrade().sync()`). Switched on and configured by
`configs/<env>/pretrade.yaml` (prod `enabled: true`, dev `false`). Design and
measurements: `docs/pretrade.md`.

- **Config.** Schema lives in its own crate, `crates/pretrade/`
  (`PretradeConfig::from_yaml` parses and validates; every struct implements
  the `Validate` trait, whose errors start with the YAML path of the bad
  key). `configs/dev/pretrade.yaml` is the complete example: every field,
  loose values, one per-symbol override per exchange. `exchanges` is keyed
  by `ExchangeName`, so a misspelt exchange fails the load;
  an enabled file must also list every exchange the executor has a client
  for (`ensure_covers`, checked on load and reload; `kalshi: {}` is an
  entry that sets no limits). Unknown keys are rejected. A file that does not load stops
  start-up; on a hot reload (`SET executor:reload_config 1`) the previous
  limits stay and `pretrade_reload_failed` is audited. Per-symbol limits sit under
  `default` / `symbols`, exchange-wide ones under `account`.
- **Flow.** `admit` (step 5) checks every `Place` / batch leg and reserves
  what it needs; `settle` (step 7) folds the exchange's answer back in;
  `on_cancel` releases cancelled ids. A failure returns
  `OrderError::PretradeRejected { rule, detail }`.
- **Rules**, in order, first failure wins:

| Stage | Rule name | Limit |
|---|---|---|
| Stateless | `allowed_sides` / `allowed_kinds` / `allowed_tifs` | same-named lists |
| | `qty_bounds` | `min_qty`, `max_qty` |
| | `max_notional` | `max_notional` (`px*qty`; a Polymarket market BUY's `qty` is the notional) |
| | `price_bounds` | `min_px`, `max_px` (limit orders) |
| | `price_sanity` | `price_ref_max_deviation_pct`, `price_ref_required`, `price_ref_max_age_ms` vs. `bba:{ex}:{symbol}` mid |
| Rate (60 s) | `rate_limit` | `default.max_orders_per_min` |
| | `account_rate_limit`, `account_notional_rate` | `account.max_orders_per_min`, `account.max_notional_per_min` |
| Stateful | `max_open_orders`, `max_open_notional` | per symbol, resting orders only |
| | `account_max_open_orders`, `account_max_open_notional` | whole exchange |
| | `max_position` | shares held + open BUYs + this order |
| | `max_exposure` | positions at mid (1.0 if unknown) + open BUYs |
| | `min_free_balance` | balance − unsettled BUY fills − open BUYs − this order |
| | `max_daily_spend` | BUY spend since 00:00 UTC + open BUYs |
| | `sync_stale`, `spend_unknown` | exchange state missing or older than `sync.max_staleness_secs` |

- **State.** One in-memory `LocalState`. An order holds its reservation from `admit`
  until there is evidence it is over: `Pending` → `Live` / finished, or
  `Unknown` after a timeout or 5xx (still counted). IOC / FOK orders never
  occupy the two open-order rules but count toward position, balance and
  spend. Orders refused by a stateless rule do not count toward the rate.
- **Reconcile** (Polymarket only, `sync.interval_secs`, default 5 s). Reads
  open orders, and when a rule needs them the balance, token balances and
  today's spend, then replaces the local figures. A snapshot only overrules
  what the executor knew before the snapshot's query was sent, so orders
  placed during a round survive it. Orders placed or cancelled outside the
  executor are picked up; after a restart the first round rebuilds the local state.
  A stateful refusal triggers one extra round first (`sync_before_reject`);
  orders refused together share that round.
- **User events** (not done: leave `sync.user_events_endpoint` unset; see
  `docs/pretrade.md` section 7). When set, the executor
  subscribes to the orderbook server's user PUB socket and applies
  `order_update` events: a cancelled or filled order is released within
  milliseconds, a fill is recorded, an order with an unknown outcome is
  located. An event never creates an order; orders placed elsewhere are
  still picked up by the next round. The endpoint is read at start-up only.
- **Stale state.** With `on_stale: reject` (default) stateful rules refuse
  orders while no fresh snapshot exists; cancels are never affected.
- **Kalshi** has no account reader: its stateful rules run on the executor's
  own bookkeeping, and `min_free_balance` cannot be used there.
- **Metrics.** `executor_pretrade_orders{exchange,state}`,
  `executor_pretrade_balance`, `executor_pretrade_last_sync_unix`,
  `executor_pretrade_sync_failures_total`,
  `executor_pretrade_user_events_total{exchange,effect}`,
  `executor_pretrade_rejections_total{rule}`. With `mode: observe` in
  `pretrade.yaml` nothing is refused: the order is sent and tracked, and the
  broken rule is reported as `executor_pretrade_would_reject_total{rule}`
  and a `pretrade_would_reject` audit row. Time spent in the gate:
  `executor_pretrade_admit_seconds`, `executor_pretrade_settle_seconds`.

The boot-time `ops::reconcile::reconcile_one` is separate: it compares the
idempotency registry with the exchange and only logs.

## Dead-man-switch

Not implemented as a client-heartbeat timer.

- **ZMQ `heartbeat` action** — both REST clients return a static
  `HeartbeatAck { next_due_ms: u64::MAX }`. Nothing tracks missed heartbeats;
  there is no automatic `cancel_all` and no `risk:kill_switch` write.
- **Redis `executor:backend_heartbeat`** — the only dead-man path. Stale >30s
  sets `deadman_engaged`, which blocks new orders through `is_blocked()` and
  cancels nothing. No process writes the key, so it never engages.

## Tests

```bash
cargo test -p pretrade                                  # config schema, rules, local book (no I/O)
cargo test -p executor                                  # unit + ZMQ round-trip
cargo test -p executor --features integration_tests     # live Kalshi + live Polymarket CLOB, real funds (creds required)
```
