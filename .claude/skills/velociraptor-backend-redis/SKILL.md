---
name: velociraptor-backend-redis
description: Redis key schema written by orderbook_server and the Axum HTTP backend endpoints that read them. Use when working on the backend crate, Redis writes, or HTTP API.
---

# Velociraptor — Backend & Redis

## Redis keys (written by orderbook_server)

When `redis.enabled: true`, `orderbook_server` writes on every engine tick:

| Key pattern | Type | Contents |
|---|---|---|
| `ob:{exchange}:{slug}` | string | Latest full orderbook snapshot (msgpack) |
| `bba:{exchange}:{slug}` | string | Latest best-bid-ask (msgpack) |
| `snapshots:{exchange}:{slug}` | list | Recent snapshots, capped at `snapshot_cap` |
| `trades:{exchange}:{slug}` | list | Recent last-trade events, capped at `trade_cap` |
| `bbo:{exchange}:{symbol}` | string | Latest Binance Spot `@bookTicker` value + `msg_count` (msgpack `BookTickerLatest`). Sampled: overwritten every 100 ms, expires after 120 s. Only when `binance_spot.book_ticker: true` |
| `position:{exchange}:{symbol}` | string | Latest position (msgpack, from user channel) |
| `balance:{exchange}:{asset}` | string | Latest balance (msgpack, from user channel) |
| `events:fills` | list | Recent fill events, capped at `event_list_cap` |
| `events:orders` | list | Recent order updates, capped at `event_list_cap` |
| `system:metrics` | list | Host monitor samples (msgpack), capped 2880 ≈ 24h — written by the **backend** sampler, not orderbook_server (see "System monitor" below) |
| `system:error_logs` | list | Recent error-log entries (msgpack `LogEntry`), capped 2000 — written by the **backend** error-log tailer (see "Error logs" below) |
| `system:error_log_cursors` | hash | Tailer read cursor per service: field = service, value = `"{YYYY-MM-DD}:{byte_offset}"`. Lets the backend resume the daily `.error.log` in place across restarts |
| `pm:redeem:status` | string | Latest auto-redeem watcher status (JSON) — written by the **backend** redeem watcher (see "Polymarket auto-redeem watcher" below) |
| `pm:redeem:first_seen:{wallet}` | hash | field = position asset (token id), value = unix secs first seen redeemable. Persists the watcher's stuck timers across backend restarts |

`{slug}` is the STABLE identifier:
- Static exchanges (`binance`/`binance_spot`/`okx`/`hyperliquid`): exchange-native symbol (`btcusdt`, `BTC-USDT`).
- **Polymarket: `base_slug`** (e.g. `btc-updown-15m`) — NOT `asset_id`. Only the UP-side token is written; the down side is a mirror image and is dropped at the forward hook.
- **Kalshi: `series`** (e.g. `KXBTC15M`) — NOT `ticker`.

The rolling-market entry is overwritten by every snapshot, including across window rollovers. The current window's per-window identifier (`full_slug` for Polymarket, `ticker` for Kalshi) is carried inside the msgpack payload as `OrderbookSnapshot.full_slug: Option<String>` so subscribers can detect rollover from the payload without resubscribing.

All values are msgpack. Lists use `LPUSH + LTRIM` so index 0 = most recent.

Two write paths exist in `zmq_server/src/setup.rs` — picking the wrong one re-introduces an asset_id-keyed-storage bug:
1. `attach_redis(&mut engine, ...)` — generic hook keyed by `snap.symbol`. Attached ONLY to the **main engine** for static exchanges (`orderbook_server.rs:93`).
2. Per-window forward hook inside `spawn_polymarket_window` / `spawn_kalshi_window` — writes inline, keyed by `base_slug` / `series`. `attach_redis` is deliberately NOT called on per-window engines.

For Polymarket/Kalshi label/index/series keys see those skills (window lifecycle owns them).

## Config

```yaml
redis:
  enabled: true
  url: "redis://127.0.0.1:6379"
  snapshot_cap: 100     # per-symbol cap
  trade_cap: 1000
  event_list_cap: 5000  # events:fills / events:orders
```

Caps are per-key, not global. Memory scales with number of live keys.

Start Redis: `docker compose up redis -d`.

## HTTP backend (Axum)

Lightweight server that reads the Redis keys and exposes them as JSON.

```bash
cargo run --bin backend --release -- --config configs/dev/config.yaml
```

| Method | Path | Description |
|---|---|---|
| `GET` | `/health` | `{"ok": true}` |
| `GET` | `/api/orderbook/:exchange/:symbol` | Latest full snapshot |
| `GET` | `/api/bba/:exchange/:symbol` | Latest BBA |
| `GET` | `/api/bbo/:exchange/:symbol` | Latest real-time best bid/ask from `@bookTicker` (`{ticker, msg_count}`); `binance_spot` only |
| `GET` | `/api/snapshots/:exchange/:symbol?limit=N` | Recent N snapshots (default 20) |
| `GET` | `/api/trades/:exchange/:symbol?limit=N` | Recent N trades (default 20) |
| `GET` | `/api/polymarket/markets` | Live Polymarket windows — see `velociraptor-polymarket` |
| `GET` | `/api/kalshi/markets` | Live Kalshi windows — see `velociraptor-kalshi` |
| `GET` | `/api/monitor` | Live host CPU / memory / disk + systemd unit status (no Redis read) |
| `GET` | `/api/monitor/history?limit=N` | Recent monitor samples, newest-first (default 720, max 2880) |
| `GET` | `/api/logs/errors?limit=N` | Recent error-log entries across all services, newest-first (default 200, max 2000) |
| `GET` | `/api/pm/redeem-status` | Latest Polymarket auto-redeem watcher status (404 until first poll / when disabled) |

`:exchange` matches lowercase enum name (`binance`, `binance_spot`, `okx`, `polymarket`, `hyperliquid`, `kalshi`). `:symbol` is the stable slug: exchange-native symbol for static exchanges, **`base_slug` for Polymarket**, **`series` for Kalshi**.

Missing keys → `{"error": "..."}` with status `404`. Decode errors → `500`.

Examples:

```bash
curl http://localhost:3000/health
curl http://localhost:3000/api/bba/binance/btcusdt
curl http://localhost:3000/api/bbo/binance_spot/btcusdt
curl http://localhost:3000/api/orderbook/binance/btcusdt
curl "http://localhost:3000/api/snapshots/binance/btcusdt?limit=10"
curl "http://localhost:3000/api/trades/binance_spot/btcusdt?limit=5"

# Rolling markets — use base_slug / series, NOT asset_id / ticker:
curl http://localhost:3000/api/orderbook/polymarket/btc-updown-15m
curl "http://localhost:3000/api/trades/polymarket/btc-updown-15m?limit=5"
curl http://localhost:3000/api/orderbook/kalshi/KXBTC15M
```

`/api/polymarket/markets` returns one row per (asset_id, side); callers wanting one card per market filter `side === "up"` client-side. `expire_label` in `backend/src/routes/markets.rs` only drops the label hash + index-set membership — ob/bba/snapshots/trades are reused across rollovers, so they're NOT torn down per label.

## System monitor

`backend/src/routes/monitor.rs::sample_loop` is a background task spawned by `bin/backend.rs`. Every 30s it collects a `MonitorStatus` (host CPU/mem/disk via the `sysinfo` crate + systemd unit state via `systemctl show`) and:

- LPUSH-es it (msgpack) onto the capped Redis list `system:metrics` (`keys::System::METRICS`, cap 2880 ≈ 24h),
- appends it as one JSON line to `{logging.dir}/system/YYYY-MM-DD.log` (durable record; Redis is volatile + capped).

`GET /api/monitor/history` reads the Redis list back; the frontend Monitor page charts CPU / memory / busiest-disk % over time (recharts `LineChart`). systemd units queried mirror `deploy/systemd/velociraptor.target`; on a host without systemd each unit reports `active_state: "unknown"` so the page still renders.

## Error logs

`backend/src/routes/logs.rs::tail_loop` is a second background task spawned by `bin/backend.rs`. Each binary writes a daily-rotating `{logging.dir}/{service}/{YYYY-MM-DD}.error.log` (WARN+ only) via `libs::logging::init_logging`; the frontend can't reach the box, so the backend tails those files and republishes new lines through Redis.

Every 5s, for each watched service (`backend`, `server`, `executor`, the four recorders/fetchers — see `SERVICES` in `logs.rs`) it:

- reads today's `.error.log` from the **cached cursor** (`(date, byte_offset)` in the Redis hash `system:error_log_cursors`, one field per service),
- parses each new line best-effort into a `LogEntry { service, ts, level, target, raw }` (`raw` always holds the original; structured fields fill in when the line matches tracing's text format),
- LPUSH-es them onto the capped list `system:error_logs` (cap 2000),
- writes the advanced cursor back.

Caching the cursor in Redis (not just memory) means a backend restart resumes in place instead of re-emitting the whole file. The cursor's **date** component is what makes daily rotation correct: when the day rolls over the file name changes, the cached date no longer matches today, so the new file starts at offset 0. A fresh deployment (no cursor) starts at the *end* of today's file so it doesn't dump a day of history on the first tick. Only complete (newline-terminated) lines are consumed, so a half-written final line is re-read whole next tick. `GET /api/logs/errors` just reads the list back — cheap and not cursor-consuming, so any number of frontend clients can poll it. The frontend Logs page renders it as a filterable (per-service) table.

## Polymarket auto-redeem watcher

`backend/src/routes/redeem.rs::watch_loop` is a third background task spawned by `bin/backend.rs`. Polymarket normally auto-redeems winning positions within a few minutes of resolution (observed ~2 min on updown markets); when their pipeline breaks, winning shares sit unconverted. Every `poll_secs` the watcher hits the public Data API v2 (`/v2/positions?user={w}&status=REDEEMABLE`, following `pagination.next_cursor`) for each watched wallet and:

Data API v1 (`/positions`) was retired on 2026-11-02 and returns `410`; v2 wraps rows in `data` and uses snake_case (`token_id`, `current_size`, `current_price`). The status blob keeps the old key names (`asset`, `size`, `cur_price`). The wallet-explorer routes in `pmexplorer.rs` use v2 as well (`/v2/positions`, `/v2/trades`, `/v2/activity`, `/v2/value`, `/v2/user-pnl`, `/v2/holders`, `/v2/leaderboard`; the separate `lb-api` and `user-pnl-api` hosts are retired too) and translate the responses back to the v1 camelCase shapes the frontend types describe.

- times each **winning** redeemable position (`current_value >= min_value_usd`) via the per-wallet hash `pm:redeem:first_seen:{wallet}` — persisted so restarts don't reset the clocks. Losing positions are also `redeemable: true` upstream but worth $0 and never auto-redeemed, so they're excluded by the value filter (never alert);
- ERROR-logs once per stuck episode when a position stays redeemable past `alert_after_secs` (default 900) — this lands in `backend/{day}.error.log`, gets tailed onto `system:error_logs`, and shows on the frontend Logs page;
- INFO-logs and drops the timer when a position leaves the redeemable set (auto-redeem caught up, or manual redeem);
- writes the full status blob (JSON, per-wallet `stuck_count` / `stuck_value_usd` / positions with `waiting_secs`) to `pm:redeem:status`, read by `GET /api/pm/redeem-status`;
- on a data-api fetch failure, skips the reconcile for that wallet (timers kept, nothing cleared) and reports `{ok: false, error}` in the status.

Wallets watched = `backend.redeem_watch.wallets` (config) + the credentials wallet from `--polymarket-credentials` (env `POLYMARKET_CREDENTIALS_FILE`, default `credentials/dev/polymarket.yaml`): `funder` — the **proxy wallet** the data-api keys positions by — falling back to `address`. No credentials and no configured wallets → the watcher logs and doesn't start.

```yaml
backend:
  redeem_watch:
    enabled: true
    poll_secs: 60
    alert_after_secs: 900   # stuck threshold; healthy auto-redeem clears in ~2 min
    min_value_usd: 1.0      # ignore losing/dust positions
    wallets: []             # extra proxy wallets besides the credentials one
```

## Backend heartbeat

Backend writes `executor:backend_heartbeat` unix-secs every 5s. Executor's dead-man fires if stale >30s — see `velociraptor-executor`.

## Kalshi portfolio proxy (`/api/kalshi/portfolio/:section`)

Authenticated read-only proxy to Kalshi's portfolio REST API — the backend
signs each request (RSA-PSS via `credentials::kalshi`, signature covers only
the bare path so the query string is forwarded untouched) and returns
Kalshi's JSON verbatim. Handler: `backend/src/routes/kalshi_portfolio.rs`.

Sections → Kalshi paths: `balance`, `fills`, `positions`, `settlements`,
`deposits`, `withdrawals` → `/portfolio/<section>`; `target-allocation` →
`/portfolio/target_balance_allocation`.

Credentials: `--kalshi-credentials` (env `KALSHI_CREDENTIALS_FILE`, default
`credentials/dev/kalshi.yaml`). Absent file/section → routes answer 503,
startup still succeeds. Unknown section → 404.

Frontend: `/profile/kalshi` (KalshiPortfolio.tsx) renders it; a
ProfileToggle switches between `/pm-explorer` (Polymarket) and this page.
