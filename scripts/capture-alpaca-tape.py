#!/usr/bin/env python3
"""Capture a real 5-minute market-hours Alpaca SIP snapshot (trades, NBBO quotes, news,
prior-session closes, and 60s dollar-volume baselines) for 1:1 real-time replay through Cream.

Default window: Friday 2026-12-18 09:31:00–09:36:00 ET (14:31:00Z–14:36:00Z),
with 60s pre-roll warmup from 09:30:00–09:31:00 ET (14:30:00Z–14:31:00Z).
"""

import argparse
import concurrent.futures
import json
import os
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Load .env safely without printing secret values
env = dict(os.environ)
env_path = ROOT / ".env"
if env_path.exists():
    for line in env_path.read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        env.setdefault(k.strip(), v.strip().strip('"').strip("'"))

HEADERS = {
    "APCA-API-KEY-ID": env["ALPACA_KEY"],
    "APCA-API-SECRET-KEY": env["ALPACA_SECRET"],
    "Accept": "application/json",
}

PRESET_UNIVERSES = {
    "dec18": {
        "date": "2026-12-18",
        "start_utc": "14:31:00",
        "symbols": [
            ("ZS", "Cybersecurity"),
            ("NTSK", "Cybersecurity"),
            ("S", "Cybersecurity"),
            ("VZ", "Telecom"),
            ("KO", "Consumer"),
            ("NUE", "Materials"),
            ("PATH", "Software"),
            ("FUL", "Materials"),
            ("GOOG", "Tech"),
            ("RTX", "Defense"),
            ("CRWD", "Cybersecurity"),
            ("PANW", "Cybersecurity"),
            ("NVDA", "Semis"),
            ("TSLA", "AutoTech"),
        ],
    },
    "dec16": {
        "date": "2026-12-16",
        "start_utc": "14:31:00",
        "symbols": [
            # Real issuer guidance & earnings catalysts during 2026-12-16 09:31-09:33 ET
            ("JBL", "EMS"),       # Jabil Q1 results & raises full-year outlook!
            ("APG", "Industrials"),  # APi Group updates 2026 outlook & $10B 2027 revenue target
            ("PGR", "Insurance"), # Progressive Nov financial results
            ("VZ", "Telecom"),    # Verizon wireless infrastructure contract
            ("VST", "Utilities"), # Vistra PT raised (+162 bps)
            ("TMO", "LifeSci"),   # Thermo Fisher PT raised (+86 bps)
            ("SMMT", "Biotech"),  # Summit Therapeutics PT raised (-177 bps fade)
            ("DOW", "Materials"), # Dow PT lowered (bearish)
            ("FISV", "Fintech"),  # Fiserv PT raised
            ("FOUR", "Fintech"),  # Shift4 upgraded + PT raised
            # Sector peers & market benchmarks
            ("FLEX", "EMS"),      # EMS peer for JBL
            ("CLS", "EMS"),       # EMS peer for JBL
            ("NVDA", "Semis"),
            ("TSLA", "AutoTech"),
        ],
    },
}

DEFAULT_UNIVERSE = PRESET_UNIVERSES["dec16"]["symbols"]


def alpaca_get(url: str) -> dict:
    req = urllib.request.Request(url, headers=HEADERS)
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def parse_rfc3339_ms(ts: str) -> int:
    # Handle nanosecond ISO strings like 2026-12-18T14:31:00.123456789Z
    ts_clean = ts.rstrip("Z")
    if "." in ts_clean:
        head, frac = ts_clean.split(".", 1)
        frac = (frac + "000000")[:6]
        dt = datetime.fromisoformat(f"{head}.{frac}+00:00")
    else:
        dt = datetime.fromisoformat(f"{ts_clean}+00:00")
    return int(dt.timestamp() * 1000)


def fmt_ms_utc(ms: int) -> str:
    dt = datetime.fromtimestamp(ms / 1000.0, tz=timezone.utc)
    return dt.strftime("%Y-%m-%dT%H:%M:%S.") + f"{ms % 1000:03d}Z"


def fetch_daily_baselines(symbols: list[str], trade_date: str) -> dict[str, dict]:
    end_d = datetime.strptime(trade_date, "%Y-%m-%d").replace(tzinfo=timezone.utc)
    start_d = end_d - timedelta(days=10)
    params = {
        "symbols": ",".join(symbols),
        "timeframe": "1Day",
        "start": start_d.strftime("%Y-%m-%dT00:00:00Z"),
        "end": (end_d - timedelta(minutes=1)).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "adjustment": "raw",
        "feed": "sip",
        "limit": "500",
    }
    url = "https://data.alpaca.markets/v2/stocks/bars?" + urllib.parse.urlencode(params)
    data = alpaca_get(url)
    bars_map = data.get("bars") or {}
    out: dict[str, dict] = {}
    for sym in symbols:
        blist = bars_map.get(sym) or []
        if blist:
            prior = blist[-1]
            prior_close = round(float(prior["c"]), 2)
            prior_date = prior["t"][:10]
            avg_daily_dv = sum(float(b["c"]) * float(b["v"]) for b in blist) / len(blist)
            # Average regular-session minute dollar volume (390 min/day), floored at $100k
            baseline_60s = max(100_000.0, round(avg_daily_dv / 390.0, 2))
        else:
            prior_close = 100.0
            prior_date = (end_d - timedelta(days=1)).strftime("%Y-%m-%d")
            baseline_60s = 250_000.0
        out[sym] = {
            "prior_close": prior_close,
            "prior_date": prior_date,
            "baseline_60s_usd": baseline_60s,
        }
    return out


def fetch_trades_for_symbol(sym: str, start_iso: str, end_iso: str, max_pages: int = 8) -> list[dict]:
    raw: list[dict] = []
    pt = None
    for _ in range(max_pages):
        params = {
            "start": start_iso,
            "end": end_iso,
            "limit": "10000",
            "feed": "sip",
        }
        if pt:
            params["page_token"] = pt
        url = f"https://data.alpaca.markets/v2/stocks/{urllib.parse.quote(sym)}/trades?" + urllib.parse.urlencode(params)
        resp = alpaca_get(url)
        batch = resp.get("trades") or []
        raw.extend(batch)
        pt = resp.get("next_page_token")
        if not pt or not batch:
            break

    # Coalesce ultra-dense sub-100ms bursts (>4000 trades) while keeping 100% exact volume & real prices
    if len(raw) <= 4000:
        out = []
        for idx, t in enumerate(raw):
            ms = parse_rfc3339_ms(t["t"])
            out.append({
                "kind": "trade",
                "ts_ms": ms,
                "ts": fmt_ms_utc(ms),
                "symbol": sym,
                "trade_id": int(t.get("i") or (idx + 1)),
                "exchange": str(t.get("x") or "Q"),
                "price": round(float(t["p"]), 4),
                "size": int(t.get("s") or 0),
                "conditions": [str(c) for c in (t.get("c") or ["@"])],
                "tape": str(t.get("z") or "C"),
            })
        return out

    # Preserve exact real prices & total share volume in 100ms buckets
    buckets: dict[int, dict] = {}
    for idx, t in enumerate(raw):
        ms = parse_rfc3339_ms(t["t"])
        bkey = ms // 100
        sz = int(t.get("s") or 0)
        px = round(float(t["p"]), 4)
        conds = [str(c) for c in (t.get("c") or ["@"])]
        if bkey not in buckets:
            buckets[bkey] = {
                "kind": "trade",
                "ts_ms": ms,
                "ts": fmt_ms_utc(ms),
                "symbol": sym,
                "trade_id": int(t.get("i") or (idx + 1)),
                "exchange": str(t.get("x") or "Q"),
                "price": px,
                "size": sz,
                "conditions": conds,
                "tape": str(t.get("z") or "C"),
            }
        else:
            cur = buckets[bkey]
            cur["size"] += sz
            cur["price"] = px
            cur["ts_ms"] = ms
            cur["ts"] = fmt_ms_utc(ms)
    return [buckets[k] for k in sorted(buckets.keys())]


def fetch_quotes_for_symbol(sym: str, start_iso: str, end_iso: str, max_pages: int = 8) -> list[dict]:
    raw: list[dict] = []
    pt = None
    for _ in range(max_pages):
        params = {
            "start": start_iso,
            "end": end_iso,
            "limit": "10000",
            "feed": "sip",
        }
        if pt:
            params["page_token"] = pt
        url = f"https://data.alpaca.markets/v2/stocks/{urllib.parse.quote(sym)}/quotes?" + urllib.parse.urlencode(params)
        resp = alpaca_get(url)
        batch = resp.get("quotes") or []
        raw.extend(batch)
        pt = resp.get("next_page_token")
        if not pt or not batch:
            break

    # Emit every NBBO bid/ask price change (throttled to >=50ms) OR periodic 250ms freshness tick
    out: list[dict] = []
    last_bp = None
    last_ap = None
    last_ms = -10_000
    for q in raw:
        bp = round(float(q.get("bp") or 0.0), 4)
        ap = round(float(q.get("ap") or 0.0), 4)
        bs = int(q.get("bs") or 0)
        as_ = int(q.get("as") or 0)
        if bp <= 0.0 or ap <= 0.0 or ap < bp:
            continue
        ms = parse_rfc3339_ms(q["t"])
        price_changed = (bp != last_bp) or (ap != last_ap)
        if (price_changed and ms - last_ms >= 50) or (ms - last_ms >= 250):
            out.append({
                "kind": "quote",
                "ts_ms": ms,
                "ts": fmt_ms_utc(ms),
                "symbol": sym,
                "bid_exchange": str(q.get("bx") or "Q"),
                "bid_price": bp,
                "bid_size": max(1, bs),
                "ask_exchange": str(q.get("ax") or "P"),
                "ask_price": ap,
                "ask_size": max(1, as_),
                "conditions": [str(c) for c in (q.get("c") or ["R"])],
                "tape": str(q.get("z") or "C"),
            })
            last_bp = bp
            last_ap = ap
            last_ms = ms
    return out


def fetch_news(symbols: list[str], start_iso: str, end_iso: str) -> list[dict]:
    sym_set = set(symbols)
    out: list[dict] = []
    seen_ids: set[str] = set()
    pt = None
    for _ in range(10):
        params = {
            "symbols": ",".join(symbols),
            "start": start_iso,
            "end": end_iso,
            "limit": "50",
            "sort": "asc",
        }
        if pt:
            params["page_token"] = pt
        url = "https://data.alpaca.markets/v1beta1/news?" + urllib.parse.urlencode(params)
        resp = alpaca_get(url)
        batch = resp.get("news") or []
        for n in batch:
            nid = str(n.get("id") or "")
            if not nid or nid in seen_ids:
                continue
            syms = [s for s in (n.get("symbols") or []) if s in sym_set]
            if not syms:
                continue
            seen_ids.add(nid)
            ms = parse_rfc3339_ms(n["created_at"])
            out.append({
                "kind": "news",
                "ts_ms": ms,
                "ts": fmt_ms_utc(ms),
                "id": nid,
                "headline": (n.get("headline") or "").strip(),
                "summary": (n.get("summary") or "").strip(),
                "author": (n.get("author") or "Alpaca News").strip(),
                "source": (n.get("source") or "Alpaca News").strip(),
                "url": (n.get("url") or "").strip(),
                "symbols": syms,
            })
        pt = resp.get("next_page_token")
        if not pt or not batch:
            break
    out.sort(key=lambda x: x["ts_ms"])
    return out


def main() -> None:
    parser = argparse.ArgumentParser(description="Capture real 5-min Alpaca SIP tape for Cream live replay")
    parser.add_argument("--preset", choices=sorted(PRESET_UNIVERSES.keys()), default="dec16", help="Curated market-open preset (default: dec16 with JBL issuer guidance raise)")
    parser.add_argument("--date", default=None, help="Override trading date YYYY-MM-DD")
    parser.add_argument("--start-utc", default=None, help="Override live window start HH:MM:SS UTC")
    parser.add_argument("--duration-secs", type=int, default=300, help="Live replay duration in seconds (default: 300 = 5m)")
    parser.add_argument("--warmup-secs", type=int, default=60, help="Pre-roll warmup window in seconds (default: 60)")
    parser.add_argument("--out", default=None)
    args = parser.parse_args()

    preset = PRESET_UNIVERSES[args.preset]
    trade_date = args.date or preset["date"]
    start_utc = args.start_utc or preset["start_utc"]
    universe = preset["symbols"]
    out_file = args.out or str(ROOT / f".cream-data/alpaca_5m_{args.preset}_tape.json")

    window_start = datetime.strptime(f"{trade_date}T{start_utc}Z", "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    warmup_start = window_start - timedelta(seconds=args.warmup_secs)
    window_end = window_start + timedelta(seconds=args.duration_secs)

    warmup_iso = warmup_start.strftime("%Y-%m-%dT%H:%M:%SZ")
    start_iso = window_start.strftime("%Y-%m-%dT%H:%M:%SZ")
    end_iso = window_end.strftime("%Y-%m-%dT%H:%M:%SZ")
    window_start_ms = int(window_start.timestamp() * 1000)

    symbols = [s for s, _ in universe]
    sector_map = dict(universe)

    print(f"Capturing real Alpaca SIP tape ({args.preset}): warmup={warmup_iso}..{start_iso}, live={start_iso}..{end_iso} ({len(symbols)} symbols)")
    baselines = fetch_daily_baselines(symbols, trade_date)

    all_events: list[dict] = []
    per_sym_stats: dict[str, tuple[int, int]] = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        trade_futs = {pool.submit(fetch_trades_for_symbol, s, warmup_iso, end_iso): s for s in symbols}
        quote_futs = {pool.submit(fetch_quotes_for_symbol, s, warmup_iso, end_iso): s for s in symbols}
        news_fut = pool.submit(fetch_news, symbols, warmup_iso, end_iso)

        trades_by_sym = {s: f.result() for f, s in trade_futs.items()}
        quotes_by_sym = {s: f.result() for f, s in quote_futs.items()}
        news_events = news_fut.result()

        for s in symbols:
            tl = trades_by_sym[s]
            ql = quotes_by_sym[s]
            per_sym_stats[s] = (len(tl), len(ql))
            all_events.extend(tl)
            all_events.extend(ql)
        all_events.extend(news_events)

    # Sort deterministically by (ts_ms, kind priority: quote -> news -> trade)
    kind_order = {"quote": 0, "news": 1, "trade": 2}
    all_events.sort(key=lambda ev: (ev["ts_ms"], kind_order.get(ev["kind"], 3)))

    warmup_events = [ev for ev in all_events if ev["ts_ms"] < window_start_ms]
    live_events = [ev for ev in all_events if ev["ts_ms"] >= window_start_ms]

    symbol_meta = []
    for s in symbols:
        b = baselines[s]
        symbol_meta.append({
            "symbol": s,
            "sector": sector_map[s],
            "prior_close": b["prior_close"],
            "prior_date": b["prior_date"],
            "baseline_60s_usd": b["baseline_60s_usd"],
        })

    payload = {
        "schema_version": 1,
        "source": "alpaca_sip_historical",
        "trading_date": trade_date,
        "warmup_start_utc": warmup_iso,
        "window_start_utc": start_iso,
        "window_end_utc": end_iso,
        "duration_secs": args.duration_secs,
        "symbols": symbol_meta,
        "warmup_events": warmup_events,
        "live_events": live_events,
    }

    out_path = Path(out_file)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(payload, separators=(",", ":")))

    size_mb = out_path.stat().st_size / (1024 * 1024)
    print(f"Wrote {out_path} ({size_mb:.2f} MB)")
    print(f"  Warmup events: {len(warmup_events):,d} | Live 5m events: {len(live_events):,d} | Real news: {len(news_events)}")
    for s in symbols:
        tc, qc = per_sym_stats[s]
        b = baselines[s]
        print(f"  {s:5s} ({sector_map[s]:13s}) prior=${b['prior_close']:7.2f} base60s=${b['baseline_60s_usd']:>11,.0f} | trades={tc:4d} quotes={qc:4d}")
    print("\nReal Alpaca News in window:")
    for n in news_events:
        offset_s = (n["ts_ms"] - window_start_ms) / 1000.0
        print(f"  t={offset_s:+6.1f}s | {n['ts']} | {n['symbols']} | {n['headline'][:75]}")


if __name__ == "__main__":
    main()
