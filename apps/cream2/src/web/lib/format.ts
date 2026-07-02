import type { ScannerSignal } from "./types";

export function formatSignedPercent(value: number): string {
	return `${value >= 0 ? "+" : ""}${value.toFixed(2)}%`;
}

export function formatVolume(value: number): string {
	if (value >= 1_000_000_000) {
		return `${(value / 1_000_000_000).toFixed(2)}B`;
	}

	if (value >= 1_000_000) {
		return `${(value / 1_000_000).toFixed(2)}M`;
	}

	if (value >= 1_000) {
		return `${(value / 1_000).toFixed(1)}K`;
	}

	return value.toLocaleString();
}

export function formatRelativeTime(timestamp: string, now: number): string {
	const elapsedMs = now - Date.parse(timestamp);
	const elapsedSeconds = Math.max(0, Math.floor(elapsedMs / 1000));

	if (elapsedSeconds < 60) {
		return `${elapsedSeconds}s ago`;
	}

	const elapsedMinutes = Math.floor(elapsedSeconds / 60);

	if (elapsedMinutes < 60) {
		return `${elapsedMinutes}m ago`;
	}

	return `${Math.floor(elapsedMinutes / 60)}h ago`;
}

export function formatStatusTime(timestamp: string | undefined): string {
	if (!timestamp) {
		return "Never";
	}

	return new Intl.DateTimeFormat(undefined, {
		hour: "numeric",
		minute: "2-digit",
		second: "2-digit",
	}).format(new Date(timestamp));
}

export function signalLabel(signal: ScannerSignal): string {
	switch (signal) {
		case "volume_spike":
			return "Volume Spike";
		case "price_move":
			return "Price Move";
		case "gap":
			return "Gap";
	}
}
