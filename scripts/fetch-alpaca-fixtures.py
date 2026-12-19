#!/usr/bin/env python3
"""Fetch real US equity snapshots, 1-minute SIP bars, and news from Alpaca Market Data API
into `crates/cream-core/data/alpaca_real_fixture.json` for deterministic replay & dashboard mocks."""

import concurrent.futures
import json
import os
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Load .env safely without printing values
env = dict(os.environ)
env_path = ROOT / ".env"
if env_path.exists():
    for line in env_path.read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        env.setdefault(k.strip(), v.strip().strip('"').strip("'") )

headers = {
    "APCA-API-KEY-ID": env["ALPACA_KEY"],
    "APCA-API-SECRET-KEY": env["ALPACA_SECRET"],
    "Accept": "application/json",
}


def alpaca_get(url: str) -> dict:
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=20) as resp:
        return json.loads(resp.read().decode("utf-8"))


SYMBOLS = [
    # Core 11 showcase + highlights (real liquid US companies)
    "NVDA", "TSLA", "PLTR", "AMD", "CRWD", "META", "AAPL", "MSFT", "AVGO", "NFLX", "COIN",
    # Remaining 89 real US equities across tech, semis, financials, healthcare, industrials, energy, consumer
    "AMZN", "GOOGL", "UBER", "SHOP", "SNOW", "PANW", "ARM", "TSM", "JPM", "GS",
    "V", "MA", "LLY", "UNH", "NVO", "COST", "WMT", "HD", "CAT", "DE",
    "BA", "LMT", "RTX", "GE", "XOM", "CVX", "NEE", "DIS", "SPOT", "ABNB",
    "DASH", "APP", "RDDT", "HOOD", "SOFI", "MRVL", "MU", "INTC", "QCOM", "ORCL",
    "CRM", "NOW", "ADBE", "INTU", "DDOG", "NET", "ZS", "OKTA", "MDB", "MELI",
    "SE", "NU", "RKLB", "ASTS", "IONQ", "SMCI", "VRT", "CEG", "VST", "ANET",
    "KLAC", "LRCX", "ASML", "AMAT", "TXN", "ADI", "ON", "NXPI", "MSTR", "PYPL",
    "AFRM", "TOST", "DUOL", "CAVA", "CMG", "SBUX", "NKE", "LULU", "DECK", "CELH",
    "ISRG", "VRTX", "REGN", "CRSP", "HIMS", "TEM", "SOUN", "AXON", "TTD",
]
assert len(SYMBOLS) == 100 and len(set(SYMBOLS)) == 100, f"got {len(SYMBOLS)}"

end_dt = datetime.now(timezone.utc)
start_dt = end_dt - timedelta(days=5)


def fetch_snapshots_chunk(chunk_syms: list[str]) -> dict:
    chunk = ",".join(chunk_syms)
    url = f"https://data.alpaca.markets/v2/stocks/snapshots?symbols={urllib.parse.quote(chunk)}&feed=sip"
    return alpaca_get(url)


def fetch_bars_single(sym: str) -> tuple[str, list]:
    params = {
        "timeframe": "1Min",
        "start": start_dt.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "end": end_dt.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "limit": "62",
        "adjustment": "raw",
        "feed": "sip",
        "sort": "desc",
    }
    url = f"https://data.alpaca.markets/v2/stocks/{urllib.parse.quote(sym)}/bars?" + urllib.parse.urlencode(params)
    data = alpaca_get(url)
    return sym, data.get("bars") or []


def fetch_news_chunk(chunk_syms: list[str]) -> list:
    chunk = ",".join(chunk_syms)
    url = f"https://data.alpaca.markets/v1beta1/news?symbols={urllib.parse.quote(chunk)}&limit=50&sort=desc"
    return alpaca_get(url).get("news") or []


# Parallel fetch: snapshots (2 calls), 1Min bars (100 tiny single-symbol calls, 12 workers), news (5 batch calls)
snapshots: dict[str, dict] = {}
bars_by_sym: dict[str, list] = {}
news_by_sym: dict[str, dict] = {}

with concurrent.futures.ThreadPoolExecutor(max_workers=12) as pool:
    snap_futs = [pool.submit(fetch_snapshots_chunk, SYMBOLS[i : i + 50]) for i in range(0, 100, 50)]
    bar_futs = [pool.submit(fetch_bars_single, s) for s in SYMBOLS]
    news_futs = [pool.submit(fetch_news_chunk, SYMBOLS[i : i + 20]) for i in range(0, 100, 20)]

    for f in snap_futs:
        snapshots.update(f.result())
    for f in bar_futs:
        sym, blist = f.result()
        bars_by_sym[sym] = blist
    for f in news_futs:
        for item in f.result():
            headline = (item.get("headline") or "").strip()
            source = (item.get("source") or "Alpaca News").strip()
            created = item.get("created_at") or ""
            if not headline:
                continue
            for s in item.get("symbols", []):
                if s in SYMBOLS and s not in news_by_sym:
                    news_by_sym[s] = {
                        "headline": headline,
                        "source": source,
                        "created_at": created,
                    }

# Fill any missing news for top 15 symbols in parallel
missing_top = [s for s in SYMBOLS[:15] if s not in news_by_sym]
if missing_top:
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        futs = {pool.submit(fetch_news_chunk, [s]): s for s in missing_top}
        for f, s in futs.items():
            for item in f.result():
                headline = (item.get("headline") or "").strip()
                if headline:
                    news_by_sym[s] = {
                        "headline": headline,
                        "source": (item.get("source") or "Alpaca News").strip(),
                        "created_at": item.get("created_at") or "",
                    }
                    break

print(
    f"Fetched {len(snapshots)} snapshots, {len(bars_by_sym)} bar series "
    f"(min={min(len(v) for v in bars_by_sym.values())}), {len(news_by_sym)} real news headlines"
)

out = {
    "fetched_utc": end_dt.strftime("%Y-%m-%dT%H:%M:%SZ"),
    "feed": "alpaca_sip",
    "symbols": [],
}

for sym in SYMBOLS:
    snap = snapshots.get(sym, {})
    lt = snap.get("latestTrade") or {}
    lq = snap.get("latestQuote") or {}
    db = snap.get("dailyBar") or {}
    pdb = snap.get("prevDailyBar") or {}

    raw_bars = list(reversed(bars_by_sym.get(sym, [])[:62]))
    if not raw_bars:
        # Fallback to dailyBar if an individual bar fetch returned empty
        p = round(float(lt.get("p") or db.get("c") or 50.0), 2)
        raw_bars = [{"t": end_dt.strftime("%Y-%m-%dT%H:%M:%SZ"), "c": p, "v": 1000}]
    while len(raw_bars) < 62:
        raw_bars.insert(0, raw_bars[0])
    raw_bars = raw_bars[-62:]

    last_px = round(float(lt.get("p") or raw_bars[-1]["c"]), 2)
    prev_close = round(float(pdb.get("c") or raw_bars[0]["c"]), 2)
    bid = round(float(lq.get("bp") or max(0.01, last_px - 0.01)), 2)
    ask = round(float(lq.get("ap") or last_px + 0.01), 2)
    if bid <= 0 or ask <= 0 or ask < bid or (ask - bid) / max(last_px, 1.0) > 0.05:
        bid = round(max(0.01, last_px - 0.01), 2)
        ask = round(last_px + 0.01, 2)
    bid_sz = max(10, int(lq.get("bs") or 100))
    ask_sz = max(10, int(lq.get("as") or 100))

    series = [
        {"t": b["t"], "c": round(float(b["c"]), 2), "v": int(b["v"])}
        for b in raw_bars
    ]
    ninfo = news_by_sym.get(sym)
    out["symbols"].append(
        {
            "symbol": sym,
            "last": last_px,
            "prev_close": prev_close,
            "bid": bid,
            "ask": ask,
            "bid_size": bid_sz,
            "ask_size": ask_sz,
            "daily_volume": int(db.get("v") or sum(x["v"] for x in series)),
            "headline": ninfo["headline"] if ninfo else None,
            "news_source": ninfo["source"] if ninfo else "Alpaca News",
            "news_created_at": ninfo["created_at"] if ninfo else None,
            "bars": series,
        }
    )

data_dir = ROOT / "crates/cream-core/data"
data_dir.mkdir(parents=True, exist_ok=True)
out_path = data_dir / "alpaca_real_fixture.json"
out_path.write_text(json.dumps(out, separators=(",", ":")))

print(f"Wrote {out_path} ({out_path.stat().st_size / 1024:.1f} KB)")
for item in out["symbols"][:11]:
    mv = ((item["last"] - item["prev_close"]) / item["prev_close"] * 100.0) if item["prev_close"] else 0.0
    print(
        f"  {item['symbol']:5s} last=${item['last']:7.2f} prev=${item['prev_close']:7.2f} "
        f"({mv:+6.2f}%) vol={item['daily_volume']:>11,d} | {(item['headline'] or '(no news)')[:68]}"
    )
