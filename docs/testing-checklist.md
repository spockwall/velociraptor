# Manual / agent testing checklist

The checks `cargo test` cannot cover: those that need a real exchange, real credentials, a running process, or a person to read the result. After a change to the executor, pre-trade, credentials or deployment, run the items that apply.

The items are split by one question: does an order reach the exchange?

- **A. No real funds.** No order leaves the executor. Some items still need real credentials, for reads only.
- **B. Real funds.** Orders reach the exchange and the account needs a balance. Split again into orders that do not fill (B1, costs nothing) and orders that must fill (B2, costs money).

The "Last result" column records the date and outcome of the last actual run; "Not run" means the item was never verified this way. Background: `docs/pretrade.md`, sections 6 and 8.

## 0. Prerequisites

### 0.1 Run the automated tests first

All of these must pass before any manual check; otherwise the manual results mean nothing.

```bash
cargo build --workspace --all-targets
cargo test -p pretrade -p protocol -p configs -p backend
cargo test -p executor --lib --test pretrade --test pipeline --test zmq_roundtrip
(cd frontend && npx tsc --noEmit)
```

### 0.2 Local test environment

Manual checks use a local binary. The running `velociraptor-*` containers are not touched.

- **Redis.** A separate container, so the real Redis is unaffected.
  `docker run -d --name vr-test-redis -p 127.0.0.1:6399:6379 redis:7-alpine`
- **Config.** Copy `configs/dev/config.yaml` to a temporary directory and change three things: `redis.url` to `redis://127.0.0.1:6399`; `executor.router_endpoint` and `metrics_addr` to unused ports (e.g. 5597 / 5598); `audit_dir` and `logging.dir` to the temporary directory.
- **`pretrade.yaml`.** Put it next to that config; the executor reads it from there.
- **Start.** `./target/release/executor --config <tmp>/config.yaml --credentials credentials/dev/polymarket.yaml`
- **Hot reload.** `docker exec vr-test-redis redis-cli SET executor:reload_config 1`
- **Observe.** `curl http://127.0.0.1:5598/metrics | grep executor_pretrade`, the executor log, the CSV files under `audit_dir`.
- **Finish.** Stop the executor; `docker rm -f vr-test-redis`.

The helper scripts of earlier runs (sending orders, placing and cancelling outside the executor, forwarding the user channel to ZMQ) lived in a session's temporary directory and are not in the repository. They must be rewritten, or first moved into `scripts/`.

### 0.3 Connectivity

Polymarket and Kalshi must be reachable (currently through a VPN). Check first:

```bash
curl -s -o /dev/null -w "%{http_code}\n" https://clob.polymarket.com/time     # expect 200
```

## A. No real funds

### A1. Start-up and credentials

| # | Item | How | Expected | Last result |
|---|---|---|---|---|
| A1.1 | A complete API key starts | Start with the existing dev credentials | Log has `polymarket: using stored API credentials`; no request to `POST /auth/api-key` | 2026-12-08 passed (all three parts required) |
| A1.2 | Missing `passphrase` stops | Copy the credentials file and delete `passphrase` | Start-up fails, message contains `missing passphrase`, prints no value, creates no key | Not run (unit test only) |
| A1.3 | A placeholder counts as missing | `passphrase: "<your-passphrase>"` | Same | Not run (unit test only) |
| A1.4 | `api_key` is not a UUID | Replace it with any string | Start-up fails, message contains `not a UUID` | Not run (unit test only) |
| A1.5 | Key refused by the exchange | Change one character of `secret` | Start-up fails, message contains `could not be verified` | Not run |
| A1.6 | Message when the exchange is unreachable | Start with the VPN off | Start-up fails, message says to check the connection first | Not run |
| A1.7 | Read-only mainnet tests | `cargo test -p executor --test polymarket_mainnet --test kalshi_mainnet` (without `--features` only the reads run) | All pass | 2026-12-07 passed; a later run failed because the exchange was unreachable |

For A1.2–A1.5 use a copy. Do not edit `credentials/dev/polymarket.yaml`.

### A2. Loading `pretrade.yaml`

| # | Item | How | Expected | Last result |
|---|---|---|---|---|
| A2.1 | An exchange entry is missing | `enabled: true` without `kalshi` | Executor does not start: `exchanges: no entry for kalshi` | 2026-12-07 passed |
| A2.2 | Misspelt field | Start with a file containing `max_qtty` | Executor does not start, message contains `unknown field` | Not run (hot-reload variant: A2.4) |
| A2.3 | File does not exist | Delete `pretrade.yaml`, then start | Starts, log has a warning, the gate does nothing | Not run (integration test only) |
| A2.4 | Hot reload of an invalid file | While running, misspell a field or remove `polymarket`, then reload | Refused; audit has `pretrade_reload_failed`; previous limits stay | 2026-12-08 passed |
| A2.5 | The two shipped files | Start once with `configs/prod/pretrade.yaml`, once with `configs/dev/pretrade.yaml` | Both start; the prod log shows `enabled=true` | Not run (unit test of loading only) |
| A2.6 | Unknown `mode` | `mode: shadow` | Executor does not start | Not run (unit test only) |

### A3. Rules that refuse before sending

These rules refuse before the order is sent, so no funds are needed. For each, confirm that no new order is on the exchange and that the answer is `pretrade_rejected` with the right `rule`.

| # | Item | Setting | Order sent | Expected `rule` | Last result |
|---|---|---|---|---|---|
| A3.1 | Quantity | `max_qty: 5` | qty 6 | `qty_bounds` | Not run (integration test only) |
| A3.2 | Notional | `max_notional: 1` | 5 @ 0.5 | `max_notional` | Not run |
| A3.3 | Price range | `min_px: 0.1` | 5 @ 0.01 | `price_bounds` | Not run |
| A3.4 | Side | `allowed_sides: [buy]` | SELL | `allowed_sides` | Not run |
| A3.5 | Tif | `allowed_tifs: [GTC]` | IOC | `allowed_tifs` | Not run |
| A3.6 | Rate | `max_orders_per_min: 0` | Any | `rate_limit` | Not run |
| A3.7 | Zero open orders | `max_open_orders: 0` | GTC | `max_open_orders` | Not run |
| A3.8 | Insufficient balance | `account.min_free_balance: 100000` | BUY | `min_free_balance`; `available` in the detail matches the exchange balance | 2026-12-08 passed (`min_free_balance: 1000`) |
| A3.9 | Reference price deviation | `price_ref_max_deviation_pct: 20`; Redis holds `bba` for the token | A price more than 20% from the mid | `price_sanity` | Not run (needs `orderbook_server` writing `bba`) |
| A3.10 | No reference price | Add `price_ref_required: true`; no `bba` in Redis | Any limit order | `price_sanity`: `no reference price` | Not run |
| A3.11 | Stale reconcile data | `max_open_orders: 5`; start, let one round complete, switch the VPN off, wait past `max_staleness_secs` | GTC | `sync_stale`; a `cancel` is still forwarded (it fails on the connection, but not as `pretrade_rejected`) | Not run (integration test only) |

### A4. Control plane

| # | Item | How | Expected | Last result |
|---|---|---|---|---|
| A4.1 | Kill switch | `SET executor:kill_switch 1`, then send an order | `kill_switch`; a `cancel` still passes | Not run (pipeline test only) |
| A4.2 | Pause | `SET executor:pause 1`, then send an order | Refused; resumes when cleared | Not run (pipeline test only) |
| A4.3 | "Reload pretrade" in the frontend | Start backend and frontend, press the button on the Control page | Executor log has `reload_config triggered` | Not run (never clicked since the button and endpoint were renamed) |
| A4.4 | Backend `reload_pretrade` | Call the control API directly | Same; the old name `reload_risk` returns an error | Not run |
| A4.5 | `cancel_all` with nothing resting | `SET executor:cancel_all 1` | Each exchange answers count 0, no error | Not run |

### A5. Keep-warm (the part that sends no order)

| # | Item | How | Expected | Last result |
|---|---|---|---|---|
| A5.1 | A failed ping does not stop later pings | Log level `executor=debug`; after start-up switch the VPN off for two minutes, then on | While offline, one `keep-warm (order pool)` and one `keep-warm (sdk pool)` message every 20 s; they stop after recovery | Not run (the timeout has unit tests only) |
| A5.2 | A stuck request is cut off | Drop packets instead of resetting, e.g. firewall the CLOB's IP | Message is `no answer within 5 s`, and both connections keep reporting | Not run |

### A6. Deployment and documents

| # | Item | How | Expected | Last result |
|---|---|---|---|---|
| A6.1 | Builder image | `docker build -f Dockerfile.builder .` | Succeeds; the new crate `crates/pretrade` is included | Not run |
| A6.2 | The executor container starts | Rebuild the image, then start (confirm first; do not touch the running stack) | No restart loop on `unknown signature_type "deposit_wallet"`; the container can read `pretrade.yaml` | Not run; the running container is an old image and keeps restarting |
| A6.3 | Mermaid diagrams | Open `docs/pretrade.md` section 2 on GitHub or in an editor with a Mermaid preview | All six diagrams render and are readable | Not run (the syntax was never rendered) |
| A6.4 | Client compatibility | Check whether the trading engine and other clients match on `risk_rejected`, `reload_risk`, `partially_filled`, or the metric `executor_risk_rejections_total` | All use `pretrade_rejected`, `reload_pretrade`, `partiallyfilled`, `executor_pretrade_rejections_total` | Checked inside the repository; clients and dashboards outside it not checked |

## B. Real funds

### Rules

- **Use only the API key already in the credentials file.** Do not create or derive one.
- **Every B1 order is GTC BUY 5 shares @ 0.01** on a market whose ask is far above 0.01 (e.g. a `*-updown-1h-*` market that has not started, ask about 0.5). Cancel after each step.
- **At the end, confirm that the exchange shows 0 open orders** and that the balance equals the starting balance (B1) or matches the expected spend (B2).
- **B2 costs money.** Confirm the budget and the size of each order before running, and report the actual spend afterwards. The dev account has spent 4.83 pUSD in the first test round and 1.30 pUSD on 2026-12-08.
- **SELL tests are suspended.** Resuming them needs separate confirmation.

### B1. Resting orders that do not fill (no cost)

| # | Item | How | Expected | Last result |
|---|---|---|---|---|
| B1.1 | Open-order cap | `max_open_orders: 2`, place three | Third: `max_open_orders`, within a few ms | 2026-12-08 passed |
| B1.2 | A slot is freed by an outside cancel | Fill the cap, cancel one outside the executor, place at once | Passes (one reconcile before refusing, about 1 s) | 2026-12-08 passed |
| B1.3 | An outside order is counted | Place one outside the executor | After one `interval_secs` the `live` metric rises by 1 | 2026-12-08 passed |
| B1.4 | Cancel count | Cancel one, cancel it again, cancel an unknown id | `count` is 1, 0, 0 | 2026-12-08 passed |
| B1.5 | Rebuild after a restart | Leave one order resting, restart the executor | `live` is 1 before the first order | 2026-12-08 passed |
| B1.6 | `account.max_open_notional` | Set 0.08, place two | Second: `account_max_open_notional` | 2026-12-08 passed |
| B1.7 | `max_position` | Set 7, place two | Second: `max_position` | 2026-12-08 passed |
| B1.8 | `max_daily_spend` | Set to "spent today + 0.06" | First passes, second refused; `spent today` in the detail matches reality | 2026-12-08 passed (`max_daily_spend: 0.06` with nothing spent that day) |
| B1.9 | Hot reload that adds `max_daily_spend` | Add the limit while running, place at once | Reconciles first; does not pass on a spend of 0 | 2026-12-07 passed (before the refactor) |
| B1.10 | `enabled: false` | Reload to disabled, then place | Passes; the metrics do not track the order | 2026-12-08 passed |
| B1.11 | Order latency | All rules on, place six in a row | About 350–450 ms, same as without the gate | 2026-12-08 passed on a slower network (646–1322 ms after the first order; the gate itself takes at most 50 µs, see `docs/pretrade.md` 8.3) |
| B1.12 | Reconcile does not block orders | Place continuously for 12 s (across at least two rounds) | No order is delayed by a round; no new order is dropped by a snapshot | 2026-12-08 passed (10 orders over 12 s, slowest 842 ms) |
| B1.13 | A user event frees a slot | `interval_secs: 30`, `sync_before_reject: false`, `user_events_endpoint` set; fill the cap, cancel one outside | `live` drops by 1 within tens of ms | 2026-12-07 passed (36 ms); events came from a bridge script |
| B1.14 | A user event does not add an order | Same setup; place one outside | Not counted after 2 s; counted by the next round | 2026-12-07 passed |
| B1.15 | User events through the Rust parser | Run `orderbook_server` with this account's credentials; the executor subscribes to its `:5559` | Same as B1.13 | Not run (the running container uses other credentials). User events stay "not done" until this passes |
| B1.16 | First order after idling | Idle for more than two minutes, then place | About 0.4 s, not 1.5–1.8 s | 2026-12-07 passed (before keep-warm got its timeout and concurrency) |
| B1.17 | `tick_size` | First order on a token never traded, with `tick_size` | About 0.4 s; about 0.8–0.9 s without it | 2026-12-07 passed |
| B1.18 | `cancel_all` and `cancel_market` | Place several, run each once | Count equals the number actually cancelled; `live` returns to 0 | `cancel_market` 2026-12-08 passed; `cancel_all` (via Redis) not run |
| B1.19 | An order that times out | Cut the connection right after the request is sent | The order becomes `unknown` and keeps its slot; after recovery a round finds or releases it | Not run (hard to reproduce reliably; integration test only) |
| B1.20 | The executor in Docker | After A6.2, repeat B1.1–B1.5 against the container | Same as local | Not run |
| B1.21 | `mode: observe` | `max_open_orders: 2`, `mode: observe`; place three, cancel one outside, wait one round | All three are sent; `live` reads 3, then 2; `executor_pretrade_would_reject_total{rule="max_open_orders"}` is 1; audit has `pretrade_would_reject` | 2026-12-08 passed |
| B1.22 | Refusals share one reconcile round | Fill the cap, wait 2 s, send eight orders at once | All eight refused within about one round trip (not eight); the log shows one or two rounds | 2026-12-08 passed (eight refusals answered within 980 ms) |

### B2. Orders that must fill (costs money)

| # | Item | How | Expected | Last result |
|---|---|---|---|---|
| B2.1 | Position after a fill | A small BUY that fills | `position` rises at once by the filled shares; the exchange's figure follows after about 1.5 s; no double count beyond `fill_settle_secs` | 2026-12-08 passed (6 shares; read 12 for a moment inside `fill_settle_secs`, then 6) |
| B2.2 | Balance after a fill | Same, with `min_free_balance` on | `available` drops at once; after a round it equals the exchange balance | 2026-12-08 passed (31.8088 → 30.6088 at once → 30.5608, equal to the exchange) |
| B2.3 | Spend today after a fill | Same, with `max_daily_spend` on | `spent today` rises by the actual spend; unchanged after a restart | 2026-12-08 passed for one fill (0 → 1.2000); the fee is not included; restart not checked |
| B2.4 | `partiallyfilled` | A GTC order that fills in part | The ack's `status` is `partiallyfilled` (one word, no underscore); the order keeps its slot | Not run |
| B2.5 | A resting order filled by someone else | Place a GTC order near the market and wait for the fill | A round (or a user `UPDATE` event) frees the slot and books the fill | Not run; the real `UPDATE` event has never been captured |
| B2.6 | IOC / FOK | One of each | No open-order slot; the fill counts toward position, balance and spend | IOC 2026-12-08 passed (fill counted; an IOC with no match is answered 400 and releases its reservation); FOK not run |
| B2.7 | Market order | One market BUY | `qty` is treated as collateral; `max_notional` is judged on it | Not run |
| B2.8 | `max_exposure` | With a position held, set a value that just refuses | `max_exposure`; valued at the mid when `bba` exists, else at 1.0 | Not run (unit test only) |
| B2.9 | SELL | Sell held shares | SELL is not limited by the position, exposure, balance or spend rules; position drops afterwards | Not run; SELL tests are suspended |
| B2.10 | Kalshi rules | Place with a Kalshi account | Stateless and rate rules apply; stateful rules use the local record only (no reconcile) | Not run |
| B2.11 | A fill that fails on chain | Cannot be produced on purpose | Position and balance are corrected by the next round; daily spend is not reversed (conservative) | Cannot be tested; design statement only |

The dev wallet still holds shares bought in tests, all on markets that have ended: `btc-updown-15m-1796374800` 5.147, `xrp-updown-15m-1796612400` 5.68, `btc-updown-1h-1796673600` 5 (a resting order left behind by an interrupted run), and 6 on the `btc-updown-15m` market of 2026-12-08 05:25 UTC.

**Cancel before stopping.** A resting order left on the exchange fills when its market closes against it. End every run, including an interrupted one, with `cancel_market` or `cancel_all`, and confirm 0 open orders.

## Reporting

After each run, update the "Last result" of the items run with the date and outcome, and record:

- the commit tested, or the state of the working tree;
- the market and token used;
- the balance at the start and at the end, and the number of open orders at the end;
- the actual spend for B2;
- anything that differed from the expectation, with the log or audit excerpt.
