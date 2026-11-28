import { useCallback, useEffect, useRef } from "react";
import { RefreshCw, AlertCircle } from "lucide-react";
import { api, type OrderbookSnapshot, type BbaPayload, type BookTickerLatest } from "../lib/api";
import { fmtPrice, fmtQty, fmtTs, fmtLatency } from "../lib/format";
import { usePolling } from "../lib/usePolling";
import { useLatency } from "../lib/useLatency";
import Card from "../components/Card";
import { PRESETS } from "../components/ExchangeSymbolPicker";

// ── palette classes ──────────────────────────────────────────────────────────
const classMap = {
    bidText: "text-accent-green",
    bidBg: "bg-accent-green/10",
    askText: "text-accent-red",
    askBg: "bg-accent-red/10",
    dim: "text-text-muted",
    mid: "text-text-primary",
};

// ── depth bar ────────────────────────────────────────────────────────────────
function DepthBar({ side, levels }: { side: "bid" | "ask"; levels: [number, number][] }) {
    const maxQty = Math.max(...levels.map((l) => l[1]), 0.001);
    const isBid = side === "bid";
    return (
        <div>
            {levels.slice(0, 16).map(([px, qty], i) => {
                const pct = (qty / maxQty) * 100;
                return (
                    <div key={i} className="relative flex items-center h-[22px] text-[11px] font-mono">
                        <div
                            className={`absolute inset-y-0 ${isBid ? classMap.bidBg : classMap.askBg}`}
                            style={{ width: `${pct}%`, [isBid ? "right" : "left"]: 0 }}
                        />
                        {isBid ? (
                            <>
                                <span className={`relative z-10 flex-1 text-right pr-3 ${classMap.bidText}`}>
                                    {fmtPrice(px)}
                                </span>
                                <span className={`relative z-10 w-20 text-right pr-2 ${classMap.dim}`}>
                                    {fmtQty(qty)}
                                </span>
                            </>
                        ) : (
                            <>
                                <span className={`relative z-10 w-20 pl-2 ${classMap.dim}`}>{fmtQty(qty)}</span>
                                <span className={`relative z-10 flex-1 pl-3 ${classMap.askText}`}>{fmtPrice(px)}</span>
                            </>
                        )}
                    </div>
                );
            })}
        </div>
    );
}

// ── spread row ───────────────────────────────────────────────────────────────
function SpreadRow({ snap }: { snap: OrderbookSnapshot }) {
    const spread = snap.spread ?? (snap.best_ask && snap.best_bid ? snap.best_ask[0] - snap.best_bid[0] : null);
    return (
        <div className="flex items-center justify-between px-4 py-2 text-xs border-y border-border-strong font-mono bg-bg-surface">
            <span className={classMap.dim}>spread</span>
            <span className={`${classMap.mid} font-semibold tracking-wide`}>
                {spread != null ? spread.toFixed(6) : "—"}
            </span>
            <span className={classMap.dim}>
                wmid <span className="text-white ml-2">{fmtPrice(snap.wmid)}</span>
            </span>
        </div>
    );
}

// ── BBA panel ────────────────────────────────────────────────────────────────
function BbaPanel({ bba, snap }: { bba: BbaPayload | null; snap: OrderbookSnapshot | null }) {
    const source = bba ?? snap;
    const bid = source?.best_bid?.[0];
    const ask = source?.best_ask?.[0];
    const spread = source?.spread ?? (bid != null && ask != null ? ask - bid : null);

    return (
        <div className="grid grid-cols-3 gap-px bg-border-strong">
            {[
                {
                    label: "Best Bid",
                    value: bid != null ? fmtPrice(bid) : "—",
                    colorClass: classMap.bidText,
                    qty: source?.best_bid?.[1],
                },
                {
                    label: "Spread",
                    value: spread != null ? spread.toFixed(6) : "—",
                    colorClass: classMap.mid,
                    qty: null,
                },
                {
                    label: "Best Ask",
                    value: ask != null ? fmtPrice(ask) : "—",
                    colorClass: classMap.askText,
                    qty: source?.best_ask?.[1],
                },
            ].map((s) => (
                <div
                    key={s.label}
                    className="flex flex-col px-5 py-4 bg-bg-surface hover:bg-bg-hover transition-colors"
                >
                    <span className={`text-xs mb-2 tracking-wider uppercase font-medium ${classMap.dim}`}>
                        {s.label}
                    </span>
                    <span className={`text-xl font-mono font-bold leading-none ${s.colorClass}`}>{s.value}</span>
                    {s.qty != null && (
                        <span className={`text-[11px] mt-1.5 font-mono ${classMap.dim} opacity-70`}>
                            {fmtQty(s.qty)}
                        </span>
                    )}
                </div>
            ))}
        </div>
    );
}

// ── book-ticker strip ────────────────────────────────────────────────────────
/** Exchanges whose `@bookTicker` stream the server can publish. */
const BOOK_TICKER_EXCHANGES = new Set(["binance_spot"]);

/**
 * Real-time best bid/ask from `@bookTicker`, shown above the 100 ms depth
 * book. Redis holds a conflated latest value, so the true stream rate is
 * derived from `msg_count` between polls. `differs` flags the moments where
 * the depth book's top is behind the ticker.
 */
interface BookTickerView {
    latest: BookTickerLatest;
    rate: number | null;
    ageMs: number | null;
}

function BookTickerStrip({ exchange, symbol, snap }: { exchange: string; symbol: string; snap: OrderbookSnapshot | null }) {
    // Rate and age are derived inside the fetch callback (an event, not
    // render), from the running `msg_count` between two polls ≥ 1 s apart.
    const prev = useRef<{ count: number; at: number; rate: number | null } | null>(null);
    const fetcher = useCallback(async () => {
        const latest = await api.bbo(exchange, symbol);
        const now = Date.now();
        const p = prev.current;
        if (!p || latest.msg_count < p.count) {
            // First sample, or the server restarted and the count reset.
            prev.current = { count: latest.msg_count, at: now, rate: null };
        } else if (now - p.at >= 1000) {
            const rate = ((latest.msg_count - p.count) * 1000) / (now - p.at);
            prev.current = { count: latest.msg_count, at: now, rate };
        }
        return { latest, rate: prev.current?.rate ?? null, ageMs: now - latest.ticker.recv_timestamp / 1e6 };
    }, [exchange, symbol]);
    const { data: polled, error } = usePolling<BookTickerView>(fetcher, 250);
    const data = polled?.latest ?? null;
    const rate = polled?.rate ?? null;
    const ageMs = polled?.ageMs ?? null;

    const label = "text-[10px] uppercase tracking-wider font-medium";
    if (!data) {
        return (
            <div className={`px-4 py-2 border-b border-border-strong text-[11px] font-mono ${classMap.dim}`}>
                <span className={label}>bookTicker</span>
                <span className="ml-3">{error ? "no data (stream off or key expired)" : "loading…"}</span>
            </div>
        );
    }

    const [bidPx, bidQty] = data.ticker.best_bid;
    const [askPx, askQty] = data.ticker.best_ask;
    const depthBid = snap?.best_bid?.[0];
    const depthAsk = snap?.best_ask?.[0];
    const differs = depthBid != null && depthAsk != null && (depthBid !== bidPx || depthAsk !== askPx);

    return (
        <div className="px-4 py-2 border-b border-border-strong bg-bg-surface/50 font-mono text-[11px]">
            <div className="flex items-center justify-between">
                <span className={`${label} ${classMap.dim}`}>bookTicker · real-time</span>
                <span className={classMap.dim}>
                    u {data.ticker.sequence} · {rate != null ? `${rate.toFixed(0)} msg/s` : "— msg/s"} · age{" "}
                    {fmtLatency(ageMs)}
                </span>
            </div>
            <div className="flex items-center justify-between mt-1">
                <span>
                    <span className={`${classMap.bidText} font-semibold`}>{fmtPrice(bidPx)}</span>
                    <span className={`${classMap.dim} ml-2`}>{fmtQty(bidQty)}</span>
                </span>
                <span
                    className={differs ? "text-accent-red" : classMap.dim}
                    title="Whether the 100 ms depth book's best prices currently equal the ticker's"
                >
                    {differs ? "depth book behind" : "matches depth"}
                </span>
                <span>
                    <span className={`${classMap.dim} mr-2`}>{fmtQty(askQty)}</span>
                    <span className={`${classMap.askText} font-semibold`}>{fmtPrice(askPx)}</span>
                </span>
            </div>
        </div>
    );
}

// ── panel ───────────────────────────────────────────────────────────────────
function OrderbookPanel({ exchange, symbol }: { exchange: string; symbol: string }) {
    const snapFetcher = useCallback(() => api.orderbook(exchange, symbol), [exchange, symbol]);
    const bbaFetcher = useCallback(() => api.bba(exchange, symbol), [exchange, symbol]);

    const { data: snap, error, loading, refetch } = usePolling<OrderbookSnapshot>(snapFetcher, 300);
    const { data: bba } = usePolling<BbaPayload>(bbaFetcher, 300);

    // Rolling average venue→receive latency over the last 100 distinct
    // snapshots (deduped by sequence). `0` ex_timestamp (e.g. Binance spot
    // depth) is skipped, so panels with no venue clock show "—".
    const { push, avgMs, count } = useLatency();
    useEffect(() => {
        if (snap) push(snap, snap.sequence);
    }, [snap, push]);

    return (
        <Card title={`${exchange} / ${symbol}`} subtitle="live depth · 800ms" noPad>
            <div className="flex items-center justify-between px-4 py-2 border-b border-border-strong bg-bg-surface/50">
                <span className="text-[10px] font-mono text-text-muted opacity-80">
                    {snap ? `seq ${snap.sequence} · ${fmtTs(snap.recv_timestamp)}` : loading ? "loading…" : "waiting"}
                </span>
                <span
                    className="text-[10px] font-mono text-text-muted opacity-80"
                    title={`avg venue→receive latency over last ${count} snapshot${count === 1 ? "" : "s"}`}
                >
                    lat <span className="text-text-primary">{fmtLatency(avgMs)}</span>
                </span>
                <button
                    onClick={refetch}
                    className="p-1 rounded flex items-center justify-center text-text-muted hover:text-white hover:bg-bg-hover transition-colors cursor-pointer"
                >
                    <RefreshCw size={12} />
                </button>
            </div>

            {error && (
                <div className="m-3 flex items-center gap-2 px-3 py-2 rounded-md border text-xs bg-accent-red/10 border-accent-red/20 text-accent-red shadow-sm">
                    <AlertCircle size={14} />
                    {error}
                </div>
            )}

            {BOOK_TICKER_EXCHANGES.has(exchange) && <BookTickerStrip exchange={exchange} symbol={symbol} snap={snap} />}

            <BbaPanel bba={bba} snap={snap} />

            {snap ? (
                <>
                    <div
                        className={`grid grid-cols-2 px-4 pt-3 pb-2 text-[10px] font-mono font-medium ${classMap.dim} uppercase tracking-wider border-t border-border-strong`}
                    >
                        <div className="flex justify-between pr-2 text-right">
                            <span className="w-16 text-right">QTY</span>
                            <span>BID</span>
                        </div>
                        <div className="flex justify-between pl-2">
                            <span>ASK</span>
                            <span className="w-16">QTY</span>
                        </div>
                    </div>
                    <div className="grid grid-cols-2 gap-px px-2 pb-2 bg-border-strong">
                        <div className="bg-bg-surface p-0.5 rounded-l-md overflow-hidden">
                            <DepthBar side="bid" levels={snap.bids} />
                        </div>
                        <div className="bg-bg-surface p-0.5 rounded-r-md overflow-hidden">
                            <DepthBar side="ask" levels={snap.asks} />
                        </div>
                    </div>
                    <SpreadRow snap={snap} />
                </>
            ) : (
                <div className={`flex items-center justify-center h-40 text-sm ${classMap.dim}`}>
                    {loading ? "fetching…" : "no data"}
                </div>
            )}
        </Card>
    );
}

// ── page ──────────────────────────────────────────────────────────────────────
export default function OrderbookPage() {
    return (
        <div className="p-4 w-full max-w-[1600px] mx-auto">
            <div className="grid grid-cols-1 lg:grid-cols-2 2xl:grid-cols-3 gap-6">
                {PRESETS.map((p) => (
                    <OrderbookPanel key={`${p.exchange}-${p.symbol}`} exchange={p.exchange} symbol={p.symbol} />
                ))}
            </div>
        </div>
    );
}
