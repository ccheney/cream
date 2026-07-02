import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ScannerAlertData, ScannerRuntimeStatus } from "./types";

const DEMO_INTERVAL_MS = 1_800;
const DEMO_SEED_COUNT = 14;

const DEMO_ALERTS: Omit<ScannerAlertData, "timestamp">[] = [
	{
		symbol: "NVDA",
		signals: ["volume_spike", "price_move"],
		price: 182.42,
		volume: 8_240_000,
		avgVolume: 2_610_000,
		volumeRatio: 3.16,
		priceChangePct: 2.42,
		gapPct: 0.68,
		approxAtr: 4.92,
	},
	{
		symbol: "TSLA",
		signals: ["gap", "volume_spike"],
		price: 241.03,
		volume: 5_920_000,
		avgVolume: 1_740_000,
		volumeRatio: 3.4,
		priceChangePct: -1.18,
		gapPct: -3.05,
		approxAtr: 7.14,
	},
	{
		symbol: "AMD",
		signals: ["price_move"],
		price: 166.8,
		volume: 3_860_000,
		avgVolume: 1_940_000,
		volumeRatio: 1.99,
		priceChangePct: 2.88,
		gapPct: 0.22,
		approxAtr: 3.86,
	},
	{
		symbol: "SMCI",
		signals: ["volume_spike", "gap"],
		price: 49.62,
		volume: 2_450_000,
		avgVolume: 640_000,
		volumeRatio: 3.83,
		priceChangePct: 4.2,
		gapPct: 2.18,
		approxAtr: 2.44,
	},
	{
		symbol: "PLTR",
		signals: ["volume_spike"],
		price: 81.28,
		volume: 7_120_000,
		avgVolume: 2_260_000,
		volumeRatio: 3.15,
		priceChangePct: 1.04,
		gapPct: 0.12,
		approxAtr: 2.18,
	},
	{
		symbol: "AAPL",
		signals: ["gap"],
		price: 213.22,
		volume: 2_720_000,
		avgVolume: 1_980_000,
		volumeRatio: 1.37,
		priceChangePct: -0.64,
		gapPct: -1.72,
		approxAtr: 2.95,
	},
	{
		symbol: "COIN",
		signals: ["price_move", "volume_spike"],
		price: 256.7,
		volume: 1_840_000,
		avgVolume: 520_000,
		volumeRatio: 3.54,
		priceChangePct: 3.72,
		gapPct: 1.28,
		approxAtr: 8.64,
	},
	{
		symbol: "MSTR",
		signals: ["price_move"],
		price: 431.55,
		volume: 910_000,
		avgVolume: 402_000,
		volumeRatio: 2.26,
		priceChangePct: -3.34,
		gapPct: -0.86,
		approxAtr: 18.2,
	},
	{
		symbol: "META",
		signals: ["volume_spike", "gap"],
		price: 642.38,
		volume: 1_760_000,
		avgVolume: 710_000,
		volumeRatio: 2.48,
		priceChangePct: 1.46,
		gapPct: 1.82,
		approxAtr: 6.7,
	},
	{
		symbol: "HOOD",
		signals: ["volume_spike", "price_move"],
		price: 44.18,
		volume: 4_620_000,
		avgVolume: 1_100_000,
		volumeRatio: 4.2,
		priceChangePct: 5.08,
		gapPct: 0.94,
		approxAtr: 1.52,
	},
	{
		symbol: "SHOP",
		signals: ["gap"],
		price: 118.74,
		volume: 980_000,
		avgVolume: 690_000,
		volumeRatio: 1.42,
		priceChangePct: 0.58,
		gapPct: 2.34,
		approxAtr: 3.04,
	},
	{
		symbol: "SNOW",
		signals: ["price_move", "gap"],
		price: 172.11,
		volume: 1_220_000,
		avgVolume: 620_000,
		volumeRatio: 1.97,
		priceChangePct: -2.72,
		gapPct: -2.14,
		approxAtr: 4.4,
	},
	{
		symbol: "CRWD",
		signals: ["volume_spike"],
		price: 386.04,
		volume: 790_000,
		avgVolume: 260_000,
		volumeRatio: 3.04,
		priceChangePct: 1.22,
		gapPct: 0.2,
		approxAtr: 7.02,
	},
	{
		symbol: "RIVN",
		signals: ["volume_spike", "price_move", "gap"],
		price: 15.42,
		volume: 9_820_000,
		avgVolume: 2_180_000,
		volumeRatio: 4.5,
		priceChangePct: -4.86,
		gapPct: -2.94,
		approxAtr: 0.86,
	},
	{
		symbol: "UBER",
		signals: ["price_move"],
		price: 91.64,
		volume: 2_040_000,
		avgVolume: 1_180_000,
		volumeRatio: 1.73,
		priceChangePct: 2.08,
		gapPct: 0.36,
		approxAtr: 2.1,
	},
	{
		symbol: "ARM",
		signals: ["gap", "volume_spike"],
		price: 158.92,
		volume: 1_540_000,
		avgVolume: 430_000,
		volumeRatio: 3.58,
		priceChangePct: 2.62,
		gapPct: 3.24,
		approxAtr: 5.82,
	},
];

export function useScannerDemoFeed(enabled: boolean) {
	const cursorRef = useRef(0);
	const totalRef = useRef(184);
	const [status, setStatus] = useState(() => createDemoStatus(totalRef.current));
	const nextAlert = useCallback(() => createDemoAlert(cursorRef.current++, Date.now()), []);
	const seedAlerts = useCallback(() => {
		cursorRef.current = DEMO_SEED_COUNT;
		return createSeedAlerts(Date.now());
	}, []);

	useEffect(() => {
		if (!enabled) {
			return;
		}

		totalRef.current += 1;
		setStatus(createDemoStatus(totalRef.current));
		const timer = window.setInterval(() => {
			totalRef.current += 1;
			setStatus(createDemoStatus(totalRef.current));
		}, DEMO_INTERVAL_MS);

		return () => window.clearInterval(timer);
	}, [enabled]);

	return useMemo(
		() => ({
			status,
			nextAlert,
			seedAlerts,
		}),
		[nextAlert, seedAlerts, status],
	);
}

export function createSeedAlerts(now: number): ScannerAlertData[] {
	return Array.from({ length: DEMO_SEED_COUNT }, (_, index) =>
		createDemoAlert(index, now - index * 9_000),
	);
}

function createDemoAlert(index: number, timestampMs: number): ScannerAlertData {
	const base = DEMO_ALERTS[index % DEMO_ALERTS.length];
	if (!base) {
		throw new Error("Missing demo scanner alert");
	}
	const cycle = Math.floor(index / DEMO_ALERTS.length);
	const wave = ((index % 5) - 2) * 0.03;
	const volumeBump = 1 + (cycle % 4) * 0.04;

	return {
		...base,
		price: round(base.price * (1 + wave), 2),
		volume: Math.round(base.volume * volumeBump),
		avgVolume: Math.round(base.avgVolume * (1 + (cycle % 3) * 0.02)),
		volumeRatio: round(base.volumeRatio + (cycle % 4) * 0.11, 2),
		priceChangePct: round(base.priceChangePct + wave * 10, 2),
		gapPct: round(base.gapPct - wave * 6, 2),
		timestamp: new Date(timestampMs).toISOString(),
	};
}

function createDemoStatus(totalAlerts: number): ScannerRuntimeStatus {
	const timestamp = new Date().toISOString();

	return {
		active: true,
		symbolsTracked: 16,
		totalAlerts,
		alertsLastHour: 42 + (totalAlerts % 9),
		streamConnected: false,
		lastStatusAt: timestamp,
		timestamp,
		message: "Weekend simulation is looping because the live scanner stream is unavailable.",
	};
}

function round(value: number, precision: number): number {
	const factor = 10 ** precision;
	return Math.round(value * factor) / factor;
}
