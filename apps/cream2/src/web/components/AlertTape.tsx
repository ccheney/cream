import { formatRelativeTime, formatSignedPercent, formatVolume, signalLabel } from "@/lib/format";
import type { ScannerAlertData } from "@/lib/types";

type AlertTapeProps = {
	alerts: ScannerAlertData[];
	modeLabel?: string;
	now: number;
	onClear: () => void;
};

export function AlertTape({ alerts, modeLabel, now, onClear }: AlertTapeProps) {
	return (
		<section className="panel alert-panel" aria-label="Live alert tape">
			<div className="panel__heading alert-panel__heading">
				<div className="panel__title">
					<span className="panel__indicator" />
					<div>
						<h2>Live Alert Tape</h2>
						<p>{alerts.length} local alerts buffered</p>
					</div>
				</div>
				<div className="alert-actions">
					{modeLabel ? <span className="mode-pill">{modeLabel}</span> : null}
					<button className="ghost-button" type="button" onClick={onClear}>
						Clear alerts
					</button>
				</div>
			</div>

			{alerts.length === 0 ? (
				<div className="empty-tape">Waiting for scanner alerts</div>
			) : (
				<div className="alert-tape" aria-live="polite">
					{alerts.map((alert) => (
						<AlertRow alert={alert} key={`${alert.symbol}-${alert.timestamp}`} now={now} />
					))}
				</div>
			)}
		</section>
	);
}

function AlertRow({ alert, now }: { alert: ScannerAlertData; now: number }) {
	return (
		<article className="alert-row">
			<div className="alert-row__primary">
				<div>
					<strong>{alert.symbol}</strong>
					<span>{formatRelativeTime(alert.timestamp, now)}</span>
				</div>
				<div className="alert-row__signals">
					{alert.signals.map((signal) => (
						<span className={`signal-pill signal-pill--${signal}`} key={signal}>
							{signalLabel(signal)}
						</span>
					))}
				</div>
			</div>
			<div className="alert-row__metrics">
				<Metric label="Price" value={`$${alert.price.toFixed(2)}`} />
				<Metric label="Vol Ratio" value={`${alert.volumeRatio.toFixed(2)}x`} />
				<Metric label="Move" value={formatSignedPercent(alert.priceChangePct)} />
				<Metric label="Gap" value={formatSignedPercent(alert.gapPct)} />
				<Metric label="Bar Vol" value={formatVolume(alert.volume)} />
				<Metric label="Avg Vol" value={formatVolume(alert.avgVolume)} />
			</div>
		</article>
	);
}

function Metric({ label, value }: { label: string; value: string }) {
	return (
		<div className="alert-metric">
			<span>{label}</span>
			<strong>{value}</strong>
		</div>
	);
}
