#!/usr/bin/env python3
"""Check when Kalshi BTC 15-minute up/down markets are listed and opened.

The script uses Kalshi's public Get Markets endpoint, so no API key is needed.
It reports two different timings:

* listed lead: ``open_time - created_time``
* trading window: ``close_time - open_time``

Usage:
    python scripts/check_kalshi_btc15m_open.py
    python scripts/check_kalshi_btc15m_open.py --count 20
    python scripts/check_kalshi_btc15m_open.py --timezone Asia/Taipei
    python scripts/check_kalshi_btc15m_open.py --past-hours 24
"""

from __future__ import annotations

import argparse
import json
import ssl
import statistics
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError


DEFAULT_BASE_URL = "https://external-api.kalshi.com/trade-api/v2"
DEFAULT_SERIES = "KXBTC15M"
MAX_PAGE_SIZE = 1000
HEADERS = {
    "Accept": "application/json",
    "User-Agent": "velociraptor-kalshi-market-timing/1.0",
}


def ssl_context() -> ssl.SSLContext:
    """Build a verified TLS context, using certifi on Python.org macOS builds."""
    try:
        import certifi
    except ImportError:
        return ssl.create_default_context()
    return ssl.create_default_context(cafile=certifi.where())


def parse_timestamp(value: str) -> datetime:
    """Parse an RFC 3339 timestamp returned by Kalshi."""
    if value.endswith("Z"):
        value = value[:-1] + "+00:00"
    parsed = datetime.fromisoformat(value)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed


def fetch_markets(
    base_url: str,
    series: str,
    min_close_ts: int,
    pages: int,
    timeout: float,
) -> list[dict]:
    """Fetch KXBTC15M markets, following Get Markets cursors."""
    markets: list[dict] = []
    cursor = ""

    for _ in range(pages):
        params: dict[str, str | int] = {
            "series_ticker": series,
            "min_close_ts": min_close_ts,
            "limit": MAX_PAGE_SIZE,
        }
        if cursor:
            params["cursor"] = cursor

        url = f"{base_url.rstrip('/')}/markets?{urllib.parse.urlencode(params)}"
        request = urllib.request.Request(url, headers=HEADERS)
        try:
            with urllib.request.urlopen(
                request, timeout=timeout, context=ssl_context()
            ) as response:
                payload = json.load(response)
        except urllib.error.HTTPError as error:
            detail = error.read().decode("utf-8", errors="replace")
            raise RuntimeError(f"Kalshi returned HTTP {error.code}: {detail}") from error
        except urllib.error.URLError as error:
            raise RuntimeError(f"could not reach Kalshi: {error.reason}") from error

        page_markets = payload.get("markets")
        if not isinstance(page_markets, list):
            raise RuntimeError("Kalshi response does not contain a markets list")
        markets.extend(page_markets)

        cursor = payload.get("cursor", "")
        if not cursor or not page_markets:
            break

    return markets


def format_timestamp(value: datetime, output_tz: ZoneInfo) -> str:
    return value.astimezone(output_tz).isoformat(timespec="seconds")


def format_duration(value: timedelta) -> str:
    total_seconds = round(value.total_seconds())
    sign = "-" if total_seconds < 0 else ""
    total_seconds = abs(total_seconds)
    days, remainder = divmod(total_seconds, 86_400)
    hours, remainder = divmod(remainder, 3_600)
    minutes, seconds = divmod(remainder, 60)

    parts = []
    if days:
        parts.append(f"{days}d")
    if hours or days:
        parts.append(f"{hours}h")
    if minutes or hours or days:
        parts.append(f"{minutes}m")
    if seconds or not parts:
        parts.append(f"{seconds}s")
    return sign + " ".join(parts)


def timing_rows(markets: list[dict]) -> list[dict]:
    rows = []
    for market in markets:
        try:
            created = parse_timestamp(market["created_time"])
            opened = parse_timestamp(market["open_time"])
            closed = parse_timestamp(market["close_time"])
        except (KeyError, TypeError, ValueError):
            continue

        rows.append(
            {
                "ticker": market.get("ticker", ""),
                "status": market.get("status", "unknown"),
                "created": created,
                "opened": opened,
                "closed": closed,
                "listed_lead": opened - created,
                "trading_window": closed - opened,
            }
        )

    rows.sort(key=lambda row: (row["opened"], row["ticker"]))
    return rows


def print_summary(rows: list[dict]) -> None:
    listed_seconds = [row["listed_lead"].total_seconds() for row in rows]
    window_seconds = [row["trading_window"].total_seconds() for row in rows]

    print("\nSummary over all fetched markets:")
    print(
        "  listed before scheduled open: "
        f"min {format_duration(timedelta(seconds=min(listed_seconds)))}, "
        f"median {format_duration(timedelta(seconds=statistics.median(listed_seconds)))}, "
        f"max {format_duration(timedelta(seconds=max(listed_seconds)))}"
    )
    print(
        "  scheduled open-to-close:      "
        f"min {format_duration(timedelta(seconds=min(window_seconds)))}, "
        f"median {format_duration(timedelta(seconds=statistics.median(window_seconds)))}, "
        f"max {format_duration(timedelta(seconds=max(window_seconds)))}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Check when Kalshi BTC 15-minute up/down markets open"
    )
    parser.add_argument(
        "--series",
        default=DEFAULT_SERIES,
        help=f"Kalshi series ticker (default: {DEFAULT_SERIES})",
    )
    parser.add_argument(
        "--count",
        type=int,
        default=12,
        help="number of chronologically earliest rows to display (default: 12)",
    )
    parser.add_argument(
        "--past-hours",
        type=float,
        default=0,
        help="also include markets that closed this many hours ago (default: 0)",
    )
    parser.add_argument(
        "--pages",
        type=int,
        default=1,
        help="maximum API pages to fetch, up to 1000 markets each (default: 1)",
    )
    parser.add_argument(
        "--timezone",
        default="UTC",
        help="IANA timezone used for output, for example Asia/Taipei (default: UTC)",
    )
    parser.add_argument(
        "--base-url",
        default=DEFAULT_BASE_URL,
        help=f"Kalshi API base URL (default: {DEFAULT_BASE_URL})",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=15.0,
        help="HTTP timeout in seconds (default: 15)",
    )
    args = parser.parse_args()

    if args.count <= 0:
        parser.error("--count must be positive")
    if args.pages <= 0:
        parser.error("--pages must be positive")
    if args.past_hours < 0:
        parser.error("--past-hours cannot be negative")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")

    try:
        output_tz = ZoneInfo(args.timezone)
    except ZoneInfoNotFoundError:
        parser.error(f"unknown timezone: {args.timezone}")

    queried_at = datetime.now(timezone.utc)
    min_close_ts = int(time.time() - args.past_hours * 3_600)

    try:
        markets = fetch_markets(
            base_url=args.base_url,
            series=args.series,
            min_close_ts=min_close_ts,
            pages=args.pages,
            timeout=args.timeout,
        )
    except RuntimeError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    rows = timing_rows(markets)
    if not rows:
        print(f"No {args.series} markets with timing fields were returned.", file=sys.stderr)
        return 1

    print(f"Series: {args.series}")
    print(f"Queried: {format_timestamp(queried_at, output_tz)}")
    print(f"Timezone: {args.timezone}")
    print("listed lead = open_time - created_time")
    print("trading window = close_time - open_time")

    for row in rows[: args.count]:
        print(f"\n{row['ticker']} [{row['status']}]")
        print(f"  created:        {format_timestamp(row['created'], output_tz)}")
        print(f"  scheduled open: {format_timestamp(row['opened'], output_tz)}")
        print(f"  scheduled close:{format_timestamp(row['closed'], output_tz):>26}")
        print(f"  listed lead:    {format_duration(row['listed_lead'])}")
        print(f"  trading window: {format_duration(row['trading_window'])}")

    print_summary(rows)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
