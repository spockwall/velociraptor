// Kalshi portfolio dashboard — our own account, read through the backend
// proxy (`/api/kalshi/portfolio/*`, signed server-side with the backend's
// Kalshi credentials). Summary cards (balance, portfolio value, target
// balance allocation) + tabs for fills / positions / settlements /
// deposits / withdrawals.

import { useCallback, useState } from "react";
import { RefreshCw } from "lucide-react";
import Card from "../../components/Card";
import ProfileToggle from "../../components/ProfileToggle";
import { api } from "../../lib/api";
import type {
    KalshiAllocation,
    KalshiBalance,
    KalshiEventPosition,
    KalshiMarketPosition,
    KalshiPortfolioFill,
    KalshiSettlement,
    KalshiTransfer,
} from "../../lib/api";
import { usePolling } from "../../lib/usePolling";

type Tab = "fills" | "positions" | "settlements" | "deposits" | "withdrawals";

const TABS: { id: Tab; label: string }[] = [
    { id: "fills", label: "Fills" },
    { id: "positions", label: "Positions" },
    { id: "settlements", label: "Settlements" },
    { id: "deposits", label: "Deposits" },
    { id: "withdrawals", label: "Withdrawals" },
];

const POLL_MS = 15_000;
const ROW_TEXT = "text-[11px]";

// ── formatting helpers ────────────────────────────────────────────────────────

const fmtCents = (cents: number) =>
    (cents / 100).toLocaleString("en-US", { style: "currency", currency: "USD" });

/** Kalshi fixed-point dollar strings ("123.4500") → "$123.45". */
const fmtDollars = (s?: string) => {
    const n = Number(s);
    return Number.isFinite(n) ? n.toLocaleString("en-US", { style: "currency", currency: "USD" }) : "—";
};

const fmtUnixSecs = (ts?: number | null) => (ts ? new Date(ts * 1000).toLocaleString() : "—");

const fmtRfc3339 = (s?: string) => (s ? new Date(s).toLocaleString() : "—");

/** Signed P&L with red/green coloring. */
function Pnl({ dollars }: { dollars?: string }) {
    const n = Number(dollars);
    if (!Number.isFinite(n)) return <span className="text-text-muted">—</span>;
    const cls = n > 0 ? "text-accent-green" : n < 0 ? "text-accent-red" : "text-text-muted";
    return <span className={cls}>{fmtDollars(dollars)}</span>;
}

// ── generic table scaffolding ─────────────────────────────────────────────────

function Th({ children, right }: { children: React.ReactNode; right?: boolean }) {
    return (
        <th
            className={`px-2 py-1.5 font-medium text-text-muted whitespace-nowrap ${
                right ? "text-right" : "text-left"
            }`}
        >
            {children}
        </th>
    );
}

function Td({ children, right }: { children: React.ReactNode; right?: boolean }) {
    return (
        <td className={`px-2 py-1.5 whitespace-nowrap ${right ? "text-right" : "text-left"}`}>{children}</td>
    );
}

function TableState({ loading, error, empty }: { loading: boolean; error: string | null; empty: string }) {
    if (loading) return <p className={`${ROW_TEXT} py-8 text-center font-mono text-text-muted`}>loading…</p>;
    if (error)
        return (
            <p className={`${ROW_TEXT} py-8 text-center font-mono text-text-muted`}>
                <span className="text-red-400">error:</span> {error}
            </p>
        );
    return <p className={`${ROW_TEXT} py-8 text-center font-mono text-text-muted`}>{empty}</p>;
}

function DataTable<T>({
    loading,
    error,
    rows,
    empty,
    head,
    render,
}: {
    loading: boolean;
    error: string | null;
    rows: T[] | undefined;
    empty: string;
    head: React.ReactNode;
    render: (row: T, i: number) => React.ReactNode;
}) {
    if (loading || error || !rows || rows.length === 0)
        return <TableState loading={loading && !rows} error={error} empty={empty} />;
    return (
        <div className="overflow-x-auto">
            <table className={`w-full table-auto ${ROW_TEXT} font-mono`}>
                <thead>
                    <tr className="border-b border-border-strong">{head}</tr>
                </thead>
                <tbody>{rows.map(render)}</tbody>
            </table>
        </div>
    );
}

// ── summary cards ─────────────────────────────────────────────────────────────

function SummaryCards({
    balance,
    allocations,
    error,
}: {
    balance: KalshiBalance | null;
    allocations: KalshiAllocation[] | null;
    error: string | null;
}) {
    return (
        <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
            <Card title="Cash balance">
                <div className="px-4 py-3">
                    <p className="text-xl font-mono text-white">
                        {balance ? fmtDollars(balance.balance_dollars) : error ? "—" : "…"}
                    </p>
                    {balance?.balance_breakdown && balance.balance_breakdown.length > 1 && (
                        <p className={`${ROW_TEXT} font-mono text-text-muted mt-1`}>
                            {balance.balance_breakdown
                                .map((b) => `shard ${b.exchange_index}: ${fmtDollars(b.balance)}`)
                                .join(" · ")}
                        </p>
                    )}
                </div>
            </Card>
            <Card title="Portfolio value">
                <div className="px-4 py-3">
                    <p className="text-xl font-mono text-white">
                        {balance ? fmtCents(balance.portfolio_value) : error ? "—" : "…"}
                    </p>
                    {balance && (
                        <p className={`${ROW_TEXT} font-mono text-text-muted mt-1`}>
                            updated {fmtUnixSecs(balance.updated_ts)}
                        </p>
                    )}
                </div>
            </Card>
            <Card title="Target balance allocation">
                <div className="px-4 py-3">
                    {allocations === null ? (
                        <p className="text-xl font-mono text-text-muted">{error ? "—" : "…"}</p>
                    ) : allocations.length === 0 ? (
                        <p className={`${ROW_TEXT} font-mono text-text-muted`}>
                            automatic rebalancing disabled
                        </p>
                    ) : (
                        <div className="space-y-1.5">
                            {allocations.map((a) => (
                                <div key={a.exchange_index} className="flex items-center gap-2">
                                    <span className={`${ROW_TEXT} font-mono text-text-muted w-16`}>
                                        shard {a.exchange_index}
                                    </span>
                                    <div className="flex-1 h-2 rounded bg-bg-hover overflow-hidden">
                                        <div
                                            className="h-full rounded bg-accent-green/70"
                                            style={{ width: `${a.percent}%` }}
                                        />
                                    </div>
                                    <span className={`${ROW_TEXT} font-mono text-white w-10 text-right`}>
                                        {a.percent}%
                                    </span>
                                </div>
                            ))}
                        </div>
                    )}
                </div>
            </Card>
        </div>
    );
}

// ── tab panels ────────────────────────────────────────────────────────────────

function FillsPanel({ enabled }: { enabled: boolean }) {
    const fetcher = useCallback(() => api.kalshiPortfolioFills(200), []);
    const { data, error, loading } = usePolling(fetcher, POLL_MS, enabled);
    return (
        <DataTable
            loading={loading}
            error={error}
            rows={data?.fills}
            empty="no fills"
            head={
                <>
                    <Th>Time</Th>
                    <Th>Ticker</Th>
                    <Th>Side</Th>
                    <Th right>Count</Th>
                    <Th right>Yes px</Th>
                    <Th right>No px</Th>
                    <Th right>Fee</Th>
                    <Th>Role</Th>
                </>
            }
            render={(f: KalshiPortfolioFill) => (
                <tr key={f.fill_id} className="border-b border-border-card hover:bg-bg-hover/40">
                    <Td>{f.created_time ? fmtRfc3339(f.created_time) : fmtUnixSecs(f.ts)}</Td>
                    <Td>{f.ticker || f.market_ticker}</Td>
                    <Td>
                        {f.outcome_side ?? "—"}
                        {f.book_side ? ` / ${f.book_side}` : ""}
                    </Td>
                    <Td right>{f.count_fp}</Td>
                    <Td right>{fmtDollars(f.yes_price_dollars)}</Td>
                    <Td right>{fmtDollars(f.no_price_dollars)}</Td>
                    <Td right>{fmtDollars(f.fee_cost)}</Td>
                    <Td>{f.is_taker ? "taker" : "maker"}</Td>
                </tr>
            )}
        />
    );
}

function PositionsPanel({ enabled }: { enabled: boolean }) {
    const fetcher = useCallback(() => api.kalshiPositions(200), []);
    const { data, error, loading } = usePolling(fetcher, POLL_MS, enabled);
    return (
        <div className="space-y-4">
            <p className={`${ROW_TEXT} font-mono text-text-muted`}>markets</p>
            <DataTable
                loading={loading}
                error={error}
                rows={data?.market_positions}
                empty="no market positions"
                head={
                    <>
                        <Th>Ticker</Th>
                        <Th right>Position</Th>
                        <Th right>Traded</Th>
                        <Th right>Exposure</Th>
                        <Th right>Realized P&L</Th>
                        <Th right>Fees</Th>
                    </>
                }
                render={(m: KalshiMarketPosition) => (
                    <tr key={m.ticker} className="border-b border-border-card hover:bg-bg-hover/40">
                        <Td>{m.ticker}</Td>
                        <Td right>{m.position_fp}</Td>
                        <Td right>{fmtDollars(m.total_traded_dollars)}</Td>
                        <Td right>{fmtDollars(m.market_exposure_dollars)}</Td>
                        <Td right>
                            <Pnl dollars={m.realized_pnl_dollars} />
                        </Td>
                        <Td right>{fmtDollars(m.fees_paid_dollars)}</Td>
                    </tr>
                )}
            />
            {data && data.event_positions.length > 0 && (
                <>
                    <p className={`${ROW_TEXT} font-mono text-text-muted`}>events</p>
                    <DataTable
                        loading={false}
                        error={null}
                        rows={data.event_positions}
                        empty="no event positions"
                        head={
                            <>
                                <Th>Event</Th>
                                <Th right>Cost</Th>
                                <Th right>Exposure</Th>
                                <Th right>Realized P&L</Th>
                                <Th right>Fees</Th>
                            </>
                        }
                        render={(e: KalshiEventPosition) => (
                            <tr key={e.event_ticker} className="border-b border-border-card hover:bg-bg-hover/40">
                                <Td>{e.event_ticker}</Td>
                                <Td right>{fmtDollars(e.total_cost_dollars)}</Td>
                                <Td right>{fmtDollars(e.event_exposure_dollars)}</Td>
                                <Td right>
                                    <Pnl dollars={e.realized_pnl_dollars} />
                                </Td>
                                <Td right>{fmtDollars(e.fees_paid_dollars)}</Td>
                            </tr>
                        )}
                    />
                </>
            )}
        </div>
    );
}

function SettlementsPanel({ enabled }: { enabled: boolean }) {
    const fetcher = useCallback(() => api.kalshiSettlements(200), []);
    const { data, error, loading } = usePolling(fetcher, POLL_MS, enabled);
    return (
        <DataTable
            loading={loading}
            error={error}
            rows={data?.settlements}
            empty="no settlements"
            head={
                <>
                    <Th>Settled</Th>
                    <Th>Ticker</Th>
                    <Th>Result</Th>
                    <Th right>Yes held</Th>
                    <Th right>No held</Th>
                    <Th right>Cost</Th>
                    <Th right>Revenue</Th>
                    <Th right>Fee</Th>
                </>
            }
            render={(s: KalshiSettlement, i) => (
                <tr key={`${s.ticker}-${i}`} className="border-b border-border-card hover:bg-bg-hover/40">
                    <Td>{fmtRfc3339(s.settled_time)}</Td>
                    <Td>{s.ticker}</Td>
                    <Td>{s.market_result}</Td>
                    <Td right>{s.yes_count_fp}</Td>
                    <Td right>{s.no_count_fp}</Td>
                    <Td right>
                        {fmtDollars(
                            (Number(s.yes_total_cost_dollars) + Number(s.no_total_cost_dollars)).toFixed(2),
                        )}
                    </Td>
                    <Td right>{fmtCents(s.revenue)}</Td>
                    <Td right>{fmtDollars(s.fee_cost)}</Td>
                </tr>
            )}
        />
    );
}

function TransfersPanel({ kind, enabled }: { kind: "deposits" | "withdrawals"; enabled: boolean }) {
    const fetcher = useCallback(
        () =>
            kind === "deposits"
                ? api.kalshiDeposits(200).then((r) => r.deposits)
                : api.kalshiWithdrawals(200).then((r) => r.withdrawals),
        [kind],
    );
    const { data, error, loading } = usePolling(fetcher, POLL_MS, enabled);
    return (
        <DataTable
            loading={loading}
            error={error}
            rows={data ?? undefined}
            empty={`no ${kind}`}
            head={
                <>
                    <Th>Created</Th>
                    <Th>Type</Th>
                    <Th>Status</Th>
                    <Th right>Amount</Th>
                    <Th right>Fee</Th>
                    <Th>Finalized</Th>
                </>
            }
            render={(x: KalshiTransfer) => (
                <tr key={x.id} className="border-b border-border-card hover:bg-bg-hover/40">
                    <Td>{fmtUnixSecs(x.created_ts)}</Td>
                    <Td>{x.type}</Td>
                    <Td>
                        <span
                            className={
                                x.status === "applied"
                                    ? "text-accent-green"
                                    : x.status === "pending"
                                      ? "text-text-muted"
                                      : "text-accent-red"
                            }
                        >
                            {x.status}
                        </span>
                    </Td>
                    <Td right>{fmtCents(x.amount_cents)}</Td>
                    <Td right>{fmtCents(x.fee_cents)}</Td>
                    <Td>{fmtUnixSecs(x.finalized_ts)}</Td>
                </tr>
            )}
        />
    );
}

// ── page ──────────────────────────────────────────────────────────────────────

export default function KalshiPortfolio() {
    const [tab, setTab] = useState<Tab>("fills");
    const [refreshKey, setRefreshKey] = useState(0);

    const balanceFetcher = useCallback(() => api.kalshiBalance(), [refreshKey]); // eslint-disable-line react-hooks/exhaustive-deps
    const allocFetcher = useCallback(() => api.kalshiTargetAllocation(), [refreshKey]); // eslint-disable-line react-hooks/exhaustive-deps
    const { data: balance, error: balanceErr } = usePolling(balanceFetcher, POLL_MS);
    const { data: alloc } = usePolling(allocFetcher, 60_000);

    return (
        <div className="p-5 lg:px-8 w-full max-w-7xl mx-auto space-y-5">
            {/* ── header: exchange toggle + refresh ── */}
            <div className="flex items-center justify-between">
                <ProfileToggle active="kalshi" />
                <button
                    type="button"
                    onClick={() => setRefreshKey((k) => k + 1)}
                    title="Refresh now (auto-refreshes every 15s)"
                    className="flex items-center gap-1.5 px-3 py-2 rounded-md text-xs font-medium border border-border-strong text-text-muted hover:text-white hover:border-border-subtle transition-colors"
                >
                    <RefreshCw size={13} />
                    Refresh
                </button>
            </div>

            {balanceErr && (
                <p className={`${ROW_TEXT} font-mono text-accent-red`}>
                    {balanceErr.includes("503") || balanceErr.includes("not configured")
                        ? "Kalshi credentials are not configured on the backend — start it with --kalshi-credentials."
                        : `balance: ${balanceErr}`}
                </p>
            )}

            <SummaryCards balance={balance} allocations={alloc?.allocations ?? null} error={balanceErr} />

            {/* ── tabs ── */}
            <div className="flex items-center gap-1">
                {TABS.map((t) => (
                    <button
                        key={t.id}
                        onClick={() => setTab(t.id)}
                        className={`px-3 py-1 rounded-md text-[11px] font-medium border transition-colors ${
                            tab === t.id
                                ? "text-white bg-bg-hover border-border-strong"
                                : "text-text-muted border-transparent hover:text-text-primary hover:bg-bg-hover hover:border-border-subtle"
                        }`}
                    >
                        {t.label}
                    </button>
                ))}
            </div>

            <Card noPad>
                <div className="px-2 py-1">
                    {tab === "fills" && <FillsPanel enabled />}
                    {tab === "positions" && <PositionsPanel enabled />}
                    {tab === "settlements" && <SettlementsPanel enabled />}
                    {tab === "deposits" && <TransfersPanel kind="deposits" enabled />}
                    {tab === "withdrawals" && <TransfersPanel kind="withdrawals" enabled />}
                </div>
            </Card>
        </div>
    );
}
