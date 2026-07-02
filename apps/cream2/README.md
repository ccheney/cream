# Cream Scanner Live

Minimal scanner-only dashboard and API.

## Env Vars

| Variable | Default | Purpose |
| --- | --- | --- |
| `PORT` | `3011` | Rust API HTTP/WebSocket port |
| `API_HOST` | `127.0.0.1` | Rust API bind host |
| `STREAM_PROXY_URL` | `http://localhost:50052` | Existing `alpaca-stream-proxy` gRPC endpoint |
| `SCANNER_ALERT_BUFFER_SIZE` | `100` | In-memory API alert buffer |
| `SCANNER_STATUS_POLL_MS` | `15000` | Scanner status poll interval |

## Run

Start the existing stream proxy:

```bash
CREAM_ENV=PAPER ALPACA_KEY=... ALPACA_SECRET=... cargo run -p alpaca-stream-proxy
```

Start the scanner API:

```bash
bun --cwd apps/cream2 run dev:api
```

Start the dashboard:

```bash
bun --cwd apps/cream2 run dev:web
```

Open [http://127.0.0.1:5173](http://127.0.0.1:5173).

## Flow

```text
alpaca-stream-proxy ScannerService
  -> gRPC StreamScannerAlerts/GetScannerStatus
cream2-api
  -> WebSocket /ws and REST /api/scanner/*
scanner dashboard
  -> Scanner Live UI
```

The API does not detect scanner signals. The proxy owns live Alpaca bars, rolling windows,
candidate ranking, cooldowns, and alert emission.

## Troubleshooting No Alerts

Check API health:

```bash
curl http://127.0.0.1:3011/health
```

If `scannerStreamConnected` is false, confirm the proxy is running on `STREAM_PROXY_URL`.

Check scanner status:

```bash
curl http://127.0.0.1:3011/api/scanner/status
```

If status is inactive or symbols tracked is zero, inspect the stream proxy logs and its scanner
configuration. Alerts only appear when the proxy emits `ScannerAlert` events; quiet market periods
can legitimately produce an empty tape.
