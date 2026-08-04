import { Link } from "@tanstack/react-router";
import { dashboardSnapshot, type Position } from "@/lib/dashboard";
import { EnvironmentStatus } from "./EnvironmentStatus";

const CHART_WIDTH = 1000;
const CHART_HEIGHT = 190;

export function DashboardPage() {
	const snapshot = dashboardSnapshot;

	return (
		<div className="dashboard-shell">
			<DashboardHeader updatedAt={snapshot.updatedAt} />
			<ValuePanel
				equityCurve={snapshot.equityCurve}
				todayProfitLoss={snapshot.todayProfitLoss}
				todayProfitLossPercent={snapshot.todayProfitLossPercent}
				totalValue={snapshot.totalValue}
			/>
			<PositionsPanel positions={snapshot.positions} />
		</div>
	);
}

function DashboardHeader({ updatedAt }: { updatedAt: string }) {
	return (
		<header className="topbar">
			<div className="brand">
				<div className="brand__mark">Cream</div>
				<div className="brand__rule" />
				<div className="brand__section">Portfolio</div>
			</div>
			<div className="status">
				<EnvironmentStatus />
				<span className="data-badge">Mock data</span>
				<span className="status__updated">Updated {formatTime(updatedAt)}</span>
				<Link className="nav-link" to="/scanner">
					Scanner Live
				</Link>
			</div>
		</header>
	);
}

type ValuePanelProps = {
	totalValue: number;
	todayProfitLoss: number;
	todayProfitLossPercent: number;
	equityCurve: number[];
};

function ValuePanel({
	totalValue,
	todayProfitLoss,
	todayProfitLossPercent,
	equityCurve,
}: ValuePanelProps) {
	const trend = todayProfitLoss >= 0 ? "profit" : "loss";

	return (
		<section className="value-panel">
			<div className="value-panel__copy">
				<p className="panel-label">Total Value</p>
				<div className="total-value">{formatCurrency(totalValue)}</div>
				<div className={`daily-change daily-change--${trend}`}>
					<span>{formatSignedCurrency(todayProfitLoss)}</span>
					<span>today</span>
					<span>{formatSignedPercent(todayProfitLossPercent)}</span>
				</div>
			</div>
			<div className="value-panel__chart">
				<EquityChart values={equityCurve} trend={trend} />
			</div>
		</section>
	);
}

function EquityChart({ values, trend }: { values: number[]; trend: "profit" | "loss" }) {
	const linePath = buildChartPath(values);
	const areaPath = `${linePath} L ${CHART_WIDTH} ${CHART_HEIGHT} L 0 ${CHART_HEIGHT} Z`;

	return (
		<svg
			aria-label="Portfolio value chart"
			className="equity-chart"
			data-trend={trend}
			preserveAspectRatio="none"
			role="img"
			viewBox={`0 0 ${CHART_WIDTH} ${CHART_HEIGHT}`}
		>
			<defs>
				<linearGradient id="equity-fill" x1="0" x2="0" y1="0" y2="1">
					<stop offset="0%" stopColor="rgba(239, 68, 68, 0.18)" />
					<stop offset="100%" stopColor="rgba(239, 68, 68, 0)" />
				</linearGradient>
			</defs>
			<path className="equity-chart__area" d={areaPath} />
			<path className="equity-chart__line" d={linePath} />
		</svg>
	);
}

function PositionsPanel({ positions }: { positions: Position[] }) {
	return (
		<section className="panel positions-panel">
			<div className="panel__heading">
				<span aria-hidden="true" className="panel__indicator" />
				<h2>Positions</h2>
			</div>
			<table className="positions-table">
				<thead>
					<tr>
						<th>Symbol</th>
						<th>Side</th>
						<th>Qty</th>
						<th>Current</th>
						<th>P/L</th>
						<th className="position-cell--thesis">AI Thesis</th>
					</tr>
				</thead>
				<tbody>
					{positions.map((position) => (
						<PositionRow key={position.symbol} position={position} />
					))}
				</tbody>
			</table>
		</section>
	);
}

function PositionRow({ position }: { position: Position }) {
	const pnlTone = position.profitLoss >= 0 ? "profit" : "loss";
	const thesis = (
		<div className="position-thesis">
			<span style={{ background: position.agentColor }} />
			{position.thesis}
		</div>
	);

	return (
		<>
			<tr className="position-row">
				<td>
					<div className="position-symbol">{position.symbol}</div>
				</td>
				<td className={`position-mono side--${position.side}`}>{position.side}</td>
				<td className="position-mono">{position.quantity}</td>
				<td className="position-mono">{formatCurrency(position.currentPrice)}</td>
				<td className={`position-mono ${pnlTone}`}>{formatSignedCurrency(position.profitLoss)}</td>
				<td className="position-cell--thesis">{thesis}</td>
			</tr>
			<tr className="position-thesis-row">
				<td colSpan={6}>{thesis}</td>
			</tr>
		</>
	);
}

function buildChartPath(values: number[]): string {
	const min = Math.min(...values);
	const max = Math.max(...values);
	const spread = max - min || 1;

	return values
		.map((value, index) => {
			const x = (index / Math.max(values.length - 1, 1)) * CHART_WIDTH;
			const y = 16 + (1 - (value - min) / spread) * (CHART_HEIGHT - 32);
			return `${index === 0 ? "M" : "L"} ${x.toFixed(2)} ${y.toFixed(2)}`;
		})
		.join(" ");
}

function formatCurrency(value: number): string {
	return new Intl.NumberFormat("en-US", {
		style: "currency",
		currency: "USD",
	}).format(value);
}

function formatSignedCurrency(value: number): string {
	const formatted = formatCurrency(Math.abs(value));
	return `${value >= 0 ? "+" : "-"}${formatted}`;
}

function formatSignedPercent(value: number): string {
	return `${value >= 0 ? "+" : ""}${value.toFixed(2)}%`;
}

function formatTime(timestamp: string): string {
	return new Intl.DateTimeFormat(undefined, {
		hour: "numeric",
		minute: "2-digit",
	}).format(new Date(timestamp));
}
