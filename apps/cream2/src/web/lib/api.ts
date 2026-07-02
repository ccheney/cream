import type { ApiHealth, ScannerAlertData, ScannerRuntimeStatus } from "./types";

async function fetchJson<T>(path: string): Promise<T> {
	const response = await fetch(path, {
		headers: { Accept: "application/json" },
	});

	if (!response.ok) {
		throw new Error(`${path} failed with ${response.status}`);
	}

	return (await response.json()) as T;
}

export function getScannerStatus(): Promise<ScannerRuntimeStatus> {
	return fetchJson<ScannerRuntimeStatus>("/api/scanner/status");
}

export function getScannerAlerts(): Promise<ScannerAlertData[]> {
	return fetchJson<ScannerAlertData[]>("/api/scanner/alerts");
}

export function getHealth(): Promise<ApiHealth> {
	return fetchJson<ApiHealth>("/health");
}
