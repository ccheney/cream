import { Link } from "@tanstack/react-router";
import { useScannerLiveState } from "@/lib/use-scanner-live";
import { AlertTape } from "./AlertTape";
import { EnvironmentStatus } from "./EnvironmentStatus";
import { RuntimeCards } from "./RuntimeCards";
import { SignalMix } from "./SignalMix";

export function ScannerLivePage() {
	const state = useScannerLiveState();

	return (
		<div className="scanner-shell">
			<header className="scanner-topbar">
				<div className="brand">
					<div className="brand__mark">Cream</div>
					<div className="brand__rule" />
					<div className="brand__section">Scanner Live</div>
				</div>
				<div className="scanner-connections">
					<EnvironmentStatus />
					<Link className="nav-link" to="/portfolio">
						Portfolio
					</Link>
				</div>
			</header>

			<section className="scanner-hero">
				<div>
					<p className="panel-label">Scanner Live</p>
					<h1>Realtime anomaly tape</h1>
					{state.subtitle ? <p>{state.subtitle}</p> : null}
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
