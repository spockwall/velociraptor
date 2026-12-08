# Pre-trade gate

The pre-trade gate is the only place in the executor where an order is refused on trading grounds. This document describes its design, its configuration, the exchange behaviour it relies on, and what has and has not been verified.

One example is used throughout: Polymarket with `max_open_orders: 2`, and resting orders of the form GTC BUY 5 shares @ 0.01.

**Status**

| Part | Status |
|---|---|
| Rules, local state, order-path gate | Done |
| Reconcile against the exchange over REST (Polymarket) | Done, verified live |
| `mode: observe` | Done, verified live |
| User events (push updates from the user channel) | **Not done** — see section 7 |
| Kalshi reconcile | Not implemented; Kalshi rules run on local records only |

## 1. Problem

A limit such as `max_open_orders: 2` needs to know how many orders are open. Counting the requests the executor sent is not enough, because the count drifts in four ways:

- a resting order fills later;
- an order is placed or cancelled outside the executor;
- a request times out, and it is unknown whether the exchange accepted it;
- the executor restarts and its count returns to zero.

The design therefore has two halves. The **gate** records what the executor itself did, on the order path, with no network request. The **sync** reads the exchange in the background and corrects that record.

## 2. Architecture

### 2.1 Where the code lives

The split follows one question: does the code do I/O?

| Location | Responsibility | I/O |
|---|---|---|
| `crates/pretrade/` | Config schema, the local record (`LocalState`), the rules | None |
| `executor/src/pretrade/gate.rs` | The gate on the order path: `admit`, `settle`, `on_cancel` | Redis read for a reference price |
| `executor/src/pretrade/sync/` | Reads the exchange and merges the result into `LocalState` | REST; ZMQ for user events |

```
crates/pretrade/src/
  configs/        schema of pretrade.yaml (section 3)
  state/          the local record
    order.rs        TrackedOrder, OrderState: one order
    account.rs      Account, FillDelta: one exchange account
    local_state.rs  LocalState and the life cycle of an order in it
    aggregates.rs   totals the stateful rules read (open orders, exposure, free balance)
    rates.rs        rolling rate windows
  rules/          every rule is a pure function; each group has one `check`
    mod.rs          Rejection
    order.rs        OrderSize, ReferencePrice, size_order, rests
    stateless.rs    sides, kinds, tifs, quantity, notional, price
    rate.rs         orders and notional per rolling minute
    stateful.rs     open orders, position, exposure, balance, daily spend
  utils/          Validate trait and range checks

executor/src/pretrade/
  mod.rs          Pretrade: builds the Ledger and the AccountSync
  gate.rs         admit / settle / on_cancel
  ledger.rs       Ledger: the active PretradeConfig and the one LocalState, one lock each
  reference.rs    reference_price: mid of the best bid and ask, from Redis
  sync/
    mod.rs        AccountSync: covers, synced_at, look_up_later
    source.rs     trait AccountSource: what is read from an exchange
    round.rs      one reconcile round, the loop, follow-up look-ups
    snapshot.rs   apply_snapshot: how a snapshot is merged (section 5), no I/O
    feed.rs       user-event subscriber (section 7)
    events.rs     apply_order_event (section 7), no I/O
```

Consequences of this split:

- `crates/pretrade` has no notion of an exchange client, a snapshot or an event, so its tests run without the executor.
- The gate and the sync share only the `Ledger`. Both write through the same lock, so a check and the reservation it leads to are one step.
- The gate calls the sync in three places only: `covers` (is this exchange reconciled), `sync_newer_than` (one round before a stateful refusal), `look_up_later` (ids a cancel reported as already gone).
- Inside `sync/`, I/O (`round.rs`, `feed.rs`) is separate from the merge logic (`snapshot.rs`, `events.rs`); the unit tests are on the latter.

### 2.2 Overview

Arrows show the direction of data. The dashed path is the user-event path, which is not done (section 7).

```mermaid
flowchart TB
    TE["Trading engine (Python)"]
    REDIS[("Redis<br/>bba:{ex}:{symbol}")]

    subgraph EX["executor"]
        GW["Gateway (ZMQ ROUTER)"]
        HR["Executor::handle_request<br/>1 decode · 2 audit · 3 idempotency · 4 kill / pause"]
        DISP["6 dispatch<br/>RestOrderClient"]

        subgraph PT["gate (executor/src/pretrade/gate.rs)"]
            ADMIT["5 admit<br/>stateless → rate → stateful rules"]
            SETTLE["7 settle / on_cancel"]
        end

        LS[("Ledger: LocalState (one mutex)<br/>orders · tombstones · rate windows<br/>balance · positions · spend today · synced_at")]

        subgraph AS["sync (executor/src/pretrade/sync)"]
            SYNC["reconcile loop<br/>every interval_secs"]
            EVT["user events thread<br/>(not done)"]
            SRC["AccountSource (read only)"]
        end
    end

    OBS["orderbook_server<br/>user PUB :5559"]

    subgraph PM["Polymarket"]
        PMO["CLOB REST: orders<br/>POST /order · DELETE /order · DELETE /cancel-*"]
        PMQ["CLOB REST: queries<br/>GET /data/orders · /data/order · /data/trades · /balance-allowance"]
        PMW["CLOB user channel<br/>WebSocket /ws/user"]
        PMD["Data API<br/>/v2/positions"]
    end

    TE <-->|"OrderRequest / OrderResponse<br/>(ZMQ DEALER)"| GW
    GW --> HR
    HR --> ADMIT
    REDIS -->|"reference price"| ADMIT
    ADMIT -->|"reserve"| LS
    ADMIT -->|"pass"| DISP
    DISP -->|"request"| PMO
    PMO -->|"ack / error"| DISP
    DISP --> SETTLE
    SETTLE -->|"fills, release"| LS

    SYNC -->|"queries"| SRC
    SRC --> PMQ
    SRC -->|"every 60th round"| PMD
    SYNC -->|"apply_snapshot"| LS

    PMW -.->|"order events"| OBS
    OBS -.->|"ZMQ SUB<br/>user.polymarket.order_update"| EVT
    EVT -.->|"apply_order_event"| LS
```

Three paths write to `LocalState`. Each holds the mutex only while applying a result:

| Path | Trigger | Writes | Sends requests |
|---|---|---|---|
| Order path (`admit` / `settle` / `on_cancel`) | Every request | Reservations, fills, releases, rates | No (one exception, section 2.3) |
| Reconcile loop | Every `interval_secs` | Open orders, balance, positions, spend today | Yes, off the order path |
| User events thread (not done) | Every `order` event | Fills and endings of tracked orders | No |

### 2.3 Placing an order

```mermaid
sequenceDiagram
    participant TE as Trading engine
    participant HR as handle_request
    participant PT as pretrade
    participant LS as LocalState
    participant PM as Polymarket

    TE->>HR: Place
    Note over HR: 2 audit, 3 idempotency, 4 kill / pause
    HR->>PT: 5 admit
    Note over PT: stateless rules (no lock; reads Redis bba if a reference price is needed)
    PT->>LS: lock
    Note over PT,LS: record rate → rate rules → health + stateful rules
    PT->>LS: reserve (Pending)
    LS-->>PT: unlock
    PT-->>HR: Reservation
    HR->>PM: 6 dispatch (POST /order)
    PM-->>HR: ack / error
    HR->>PT: 7 settle
    PT->>LS: fills into positions and spend; Pending → Live / finished / Unknown
    Note over HR: registry, audit, idempotency stash
    HR-->>TE: OrderResponse
```

The rate rules, the stateful rules and the reservation run under one lock. Ten concurrent orders against `max_open_orders: 2` therefore cannot pass together.

A request may hold several orders (`PlaceBatch`); each is a *leg*. `admit` returns a `Reservation` with one slot per leg, and `settle` matches the i-th result of the exchange to the i-th leg. A failing leg releases the legs reserved before it.

When a rule refuses:

```mermaid
flowchart TD
    A["5 admit"] --> B{"stateless and rate rules<br/>pass?"}
    B -- no --> R1["PretradeRejected<br/>nothing reserved, no reconcile"]
    B -- yes --> C{"stateful rules<br/>pass?"}
    C -- yes --> OK["reserve → 6 dispatch"]
    C -- no --> D{"sync_before_reject on, and<br/>last snapshot older than 1 s?"}
    D -- no --> R2["PretradeRejected"]
    D -- yes --> S["one reconcile round (2.5)"]
    S --> E{"check again with<br/>the new state"}
    E -- pass --> OK
    E -- still fails --> R2
```

The extra round exists because a stateful refusal may rest on stale state: in the running example, an order cancelled outside the executor still occupies a slot locally. Two properties bound its cost:

- A snapshot younger than 1 s would show the same thing, so no round is run then. Under sustained refusals the reconcile rate rises from one round per `interval_secs` to at most about one per second.
- Orders refused together share one round. A caller that waited for its turn while a round started after its own refusal was applied uses that round (`AccountSync::sync_newer_than`).

Orders that pass are never delayed by this.

`settle` decides what happens to the reservation:

| Response | Change in `LocalState` |
|---|---|
| Ack, GTC / GTD, `new` or `partiallyfilled` | Record the fill → `Live` (stores `exchange_oid`) |
| Ack, IOC / FOK, or already `filled` | Record the fill → finished; id into tombstones |
| 4xx, or refused by the executor's own gates | Reservation removed |
| Timeout, disconnect, 5xx | → `Unknown`; keeps its slot |

A definitive rejection (4xx) is not kept in the idempotency cache, so the same `client_oid` may be sent again.

### 2.4 Cancelling

```mermaid
sequenceDiagram
    participant TE as Trading engine
    participant HR as handle_request
    participant PM as Polymarket
    participant PT as pretrade / LocalState

    TE->>HR: Cancel
    Note over HR: does not pass admit; a cancel is never refused
    HR->>PM: 6 dispatch (DELETE /order)
    PM-->>HR: canceled and not_canceled
    HR->>PT: on_cancel
    Note over PT: ids in canceled: finished, into tombstones
    Note over PT: ids in not_canceled: finished, queued for a look-up
    HR-->>TE: CancelCount (count = number of ids in canceled)
```

An id in `not_canceled` was already gone (filled, or cancelled elsewhere). The next reconcile round reads `GET /data/order/{id}` for its final filled size and books the difference into position and daily spend.

Cancelling an order that does not exist returns `count: 0`; it is not an error.

### 2.5 One reconcile round

One round runs per exchange at a time. The round `admit` triggers takes the same path.

```mermaid
sequenceDiagram
    participant ST as AccountSync
    participant SRC as AccountSource (Polymarket)
    participant LS as LocalState

    ST->>LS: read which symbols, balance and spend are needed (lock, unlock)
    Note over ST: t0 = now

    rect rgb(240, 240, 240)
        Note over ST,SRC: no lock is held during the queries; the order path runs as usual
        ST->>SRC: open_orders (GET /data/orders, all pages)
        ST->>SRC: collateral_balance (GET /balance-allowance)
        ST->>SRC: token_balance × N (GET /balance-allowance, per token)
        ST->>SRC: held_positions (Data API, every 60th round)
        ST->>SRC: spend_since (GET /data/trades, first round of the day)
        SRC-->>ST: results. If any query fails the round is void and LocalState is unchanged
    end

    ST->>LS: apply_snapshot(t0) (lock)
    Note over LS: rules in section 5; finally synced_at = t0 (unlock)

    ST->>SRC: ids to look up: order(id) (GET /data/order/{id})
    SRC-->>ST: final filled size
    ST->>LS: book the fills (lock, unlock)
    Note over ST: audit pretrade_reconcile (when something changed), metrics
```

All reads are REST calls. The balance is read only when a rule needs it (`min_free_balance`), positions only for `max_position` / `max_exposure`, and today's spend only for `max_daily_spend`.

The lock is a `std::sync::Mutex` and is never held across an `await`. A round therefore blocks the order path only while `apply_snapshot` runs in memory.

### 2.6 Configuration and control

```mermaid
flowchart LR
    OP["operator"]
    YAML["pretrade.yaml"]
    RD[("Redis")]
    CW["control watcher (250 ms)"]
    LOAD["load_pretrade_config"]
    CFG["active config"]
    FAIL["previous config kept<br/>audit: pretrade_reload_failed"]
    CA["cancel_all (each exchange)"]
    OC["pretrade.on_cancel<br/>releases the cancelled ids"]

    OP -->|"edit"| YAML
    YAML -->|"loaded at start-up<br/>(invalid: executor does not start)"| CFG
    OP -->|"SET executor:reload_config 1"| RD
    OP -->|"SET executor:cancel_all 1"| RD
    RD --> CW
    CW -->|"reload"| LOAD
    YAML -.->|"read again"| LOAD
    LOAD -->|"valid: replaces config, LocalState kept"| CFG
    LOAD -->|"invalid"| FAIL
    CW -->|"cancel_all"| CA --> OC
```

The kill switch, pause and dead-man switch are not part of pre-trade. They live in `executor/src/control/mod.rs` (`ControlState::is_blocked`), are read from Redis every 250 ms, and are checked at step 4, before `admit`. Cancels pass them.

## 3. Configuration

The gate reads `pretrade.yaml` from the directory of the executor's `--config` file. The complete, loadable example is `configs/dev/pretrade.yaml`.

```yaml
enabled: true                    # false: the module does nothing
mode: enforce                    # observe: track and report, refuse nothing
sync:
  enabled: true
  interval_secs: 5
  max_staleness_secs: 15
  on_stale: reject               # reject | allow
  unknown_grace_secs: 10
  fill_settle_secs: 3
  sync_before_reject: true
  # user_events_endpoint: "tcp://127.0.0.1:5559"   # not done, leave unset
exchanges:
  polymarket:
    account:                     # the whole exchange
      max_orders_per_min: 60
      max_notional_per_min: 500
      max_open_orders: 20
      max_open_notional: 500
      max_exposure: 1000
      min_free_balance: 10
      max_daily_spend: 2000
    default:                     # every symbol
      min_qty: 5
      max_qty: 100
      max_notional: 500
      min_px: 0.01
      max_px: 0.99
      allowed_sides: [buy, sell]
      allowed_kinds: [limit, market]
      allowed_tifs: [GTC, IOC, FOK]
      price_ref_max_deviation_pct: 20
      price_ref_required: false
      price_ref_max_age_ms: 5000
      max_orders_per_min: 30
      max_open_orders: 10
      max_open_notional: 200
      max_position: 500
    symbols:                     # one symbol: listed fields replace `default`
      "2174263314...836455":
        max_qty: 50
        allowed_sides: [buy]
  kalshi: {}                     # listed on purpose, nothing enforced
```

### 3.1 Loading

- **Every limit is optional.** A limit that is left out is not enforced. A symbol entry replaces `default` field by field.
- **Unknown keys fail the load** (`deny_unknown_fields`). A misspelt `max_qtty` would otherwise silently switch the rule off.
- **`exchanges` is keyed by `protocol::ExchangeName`**, so a misspelt exchange fails the load. Symbol keys are the order's `symbol` string (token id or ticker); they must be non-empty with no surrounding whitespace.
- **Coverage check.** While `enabled` is true, every exchange the executor holds a client for must have an entry (`PretradeConfig::ensure_covers`). An exchange left out would trade with no limits, which cannot be told apart from a typo. To trade an exchange with no limits on purpose, write an empty entry: `kalshi: {}`.
- **Validation.** Each config struct implements `Validate::validate(&self, at: &str)`, where `at` is the YAML path. Errors therefore name the key, e.g. `exchanges.kalshi.symbols.T.max_qty: must be a non-negative number, got -1`.
- **A file that does not load** stops the executor at start-up. On a hot reload the previous limits stay and `pretrade_reload_failed` is audited.

### 3.2 `enabled` and `mode`

| Setting | Rules run | Orders tracked | Sync runs | Rule-breaking order |
|---|---|---|---|---|
| `enabled: false` | No | No | No | Sent |
| `enabled: true`, `mode: enforce` | Yes | Yes | Yes | Refused |
| `enabled: true`, `mode: observe` | Yes | Yes | Yes | Sent and reported |

`enabled` is not a single switch in the code. Each entry point reads the active config: `admit` returns an empty reservation, the reconcile loop sleeps without sending requests, and user events are ignored. Because the config is read on every call, a hot reload switches the module on or off without a restart.

`mode: observe` exists to compare the local state with the exchange without holding any order back. A rule-breaking order is reported in three places:

- log: `pretrade (observe): order breaks a rule, sent anyway`;
- audit: `pretrade_would_reject`;
- metric: `executor_pretrade_would_reject_total{rule}`.

In `observe` the gate never waits for the extra reconcile round of section 2.3. The reported verdicts can therefore outnumber what `enforce` would refuse.

### 3.3 Rules

The three groups run in this order. A rule whose limit is unset passes.

| Group | Rule name | Limit |
|---|---|---|
| Stateless | `allowed_sides`, `allowed_kinds`, `allowed_tifs` | Same-named fields |
| Stateless | `qty_bounds` | `min_qty`, `max_qty` |
| Stateless | `max_notional` | `max_notional` |
| Stateless | `price_bounds` | `min_px`, `max_px` |
| Stateless | `price_sanity` | `price_ref_max_deviation_pct`, `price_ref_required`, `price_ref_max_age_ms` |
| Rate | `rate_limit` | `default.max_orders_per_min` |
| Rate | `account_rate_limit`, `account_notional_rate` | `account.max_orders_per_min`, `account.max_notional_per_min` |
| Stateful | `max_open_orders`, `max_open_notional` | Per symbol |
| Stateful | `account_max_open_orders`, `account_max_open_notional` | Per exchange |
| Stateful | `max_position` | Per symbol |
| Stateful | `max_exposure`, `min_free_balance`, `max_daily_spend` | Per exchange |
| Gate | `sync_stale` | No fresh snapshot while `on_stale: reject` |
| Gate | `spend_unknown` | Today's spend not yet read from the exchange |
| Gate | `unconfigured_exchange` | The exchange has no entry; cannot occur for an exchange the executor trades on (section 3.1) |

Each rule is a pure function: it takes its limit and the figures it needs and returns `Ok(())` or a `Rejection { rule, detail, is_stateful }`. `is_stateful` decides whether the gate reconciles once before the refusal stands.

Definitions that are not obvious from the name:

- **Order size.** A limit order is `qty` shares at `px`. A Polymarket market BUY carries collateral in `qty`; its share count follows from the price, else the reference price, else 0.01. An IOC / FOK limit BUY counts `px × qty` as notional (Polymarket treats it as a spending cap).
- **Open orders** count only orders that can rest (GTC / GTD). IOC / FOK orders still count toward position, balance and spend.
- **Rates** do not count orders the stateless rules refused: a malformed order should not consume rate.
- **`max_exposure`** is `Σ position × reference price + Σ remaining notional of open BUYs`. The reference price is the mid from Redis, else 1.0 (worst case).
- **`max_daily_spend`** counts BUY collateral per UTC day.

## 4. Local state

Section 3 names the figures the stateful rules need. This section defines how `LocalState` holds them.

### 4.1 Orders

| State | Meaning | Holds a slot |
|---|---|---|
| `Pending` | Passed the checks and was sent; no answer yet | Yes |
| `Live` | On the exchange's book (including partly filled) | Yes |
| `Unknown` | The request failed without saying whether the order was accepted | Yes |

A finished order (filled, cancelled, rejected, expired) is removed. Its exchange id is remembered as a *tombstone* for 120 s, so that a snapshot taken before the order ended cannot bring it back as an order placed elsewhere.

| Transition | Evidence |
|---|---|
| `Pending` → `Live` | Ack for an order that rests |
| `Pending` → finished | Ack of an IOC / FOK order, or a full fill |
| `Pending` → removed | 4xx, or refused by the executor's own gates |
| `Pending` → `Unknown` | Timeout, disconnect, 5xx; also a `Pending` with no answer for 60 s |
| `Unknown` → `Live` | A snapshot holds an unclaimed order of the same symbol, side, price and size |
| `Unknown` → removed | Sent more than `unknown_grace_secs` before the snapshot, and not in it |
| `Live` → finished | Cancel response; or absent from a snapshot newer than its last evidence |

Each order stores `sent_at` and `last_evidence_at`, the last local time an ack, snapshot or event said something about it. Section 5 depends on both.

### 4.2 Position, balance, spend

- **Position** per token = shares in the last snapshot + fills booked since + remaining shares of open BUYs. The last term is the worst case: every resting BUY fills.
- **Free balance** = balance in the last snapshot − remaining notional of open BUYs − BUY fills booked since. Polymarket's `balance` does not deduct resting orders (section 6), so the subtraction is done locally.
- **Fills booked since** means fills newer than `t0 − fill_settle_secs`. The exchange's balance lags a fill by about 1.5 s, so a recent fill is counted locally on top of the snapshot. Consequence: for up to 3 s a fill can be counted twice. This can refuse an order wrongly; it cannot let one exceed a limit.
- **Spend today** starts from what the exchange reports for the UTC day (`GET /data/trades`) and then adds fills as they are booked. Until that first read, `max_daily_spend` refuses with `spend_unknown`.

### 4.3 Sync health

| State | Condition | Stateful rules |
|---|---|---|
| Never synced | No round completed since start-up | Refuse (`sync_stale`) |
| Fresh | Last snapshot within `max_staleness_secs` | Evaluated normally |
| Stale | Older than `max_staleness_secs` | Per `on_stale` (default: refuse) |

Stateless and rate rules are unaffected, and so are cancels. With `sync.enabled: false`, or on an exchange without an `AccountSource`, stateful rules use the local record alone.

## 5. Merging a snapshot

Section 4 left one question open: a snapshot arrives after orders were sent, so which of the two is newer?

The exchange's timestamps cannot answer it: `created_at` has one-second resolution and the clock offset to the server cannot be measured to the millisecond (section 6). The merge therefore compares local monotonic times only.

- **`t0`** is taken just before the round's queries are sent. The snapshot is the exchange's state at some moment at or after `t0`, and may miss anything that happened later.
- A snapshot may overrule only what the executor learned **before** `t0`.

| Local order | In snapshot | Not in snapshot |
|---|---|---|
| `Live`, last evidence before `t0` | Confirm; book any new fill | Finished: release, queue a look-up |
| `Live`, last evidence at or after `t0` | Confirm | Keep: the snapshot is older |
| `Pending` | — | Keep: the ack is awaited |
| `Unknown`, sent before `t0 − unknown_grace_secs` | Becomes `Live` | Never arrived: release |
| `Unknown`, newer | Becomes `Live` | Keep until the next round |
| Not tracked | Adopt as `Live`, unless its tombstone is newer than `t0` | — |

Further rules:

- **A failed query voids the round.** Partial results are never applied; sync health then ages into stale on its own.
- **Restart.** The first round rebuilds every open order from the exchange.
- **Balance, positions and marks** replace the local values.

**Assumption.** The table relies on read-your-writes: an order acked before `t0` appears in a query sent after `t0`. This held in the measurement of section 6.4 but is not a guarantee of the exchange. If it failed, a freshly acked order would be released, and its tombstone would keep it from being adopted back for 120 s; `max_open_orders` would undercount by one for that time. No margin is applied for this. The mitigation would be to require `last_evidence_at + margin < t0`, at the cost of releasing externally cancelled orders one round later.

## 6. Polymarket: what each signal says

Sections 2–5 rest on how the exchange behaves. The facts below were measured on 2026-12-07 (06 Dec 18:05 UTC) with a Deposit Wallet account (`signature_type: deposit_wallet`), from a local machine through a VPN to `clob.polymarket.com`.

- **Method.** One program sent REST requests through the SDK and recorded local times; another held the user channel open and recorded every raw message with its local arrival time. Both used the same machine clock.
- **Orders.** Three GTC BUY 5 @ 0.01 on a V2 market, each cancelled at once; one FAK BUY that filled (1.26 pUSD).
- **Sample size.** Three placements, three cancels, one fill. The numbers indicate magnitude only.

### 6.1 Findings

| Question | Result |
|---|---|
| Where is the outcome of a request decided | In the REST response. User-channel events arrive 0–0.8 s after it (6/6) |
| Is `orderID` known before sending | Yes. It equals the order's EIP-712 signing hash (ExchangeV3 domain), 3/3 |
| How soon do REST queries reflect a change | The first query after the ack already does (3/3 placements, 3/3 cancels) |
| How is a cancel judged | By `canceled` and `not_canceled` in the response; a missing or finished order is in `not_canceled` |
| Can a finished order be looked up | Yes. `GET /data/order/{id}` returns `CANCELED` and `size_matched` |
| Unit of `balance` | Integer with 6 decimals (`33118556` = 33.118556 pUSD) |
| Does `balance` deduct resting orders | No. It is the same before and after placing |
| Units of time fields | REST: seconds. User channel: `timestamp` in ms, `created_at` in s |
| Time from fill to on-chain confirmation | One fill: `MINED` ≈ 2 s, `CONFIRMED` ≈ 7.5 s; three historical fills: 6–7 s |
| Time until `balance` reflects a fill | Old value 0.4 s after the ack; new value at 1.1–1.5 s (collateral and shares together) |
| How to read holdings of a V2 token | `asset_type=CONDITIONAL-V2`; `CONDITIONAL` returns 0 |
| Where is the fee visible | Only as a balance difference. The trade's `fee_rate_bps` is `0`, yet 0.00975 pUSD more was deducted |
| Does a FAK order emit `order` events | No, only `trade` events |

### 6.2 REST responses

**`POST /order`**

```
PostOrderResponse { error_msg: Some(""), making_amount: 0, taking_amount: 0,
  order_id: "0x6873bdfb…6947006", status: Live, success: true,
  transaction_hashes: [], trade_ids: [] }
```

- No time field.
- `status` is one of `LIVE`, `MATCHED`, `DELAYED`, `UNMATCHED`.
- `transaction_hashes` and `trade_ids` are best-effort and may be empty; they are not used.
- A 4xx carries `{"error": "..."}`: the order did not reach the exchange.
- A timeout or 5xx says nothing: the order may be on the book.
- Round trip: 1702 ms (first request, cold connection), 591 ms, 444 ms.

The `order_id` against hashes computed before sending:

| Computation | Equals `order_id` |
|---|---|
| `order.eip712_signing_hash(domain)`, domain `Polymarket CTF Exchange` / version `3` / chain 137 / ExchangeV3 | Yes (3/3) |
| Same with version `2` and ExchangeV2 | No |
| `order.eip712_hash_struct()` (no domain) | No |

The id of an order on a V1 market was not verified.

**`DELETE /order`**

```
success:      { canceled: ["0x6873…7006"], not_canceled: {} }
cancelled:    { canceled: [], not_canceled: {"0x6873…7006": "order can't be found - already canceled or matched"} }
unknown id:   { canceled: [], not_canceled: {"0x…deadbeef": "order can't be found - already canceled or matched"} }
```

- All three are HTTP 200; only the two fields tell them apart.
- "Already cancelled", "already filled" and "never existed" share one reason string, hence the look-up of section 2.4.
- `DELETE /cancel-all` and `/cancel-market-orders` answer in the same shape.
- Round trip: 589, 418, 402 ms.

**`GET /data/orders`**

```
OpenOrderResponse { id, status: Live, owner, maker_address, market, asset_id,
  side: Buy, original_size: 5, size_matched: 0, price: 0.01, associate_trades: [],
  outcome: "Up", created_at: 2026-12-06T18:05:24Z, expiration: 1970-01-01T00:00:00Z,
  order_type: GTC }
```

- Returns every open order of the account; `next_cursor` of `"LTE="` means no further page.
- `created_at` has one-second resolution; `expiration` of 0 means none.
- Round trip: 396–470 ms (first request 3375 ms, cold connection).

**`GET /data/order/{id}`**

| Case | Result |
|---|---|
| Resting | `status: Live`, `size_matched: 0` |
| Cancelled | `status: Canceled`, `size_matched: 0` |
| Unknown id | HTTP 404 `Unable to find requested resource` |

**`GET /data/trades`**

```json
{"id": "4ac3176c-…", "taker_order_id": "0x106232ff…0c5517", "market": "0x0150…",
 "asset_id": "5951…2240", "side": "BUY", "size": "5.147059", "fee_rate_bps": "0",
 "price": "0.34", "status": "CONFIRMED", "match_time": "1796375080",
 "last_update": "1796375087", "outcome": "Up", "bucket_index": 0,
 "transaction_hash": "0x2f36f086…99ae4b", "trader_side": "TAKER",
 "maker_orders": [{"order_id": "0xc741…cd45", "matched_amount": "5.147059",
   "price": "0.6600000116571425", "fee_rate_bps": "", "asset_id": "5951…2241",
   "outcome": "Down", "side": "BUY"}]}
```

- **The SDK's `trades()` cannot be used.** `maker_orders[].fee_rate_bps` is an empty string and the SDK fails to parse it (`invalid value: string "", expected a Decimal`). The executor sends the request and parses the answer itself.
- `status` moves `MATCHED` → `MINED` → `CONFIRMED`; `RETRYING` can return to `MINED`; `FAILED` is final.
- `match_time` and `last_update` are in seconds.
- A page holds up to 300 trades.
- A maker order's `asset_id` and `price` belong to the opposite token (`0.34` against `0.66`); they are not the account's own fill price.
- Round trip: 1741 ms (single sample, larger payload).

**`GET /balance-allowance`**

```json
{"balance": "33118556", "allowances": {"0xE111…996B": "1157920892…", …}}
```

- With a 5 @ 0.01 order resting, `balance` is still `33118556`.
- Round trip: 407–620 ms.

**`GET /time`** returns seconds (`1796580319`); the SDK documents milliseconds. One-second resolution cannot measure a millisecond clock offset.

**Data API `/v2/positions`** lags by seconds to tens of seconds. It is used every 60th round only, to discover which tokens are held; it is not used for the gate's figures.

### 6.3 User-channel messages

`wss://ws-subscriptions-clob.polymarket.com/ws/user`, subscribed without a market (the whole account).

**Placement**

```json
{"id": "0x6873bdfb…6947006", "owner": "…", "order_owner": "…",
 "market": "0x010f…", "asset_id": "4795…0272", "side": "BUY",
 "original_size": "5", "size_matched": "0", "price": "0.01",
 "associate_trades": [], "outcome": "Up", "type": "PLACEMENT",
 "created_at": "1796580324", "expiration": "0", "order_type": "GTC",
 "status": "LIVE", "maker_address": "0x7D6E…2e3d",
 "timestamp": "1796580325511", "event_type": "order"}
```

A cancellation has the same fields with `type: CANCELLATION` and `status: CANCELED`.

| Field | Unit | Meaning |
|---|---|---|
| `timestamp` | ms | When the event was produced (server clock) |
| `created_at` | s | When the order was created; same as REST |
| `expiration` | s | `0` means none |

**Trade** (three events per fill, differing only in `status`, `last_update`, `timestamp`)

```json
{"type": "TRADE", "event_type": "trade", "id": "c470bcd5-…",
 "taker_order_id": "0x48dd2828…deeb2a1", "market": "0x01c0…", "asset_id": "7925…5056",
 "side": "BUY", "size": "5.681819", "price": "0.22", "fee_rate_bps": "0",
 "status": "MATCHED", "match_time": "1796612885", "last_update": "1796612885",
 "timestamp": "1796612885726", "outcome": "Up", "trader_side": "TAKER",
 "transaction_hash": "0x1eb5faa5…7ea5c961", "bucket_index": 0,
 "maker_orders": [{"order_id": "0x1ca2…f2a5", "matched_amount": "5.681819",
   "price": "0.2199999683200046", "fee_rate_bps": "", "asset_id": "7925…5056",
   "outcome": "Up", "outcome_index": 0, "side": "SELL"}]}
```

| Field | Unit | Meaning |
|---|---|---|
| `timestamp` | ms | When this event was produced |
| `match_time` | s | Time of the match; same in all three |
| `last_update` | s | When the trade entered its current `status` |

### 6.4 Timing

Times are local, in ms from the request; the event `timestamp` is the server's clock.

| Action | REST ack | Event `timestamp` | Event arrives | Event after ack |
|---|---|---|---|---|
| Place 1 | +1702 | +1806 | +2522 | 820 |
| Place 2 | +591 | +845 | +929 | 338 |
| Place 3 | +444 | +1102 | +1165 | 721 |
| Cancel 1 | +589 | +527 | +591 | 2 |
| Cancel 2 | +418 | +1104 | +1196 | 778 |
| Cancel 3 | +402 | +541 | +604 | 202 |

- **Events always arrive after the ack** (6/6), by 2–820 ms. They are produced after the response, not by the same action.
- **From production to arrival:** 60–90 ms, once 716 ms.
- **REST consistency:** a `GET /data/orders` sent right after the ack already holds the new order and no longer holds the cancelled one. Section 5 relies on this.

| Signal | Available | Covers |
|---|---|---|
| REST ack | 0.4–0.6 s after the request | Only the executor's own requests |
| User-channel event | 0–0.8 s after the ack | Every change on the account; lost while disconnected |
| REST query | About 0.4 s after the query | The complete state at the moment of the query |
| On-chain confirmation | 6–7 s after the fill | — |

Timeline of the one fill (FAK BUY, 5 shares, limit 0.25, market `xrp-updown-15m-1796612400`; filled 5.681819 shares at 0.22 for 1.25 pUSD):

| Time (ms) | Source | Content |
|---|---|---|
| 0 | — | `POST /order` sent |
| +366 | `trade` event `timestamp` (server clock) | `MATCHED` produced |
| +574 | REST ack | `status: MATCHED`, `makingAmount` 1.25, `takingAmount` 5.681819, one transaction hash, no trade id |
| +580 | User channel | `trade` `MATCHED` arrives (6 ms after the ack) |
| +574 to +981 | `GET /data/order/{id}` | `MATCHED`, `size_matched` 5.681819, `associate_trades` holds the trade id |
| +574 to +981 | `GET /balance-allowance` | Still old: collateral `33118556`, shares `0` |
| +1700 to +2114 | `GET /balance-allowance` | New: collateral `31858806`, shares `5681819` |
| +2409 | Event `timestamp` | `MINED` |
| +7847 | Event `timestamp` | `CONFIRMED` |

- **`balance` updates around `MINED`**, not at the match. This is the reason for `fill_settle_secs`.
- **The deduction exceeds `makingAmount`:** 1.259750 against 1.25. The 0.00975 fee appears in no message. Daily spend summed from `makingAmount` is therefore slightly low; the balance read by the reconcile is exact.
- **`transaction_hash` is present at `MATCHED`** and does not mean the trade is on chain; `status` does.
- **`maker_orders[].price` carries floating-point error** (`0.2199999683200046`) and must not be compared for equality.

### 6.5 Consequences for the design

- The outcome of a request is taken from the REST response, never from the user channel: the event is later, and a rejected order produces none.
- A cancel is judged by its response body; ids in `not_canceled` are looked up one by one.
- Free balance is computed locally (section 4.2).
- Trades are parsed by the executor, not the SDK.
- The "is the snapshot older" test uses local send time and query start, not server time fields (section 5).
- A round is about three queries of 0.4 s each, run concurrently; a 5 s interval is a small load on the exchange.
- Positions of V2 tokens are read with `CONDITIONAL-V2`.

### 6.6 Not measured

- The `order` (`UPDATE`) and `trade` events when a resting order is filled by someone else.
- Whether the order id on a V1 market also equals the signing hash.
- When the `DELAYED` and `UNMATCHED` acks occur.
- The events when the exchange itself cancels an order (market closed, insufficient balance).
- The clock offset to the server at millisecond resolution.

## 7. User events — not done

**Status: not done. Leave `sync.user_events_endpoint` unset.** The code exists and is covered by unit tests, but the path has never run end to end against the real exchange through the repository's own parser. Everything in sections 1–6 works without it.

### 7.1 What it is for

With REST reconcile alone, the local state can lag the exchange by up to `interval_secs` (5 s). In the running example, a slot freed by an outside cancel becomes usable only at the next round (or at once, when `sync_before_reject` triggers a round). Subscribing to the user channel would shorten that to the arrival time of the event.

### 7.2 What is implemented

- **Source.** The `orderbook_server` user PUB socket (`tcp://…:5559`, topic `user.polymarket.order_update`), subscribed by `sync/feed.rs` when `sync.user_events_endpoint` is set. The setting is read at start-up only.
- **Only `order` events are used.** Their `size_matched` is cumulative, so a repeated or late event is not counted twice. `trade` events are increments, arrive three times per fill, and the executor's own taker fills are already booked from the ack.
- **Events may only add knowledge about tracked orders** (`sync/events.rs`):

| Event | Order is tracked | Order is not tracked |
|---|---|---|
| Cancelled, fully filled | Release at once | Remember the id, so an older snapshot cannot adopt it |
| `size_matched` grew | Book the fill | Ignore |
| Placement | Refresh the last-evidence time | If an `Unknown` of the same shape exists, treat as that order; else ignore |

- **Events never add an order.** An order placed elsewhere is still adopted by the reconcile. If the executor's own ack is still in flight, an event that arrives first cannot be told apart from an outside order, and adopting it would count the order twice.
- **Events are used only where a reconcile runs behind them**, since a wrong or missed event would otherwise never be corrected.
- **Parser change** (`orderbook/src/exchanges/polymarket/msg_parser.rs`): the status of an `order` event now follows from `type`, `status` and the filled size together. Previously every `UPDATE` became `PartiallyFilled`, so a fully filled resting order was never reported as `Filled`.

### 7.3 What has been checked

- Unit tests: 7 on applying events (`sync/events.rs`), 3 through the module (`executor/tests/pretrade.rs`), 2 on the parser.
- One live run on 2026-12-07 with `interval_secs: 30` and `sync_before_reject: false`, so that only an event could free a slot. An outside cancel freed the slot 36 ms after the cancel returned; an outside order was not counted after 2 s and was adopted by the reconcile after 21.9 s.

### 7.4 Why it is not done

- **The live run bypassed the Rust parser.** The running `orderbook_server` container uses other credentials and does not receive this account's events. A bridge script read the real user channel and published the same msgpack format to ZMQ. The executor's subscriber and merge logic were real; the parser was not exercised.
- **The `UPDATE` event has never been captured.** What the exchange sends when a resting order is filled by someone else is unknown (section 6.6). The handling of it rests on unit tests with assumed content.
- **Known gaps in the user-event path of `orderbook_server`:** `Fill.exchange_oid` is always `None`; `fee` is always 0; `matchtime`, `last_update`, `trader_side` and `fee_rate_bps` are dropped; `OrderUpdate.client_oid` carries the owner's UUID, not a client order id. The gate does not need these, but other consumers would.
- **Events lost during a disconnect are not replayed.** Precision then falls back to the reconcile interval; this is by design, not a defect.

### 7.5 What remains

1. Run `orderbook_server` with this account's credentials and repeat the live run through the real parser (checklist item B1.15).
2. Capture a real `UPDATE` event with a small maker fill and compare it with the parser's assumptions (B2.5).
3. Only then enable `user_events_endpoint` in a shipped config.

## 8. Verification

### 8.1 Automated

`cargo build --workspace --all-targets` is clean. No network is used.

| Scope | Location |
|---|---|
| Config: schema, validation, look-ups, coverage check, the two shipped files | `crates/pretrade/tests/{schema,validation,resolve}.rs` |
| Rules: pass, boundary and refusal for each | `crates/pretrade/tests/rules.rs` |
| Local state: reservations, fills, balance, exposure, rates | `crates/pretrade/tests/state.rs` |
| Merging a snapshot: every cell of the table in section 5 | `executor/src/pretrade/sync/snapshot.rs` |
| Applying user events | `executor/src/pretrade/sync/events.rs` |
| The module through `Executor::handle_request` against a stub exchange | `executor/tests/pretrade.rs` |
| Pipeline: kill switch, pause, idempotency, audit | `executor/tests/pipeline.rs` |

### 8.2 Live (2026-12-07)

Local release binary, Deposit Wallet, ZMQ; market `eth-updown-1h-1796634000` (ask 0.50). Every order was GTC BUY 5 @ 0.01 and was cancelled; nothing filled.

| Scenario | Result |
|---|---|
| Start with a `pretrade.yaml` that omits Kalshi | Executor does not start: `exchanges: no entry for kalshi` |
| Start after adding `kalshi: {}` | Starts |
| Third order after two are resting | `max_open_orders` (7 ms) |
| Cancel one outside the executor, then place at once | Passes (one reconcile before refusing, 1066 ms) |
| Place one outside the executor | After one interval `live` goes 2 → 3; the next order is refused |
| Cancel; cancel the same again; cancel an unknown id | `count` 1, 0, 0 |
| Restart with one order resting | `live` is 1 before the first order; one more passes, the next is refused |
| `account.max_open_notional: 0.08` | Second order: `account_max_open_notional` |
| `max_position: 7` | Second order: `max_position` |
| `min_free_balance: 1000` | `min_free_balance` (`available 31.8588`, matching the exchange) |
| `max_daily_spend: 1.31` | First passes, second refused (`spent today 1.2500`, matching the day's fills) |
| Hot reload a file with a misspelt field | Refused; `pretrade_reload_failed` audited; previous limits stay |
| Hot reload an enabled file without Polymarket | Refused (`no entry for polymarket`); previous limits stay |
| Hot reload to `polymarket: {}` | Loads; orders pass |
| `enabled: false` | Orders pass and are not tracked |

Latency of orders that passed: 349–455 ms, the same as without the gate. At the end the local `live`, `pending` and `unknown` counts were 0 and the balance was unchanged at 31.858806.

These runs predate later changes: moving the sync into `executor/src/pretrade/sync/`, splitting the rules and state into modules, `mode: observe`, and sharing one reconcile round among concurrent refusals. Section 8.3 repeats them on the final code.

A bug found live and fixed: after a hot reload that added `max_daily_spend`, the first order was checked against a spend of 0. The gate now reconciles first (`spend_unknown`).

### 8.3 Live on the final code (2026-12-08)

Same set-up, on a different network (round trips of 0.4–1.0 s instead of 0.35–0.45 s). Resting orders on `eth-updown-1h-1796713200`; one fill on a `btc-updown-15m` market.

| Scenario | Result |
|---|---|
| Start with the stored API key (all three parts required) | Starts: `polymarket: using stored API credentials` |
| Third order after two are resting | `max_open_orders` |
| Cancel one outside, then place at once | Passes |
| Place one outside | `live` 2 → 3 after one interval; the next order is refused (`3 open orders on the symbol, max 2`) |
| Cancel; cancel again; cancel an unknown id; cancel the outside order | `count` 1, 0, 0, 1 |
| Restart with one order resting | `live` is 1 before the first order; one more passes, the next is refused |
| `account.max_open_notional: 0.08`, `max_position: 7`, `min_free_balance: 1000`, `max_daily_spend: 0.06` | Each refuses the expected order with its own rule name |
| Hot reload with a misspelt field; without Polymarket | Both refused, `pretrade_reload_failed` audited, previous limits stay |
| Hot reload to `polymarket: {}`; `enabled: false` | Orders pass; with `enabled: false` they are not tracked |
| Ten orders back to back over 12 s (several rounds) | Slowest 842 ms; none dropped by a snapshot |
| `mode: observe`, third order at a cap of 2 | Sent and tracked (`live` 3); `executor_pretrade_would_reject_total{rule="max_open_orders"}` 1; one `pretrade_would_reject` audit row and one log line |
| `mode: observe`, then an outside cancel | `live` 3 → 2 after one interval |
| Back to `enforce` by hot reload | Next order refused with 2 tracked |
| Eight orders at once against a full cap | All eight refused within 980 ms (one shared round, not eight) |
| IOC BUY with no matching ask | Exchange answers 400; the reservation is released; spend, balance and position unchanged |
| IOC BUY 5 @ 0.24 that fills (6 shares for 1.20 pUSD) | Ack `filled` in 876 ms |

Figures around the fill, read from the detail of deliberately refused orders (`sync_before_reject: false`, so the first reading is the local view):

| Figure | Before | 1–3 s after the ack | After reconcile rounds | Exchange |
|---|---|---|---|---|
| Spend today | 0.0000 | 1.2000 | 1.2000 | 1.20 paid, plus a 0.048 fee |
| Free balance | 31.8088 | 30.6088 | 30.5608 | 30.560806 |
| Position (shares) | 0.0000 | 12.0000 | 6.0000 | 6 |

- The free balance moved at once by the amount paid and matched the exchange after a round, fee included.
- The position read 12 for a moment: the snapshot already held the 6 shares while the fill was still counted locally. This is the conservative double count of section 4.2, bounded by `fill_settle_secs`.
- Spend today counts `makingAmount` and so omits the fee (section 6.4).

**Time spent in the gate** (histograms `executor_pretrade_admit_seconds` and `executor_pretrade_settle_seconds`, one executor process, 94 `admit` and 61 `settle` calls):

| Step | Calls | Distribution |
|---|---|---|
| `admit`, order passes or is refused without a reconcile | 78 | All at or below 50 µs; 64 at or below 25 µs |
| `admit`, stateful refusal that waits for one reconcile round | 16 | 14 between 50 ms and 1 s, 2 between 1 s and 5 s |
| `settle` | 61 | All at or below 50 µs; mean 6 µs |

An order that passes therefore spends tens of microseconds in the gate, against a round trip of hundreds of milliseconds to the exchange. The only wait is the reconcile round before a stateful refusal.

Total cost of this run: 1.30 pUSD (1.248 for the fill, and 0.05 for a resting order of an interrupted earlier run that was left uncancelled and filled when its market closed). At the end the exchange showed 0 open orders and a balance of 30.560806.

### 8.4 Not verified live

- Behaviour while the exchange is unreachable (`sync_stale`).
- Orders whose request times out (`Unknown`).
- `max_exposure`; SELL orders; market orders; a partly filled resting order.
- Kalshi with a real account.
- The executor in Docker: `Dockerfile.builder` lists the new crate, but the image was not rebuilt.
- A fill that fails on chain. Position and balance would be corrected by the next snapshot; daily spend is not reversed.

`docs/testing-checklist.md` lists every manual check and its last result.

## 9. Operating notes

- **Stateful limits need reconcile data.** If Polymarket is unreachable for more than `max_staleness_secs` (15 s), new orders are refused with `sync_stale`; cancels are unaffected. `sync.on_stale: allow` evaluates against the last known state instead.
- **An invalid `pretrade.yaml` stops the executor at start-up.**
- **A stateful refusal can take about 0.4–1 s longer**, because the gate reconciles once first. Setting `sync_before_reject: false` answers at once, at the cost of judging on state up to `interval_secs` old.
- **Figures are conservative for about 3 s after a fill** (section 4.2).
- **Kalshi has no account reader.** Its stateful rules use the local record only, and `min_free_balance` cannot be used there: it would refuse every order.
- **The local state is visible through metrics only:** `executor_pretrade_orders{exchange,state}`, `executor_pretrade_balance`, `executor_pretrade_last_sync_unix`, `executor_pretrade_sync_failures_total`, `executor_pretrade_rejections_total{rule}`, `executor_pretrade_would_reject_total{rule}`, and the timing histograms `executor_pretrade_admit_seconds` and `executor_pretrade_settle_seconds`. Positions, spend and individual orders have no external read-out.
- **Wire spelling.** A partly filled order has `status: partiallyfilled` (one word).
