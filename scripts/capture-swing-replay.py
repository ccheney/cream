#!/usr/bin/env python3
"""Capture 35+ real trading days of multi-segment Alpaca SIP daily + hourly bars and real Alpaca
News across all 6 Cream market segments for compressed multi-week swing replay (0-5 trades/day).

Outputs `.cream-data/alpaca_30d_swing_tape.json` (100% real Alpaca SIP bars & real news).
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

# 60 high-signal equities across all 6 user-selected market segments (10 per segment)
SWING_UNIVERSE = [
    # 1. AI, Semiconductors & Cloud Infrastructure (10)
    ("NVDA", "NVIDIA", "ai_semis_cloud"),
    ("AVGO", "Broadcom", "ai_semis_cloud"),
    ("AMD", "Advanced Micro Devices", "ai_semis_cloud"),
    ("MRVL", "Marvell Technology", "ai_semis_cloud"),
    ("MU", "Micron Technology", "ai_semis_cloud"),
    ("ARM", "Arm Holdings", "ai_semis_cloud"),
    ("VRT", "Vertiv Holdings", "ai_semis_cloud"),
    ("PLTR", "Palantir Technologies", "ai_semis_cloud"),
    ("JBL", "Jabil", "ai_semis_cloud"),
    ("NBIS", "Nebius Group", "ai_semis_cloud"),
    # 2. Cybersecurity & Enterprise Software (10)
    ("CRWD", "CrowdStrike", "cyber_enterprise"),
    ("PANW", "Palo Alto Networks", "cyber_enterprise"),
    ("ZS", "Zscaler", "cyber_enterprise"),
    ("S", "SentinelOne", "cyber_enterprise"),
    ("NET", "Cloudflare", "cyber_enterprise"),
    ("RBRK", "Rubrik", "cyber_enterprise"),
    ("NTSK", "Netskope", "cyber_enterprise"),
    ("NOW", "ServiceNow", "cyber_enterprise"),
    ("APP", "AppLovin", "cyber_enterprise"),
    ("GTLB", "GitLab", "cyber_enterprise"),
    # 3. Biotech, Pharma & MedTech (10)
    ("LLY", "Eli Lilly", "biotech_healthcare"),
    ("VRTX", "Vertex Pharmaceuticals", "biotech_healthcare"),
    ("ISRG", "Intuitive Surgical", "biotech_healthcare"),
    ("TMO", "Thermo Fisher Scientific", "biotech_healthcare"),
    ("ABBV", "AbbVie", "biotech_healthcare"),
    ("SMMT", "Summit Therapeutics", "biotech_healthcare"),
    ("VKTX", "Viking Therapeutics", "biotech_healthcare"),
    ("HIMS", "Hims & Hers Health", "biotech_healthcare"),
    ("ALNY", "Alnylam Pharmaceuticals", "biotech_healthcare"),
    ("INSM", "Insmed", "biotech_healthcare"),
    # 4. Defense, Aerospace & Robotics (10)
    ("LMT", "Lockheed Martin", "defense_aero_robotics"),
    ("RTX", "RTX Corporation", "defense_aero_robotics"),
    ("GE", "GE Aerospace", "defense_aero_robotics"),
    ("AXON", "Axon Enterprise", "defense_aero_robotics"),
    ("KTOS", "Kratos Defense", "defense_aero_robotics"),
    ("AVAV", "AeroVironment", "defense_aero_robotics"),
    ("RKLB", "Rocket Lab", "defense_aero_robotics"),
    ("ASTS", "AST SpaceMobile", "defense_aero_robotics"),
    ("SYM", "Symbotic", "defense_aero_robotics"),
    ("LHX", "L3Harris Technologies", "defense_aero_robotics"),
    # 5. Energy, Nuclear & Grid Power (10)
    ("CEG", "Constellation Energy", "energy_nuclear_power"),
    ("VST", "Vistra", "energy_nuclear_power"),
    ("GEV", "GE Vernova", "energy_nuclear_power"),
    ("ETN", "Eaton", "energy_nuclear_power"),
    ("PWR", "Quanta Services", "energy_nuclear_power"),
    ("CCJ", "Cameco", "energy_nuclear_power"),
    ("OKLO", "Oklo", "energy_nuclear_power"),
    ("SMR", "NuScale Power", "energy_nuclear_power"),
    ("FSLR", "First Solar", "energy_nuclear_power"),
    ("XOM", "Exxon Mobil", "energy_nuclear_power"),
    # 6. Fintech, Crypto-Adjacent & Consumer Growth (10)
    ("COIN", "Coinbase", "fintech_crypto_consumer"),
    ("HOOD", "Robinhood Markets", "fintech_crypto_consumer"),
    ("MSTR", "Strategy", "fintech_crypto_consumer"),
    ("SOFI", "SoFi Technologies", "fintech_crypto_consumer"),
    ("AFRM", "Affirm Holdings", "fintech_crypto_consumer"),
    ("SHOP", "Shopify", "fintech_crypto_consumer"),
    ("RDDT", "Reddit", "fintech_crypto_consumer"),
    ("NFLX", "Netflix", "fintech_crypto_consumer"),
    ("CAVA", "CAVA Group", "fintech_crypto_consumer"),
    ("TSLA", "Tesla", "fintech_crypto_consumer"),
]


def alpaca_get(url: str) -> dict:
    req = urllib.request.Request(url, headers=HEADERS)
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def fetch_daily_bars(symbols: list[str], start_iso: str, end_iso: str) -> dict[str, list]:
    bars: dict[str, list] = {s: [] for s in symbols}
    for i in range(0, len(symbols), 20):
        chunk = symbols[i : i + 20]
        pt = None
        for _ in range(10):
            params = {
                "symbols": ",".join(chunk),
                "timeframe": "1Day",
                "start": start_iso,
                "end": end_iso,
                "adjustment": "split",
                "feed": "sip",
                "limit": "10000",
            }
            if pt:
                params["page_token"] = pt
            resp = alpaca_get("https://data.alpaca.markets/v2/stocks/bars?" + urllib.parse.urlencode(params))
            for sym, blist in (resp.get("bars") or {}).items():
                bars.setdefault(sym, []).extend(blist)
            pt = resp.get("next_page_token")
            if not pt:
                break
    return bars


def fetch_news_for_chunk(chunk: list[str], start_iso: str, end_iso: str) -> list[dict]:
    out = []
    pt = None
    for _ in range(12):
        params = {
            "symbols": ",".join(chunk),
            "start": start_iso,
            "end": end_iso,
            "limit": "50",
            "sort": "asc",
        }
        if pt:
            params["page_token"] = pt
        resp = alpaca_get("https://data.alpaca.markets/v1beta1/news?" + urllib.parse.urlencode(params))
        batch = resp.get("news") or []
        out.extend(batch)
        pt = resp.get("next_page_token")
        if not pt or not batch:
            break
    return out


def main() -> None:
    parser = argparse.ArgumentParser(description="Capture 30+ trading days of real 6-segment Alpaca SIP data for swing replay")
    parser.add_argument("--end-date", default="2026-12-18", help="Final trading day YYYY-MM-DD")
    parser.add_argument("--replay-days", type=int, default=30, help="Number of active replay trading days")
    parser.add_argument("--lookback-days", type=int, default=25, help="Prior warmup trading days for SMA20/ATR14/avg-vol")
    parser.add_argument("--out", default=str(ROOT / ".cream-data/alpaca_30d_swing_tape.json"))
    args = parser.parse_args()

    end_dt = datetime.strptime(args.end_date, "%Y-%m-%d").replace(tzinfo=timezone.utc) + timedelta(hours=23, minutes=59)
    # Calendar lookback (~110 calendar days easily covers 55+ trading days)
    start_dt = end_dt - timedelta(days=115)
    start_iso = start_dt.strftime("%Y-%m-%dT00:00:00Z")
    end_iso = end_dt.strftime("%Y-%m-%dT%H:%M:%SZ")

    symbols = [s for s, _, _ in SWING_UNIVERSE]
    sym_set = set(symbols)
    meta_by_sym = {s: (co, seg) for s, co, seg in SWING_UNIVERSE}

    print(f"Capturing real 6-segment Alpaca SIP swing dataset ({len(symbols)} symbols, {start_iso[:10]}..{args.end_date})...")
    daily_bars = fetch_daily_bars(symbols, start_iso, end_iso)

    # Determine canonical trading days from NVDA/SPY-like most complete series
    all_dates = sorted({b["t"][:10] for blist in daily_bars.values() for b in blist})
    if len(all_dates) < args.replay_days + 15:
        raise RuntimeError(f"Only got {len(all_dates)} trading dates from Alpaca")
    replay_dates = all_dates[-args.replay_days :]
    warmup_dates = all_dates[: -args.replay_days]
    replay_start_iso = f"{replay_dates[0]}T00:00:00Z"

    print(f"Trading days: {len(warmup_dates)} warmup ({warmup_dates[0]}..{warmup_dates[-1]}) + {len(replay_dates)} replay ({replay_dates[0]}..{replay_dates[-1]})")

    # Fetch real Alpaca News over the replay period in parallel chunks of 10 symbols
    raw_news: list[dict] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        futs = [pool.submit(fetch_news_for_chunk, symbols[i : i + 10], replay_start_iso, end_iso) for i in range(0, len(symbols), 10)]
        for f in futs:
            raw_news.extend(f.result())

    seen_ids = set()
    news_by_date: dict[str, list[dict]] = {d: [] for d in replay_dates}
    total_news = 0
    for n in raw_news:
        nid = str(n.get("id") or "")
        if not nid or nid in seen_ids:
            continue
        matched_syms = [s for s in (n.get("symbols") or []) if s in sym_set]
        if not matched_syms:
            continue
        headline = (n.get("headline") or "").strip()
        if not headline:
            continue
        created = n.get("created_at") or ""
        ndate = created[:10]
        # Map weekend/after-hours news to the next available replay trading day
        target_day = None
        for d in replay_dates:
            if d >= ndate:
                target_day = d
                break
        if not target_day:
            continue
        seen_ids.add(nid)
        news_by_date[target_day].append({
            "id": nid,
            "date": target_day,
            "created_at": created,
            "symbol": matched_syms[0],
            "symbols": matched_syms,
            "source": (n.get("source") or "Alpaca News").strip(),
            "headline": headline,
            "summary": (n.get("summary") or "").strip()[:360],
            "url": (n.get("url") or "").strip(),
        })
        total_news += 1

    # Structure bars per symbol cleanly
    symbol_entries = []
    for sym, company, seg in SWING_UNIVERSE:
        blist = daily_bars.get(sym) or []
        by_day = {b["t"][:10]: b for b in blist}
        ordered = []
        for d in all_dates:
            b = by_day.get(d)
            if b:
                ordered.append({
                    "d": d,
                    "o": round(float(b["o"]), 2),
                    "h": round(float(b["h"]), 2),
                    "l": round(float(b["l"]), 2),
                    "c": round(float(b["c"]), 2),
                    "v": int(b["v"]),
                })
        symbol_entries.append({
            "symbol": sym,
            "company": company,
            "segment": seg,
            "bars": ordered,
        })

    # Flatten chronologically sorted news items
    all_news = []
    for d in replay_dates:
        items = sorted(news_by_date[d], key=lambda x: x["created_at"])
        all_news.extend(items)

    payload = {
        "schema_version": 1,
        "source": "alpaca_sip_daily_6seg",
        "warmup_dates": warmup_dates,
        "replay_dates": replay_dates,
        "symbols": symbol_entries,
        "news": all_news,
    }

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(payload, separators=(",", ":")))
    size_kb = out_path.stat().st_size / 1024
    print(f"Wrote {out_path} ({size_kb:.1f} KB) | {len(symbol_entries)} symbols across 6 segments | {total_news} real news items")

    # Preview strongest real multi-day catalyst breakouts in the 30-day window!
    catalyst_kws = [
        "raises full-year", "raises outlook", "raises guidance", "lifts outlook", "beats",
        "fda", "phase 3", "approval", "contract", "awarded", "partnership", "acquisition",
        "record revenue", "financial results", "quarterly results", "earnings",
    ]
    news_lookup: dict[tuple[str, str], list[str]] = {}
    for n in all_news:
        low = n["headline"].lower()
        if any(k in low for k in catalyst_kws) and "price target" not in low:
            news_lookup.setdefault((n["date"], n["symbol"]), []).append(n["headline"])

    standouts = []
    for entry in symbol_entries:
        sym = entry["symbol"]
        seg = entry["segment"]
        bars = entry["bars"]
        for idx in range(20, len(bars)):
            b = bars[idx]
            if b["d"] not in replay_dates:
                continue
            prev_c = bars[idx - 1]["c"]
            avg_v = sum(x["v"] for x in bars[idx - 20 : idx]) / 20.0
            rel_v = b["v"] / max(avg_v, 1.0)
            ret_1d = (b["c"] - prev_c) / max(prev_c, 0.01) * 100.0
            hls = news_lookup.get((b["d"], sym)) or []
            if hls and rel_v >= 1.5 and ret_1d >= 3.0:
                # Look ahead 5d and 10d real outcome
                fwd5 = ((bars[min(idx + 5, len(bars) - 1)]["c"] - b["c"]) / b["c"] * 100.0)
                standouts.append((b["d"], sym, seg, ret_1d, rel_v, fwd5, hls[0][:72]))

    standouts.sort()
    print(f"\nHigh-conviction real swing breakouts in 30d window ({len(standouts)}):")
    for d, sym, seg, r1, rv, f5, hl in standouts[:20]:
        print(f"  {d} | {sym:5s} ({seg:21s}) | 1d={r1:+5.1f}% vol={rv:4.1f}x | 5d_fwd={f5:+5.1f}% | {hl}")


if __name__ == "__main__":
    main()
