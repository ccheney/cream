import { signalLabel } from "@/lib/format";
import type { ScannerAlertData, ScannerSignal } from "@/lib/types";

const SIGNALS: ScannerSignal[] = ["volume_spike", "price_move", "gap"];

type SignalMixProps = {
	alerts: ScannerAlertData[];
};

export function SignalMix({ alerts }: SignalMixProps) {
	const totals = SIGNALS.map((signal) => ({
		signal,
		count: alerts.reduce(
			(total, alert) => total + alert.signals.filter((item) => item === signal).length,
			0,
		),
	}));

	return (
		<section className="panel signal-panel" aria-label="Signal mix">
			<div className="panel__heading">
				<span className="panel__indicator" />
				<div>
					<h2>Signal Mix</h2>
					<p>Local buffer, last {alerts.length}</p>
				</div>
			</div>
			<div className="signal-list">
				{totals.map(({ signal, count }) => (
					<div className="signal-row" key={signal}>
						<span className={`signal-pill signal-pill--${signal}`}>{signalLabel(signal)}</span>
						<strong>{count}</strong>
					</div>
				))}
			</div>
		</section>
	);
}
