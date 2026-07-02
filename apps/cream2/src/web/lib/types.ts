export type ScannerSignal = "volume_spike" | "price_move" | "gap";

export type ScannerAlertData = {
	symbol: string;
	signals: ScannerSignal[];
	price: number;
	volume: number;
	avgVolume: number;
	volumeRatio: number;
	priceChangePct: number;
	gapPct: number;
	approxAtr: number;
	timestamp: string;
};

export type ScannerRuntimeStatus = {
	active: boolean;
	symbolsTracked: number;
	totalAlerts: number;
	alertsLastHour: number;
	streamConnected: boolean;
	lastStatusAt?: string;
	timestamp: string;
	message?: string;
};

export type ServerMessage =
	| { type: "subscribed"; channels: string[] }
	| { type: "unsubscribed"; channels: string[] }
	| { type: "pong"; timestamp: string }
	| { type: "scanner_alert"; data: ScannerAlertData }
	| { type: "scanner_status"; data: ScannerRuntimeStatus }
	| { type: "error"; message: string };

export type ApiHealth = {
	ok: boolean;
	uptimeSeconds: number;
	websocketConnections: number;
	scannerStreamConnected: boolean;
	timestamp: string;
};
