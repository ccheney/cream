import { formatStatusTime } from "@/lib/format";
import type { ScannerRuntimeStatus } from "@/lib/types";

type RuntimeCardsProps = {
	status: ScannerRuntimeStatus | undefined;
};

type RuntimeCardProps = {
	label: string;
	value: string;
	tone?: "normal" | "success" | "warning";
};

export function RuntimeCards({ status }: RuntimeCardsProps) {
	const state = status?.active ? "Active" : "Inactive";

	return (
		<section className="panel runtime-panel" aria-label="Scanner runtime">
			<div className="panel__heading">
				<span className="panel__indicator" />
				<div>
					<h2>Runtime</h2>
					<p>Last status {formatStatusTime(status?.lastStatusAt ?? status?.timestamp)}</p>
				</div>
			</div>
			<div className="runtime-grid">
				<RuntimeCard label="State" value={state} tone={status?.active ? "success" : "warning"} />
				<RuntimeCard label="Symbols Tracked" value={String(status?.symbolsTracked ?? 0)} />
				<RuntimeCard label="Alerts Total" value={String(status?.totalAlerts ?? 0)} />
				<RuntimeCard label="Alerts / Hour" value={String(status?.alertsLastHour ?? 0)} />
			</div>
			{status?.message ? <p className="runtime-message">{status.message}</p> : null}
		</section>
	);
}

function RuntimeCard({ label, value, tone = "normal" }: RuntimeCardProps) {
	return (
		<div className={`runtime-card runtime-card--${tone}`}>
			<span>{label}</span>
			<strong>{value}</strong>
		</div>
	);
}
