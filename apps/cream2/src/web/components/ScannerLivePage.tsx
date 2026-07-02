import { Link } from "@tanstack/react-router";
import { useScannerLiveState } from "@/lib/use-scanner-live";
import { AlertTape } from "./AlertTape";
import { ConnectionBadge } from "./ConnectionBadge";
import { RuntimeCards } from "./RuntimeCards";
import { SignalMix } from "./SignalMix";

export function ScannerLivePage() {
	const state = useScannerLiveState();

	return (
		<div className="scanner-shell">
			<header className="scanner-topbar">
				<div className="brand">
					<div className="brand__mark">CREAM</div>
					<div className="brand__rule" />
					<div className="brand__section">Scanner Live</div>
				</div>
				<div className="scanner-connections">
					<ConnectionBadge connected={state.connected} label="API WebSocket" />
					<ConnectionBadge
						connected={state.scannerConnected}
						label="Scanner Stream"
						offLabel="Degraded"
					/>
					<Link className="nav-link" to="/portfolio">
						Portfolio
					</Link>
				</div>
			</header>

			<section className="scanner-hero">
				<div>
					<p className="panel-label">Scanner Live</p>
					<h1>Realtime anomaly tape</h1>
					<p>{state.subtitle}</p>
				</div>
			</section>

			<RuntimeCards status={state.status} />

			<div className="scanner-grid">
				<SignalMix alerts={state.alerts} />
				<AlertTape
					alerts={state.alerts}
					modeLabel={state.demoEnabled ? "Simulated loop" : undefined}
					now={state.now}
					onClear={state.clearAlerts}
				/>
			</div>
		</div>
	);
}
