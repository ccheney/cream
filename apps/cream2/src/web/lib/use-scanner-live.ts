import { useQuery } from "@tanstack/react-query";
import type { Dispatch, SetStateAction } from "react";
import { useEffect, useState } from "react";
import { getHealth, getScannerAlerts, getScannerStatus } from "./api";
import { useScannerDemoFeed } from "./scanner-demo";
import type { ScannerAlertData, ScannerRuntimeStatus } from "./types";
import { useScannerSocket } from "./websocket";

const MAX_ALERTS = 50;
const CLOCK_REFRESH_MS = 1_000;
const DEMO_ALERT_INTERVAL_MS = 1_800;

export function useScannerLiveState() {
	const [alerts, setAlerts] = useState<ScannerAlertData[]>([]);
	const [realStatus, setRealStatus] = useState<ScannerRuntimeStatus>();
	const [now, setNow] = useState(() => Date.now());
	const socket = useScannerSocket();
	const statusQuery = useQuery({
		queryKey: ["scanner-status"],
		queryFn: getScannerStatus,
		refetchInterval: 15_000,
	});
	const alertsQuery = useQuery({
		queryKey: ["scanner-alerts"],
		queryFn: getScannerAlerts,
		staleTime: 30_000,
	});
	const healthQuery = useQuery({
		queryKey: ["health"],
		queryFn: getHealth,
		refetchInterval: 15_000,
	});
	const scannerConnected =
		realStatus?.streamConnected ?? healthQuery.data?.scannerStreamConnected ?? false;
	const demoEnabled = !scannerConnected;
	const demo = useScannerDemoFeed(demoEnabled);

	useScannerRestState(statusQuery.data, alertsQuery.data, demoEnabled, setRealStatus, setAlerts);
	useScannerSocketState(socket.lastMessage, setRealStatus, setAlerts);
	useDemoTape(demoEnabled, demo.seedAlerts, demo.nextAlert, setAlerts);
	useClock(setNow);

	return {
		alerts,
		clearAlerts: () => setAlerts([]),
		connected: socket.connected,
		demoEnabled,
		now,
		scannerConnected,
		status: demoEnabled ? demo.status : realStatus,
		subtitle: scannerSubtitle(socket.lastError, scannerConnected, demoEnabled),
	};
}

function useScannerRestState(
	status: ScannerRuntimeStatus | undefined,
	restAlerts: ScannerAlertData[] | undefined,
	demoEnabled: boolean,
	setRealStatus: (status: ScannerRuntimeStatus) => void,
	setAlerts: Dispatch<SetStateAction<ScannerAlertData[]>>,
) {
	useEffect(() => {
		if (status) {
			setRealStatus(status);
		}
	}, [setRealStatus, status]);

	useEffect(() => {
		if (restAlerts && !demoEnabled) {
			setAlerts(restAlerts.slice(0, MAX_ALERTS));
		}
	}, [demoEnabled, restAlerts, setAlerts]);
}

function useScannerSocketState(
	message: ReturnType<typeof useScannerSocket>["lastMessage"],
	setRealStatus: (status: ScannerRuntimeStatus) => void,
	setAlerts: Dispatch<SetStateAction<ScannerAlertData[]>>,
) {
	useEffect(() => {
		if (message?.type === "scanner_alert") {
			setAlerts((current) => [message.data, ...current].slice(0, MAX_ALERTS));
		}

		if (message?.type === "scanner_status") {
			setRealStatus(message.data);
		}
	}, [message, setAlerts, setRealStatus]);
}

function useDemoTape(
	enabled: boolean,
	seedAlerts: () => ScannerAlertData[],
	nextAlert: () => ScannerAlertData,
	setAlerts: Dispatch<SetStateAction<ScannerAlertData[]>>,
) {
	useEffect(() => {
		if (!enabled) {
			return;
		}

		setAlerts(seedAlerts());
		const timer = window.setInterval(() => {
			setAlerts((current) => [nextAlert(), ...current].slice(0, MAX_ALERTS));
		}, DEMO_ALERT_INTERVAL_MS);

		return () => window.clearInterval(timer);
	}, [enabled, nextAlert, seedAlerts, setAlerts]);
}

function useClock(setNow: Dispatch<SetStateAction<number>>) {
	useEffect(() => {
		const timer = window.setInterval(() => setNow(Date.now()), CLOCK_REFRESH_MS);
		return () => window.clearInterval(timer);
	}, [setNow]);
}

function scannerSubtitle(
	error: string | null,
	scannerConnected: boolean,
	demoEnabled: boolean,
): string {
	if (error) {
		return error;
	}

	if (demoEnabled) {
		return "Weekend simulation is looping while the live scanner stream is unavailable.";
	}

	return scannerConnected
		? "Streaming scanner status and alerts from alpaca-stream-proxy."
		: "Scanner proxy is unavailable or no alert stream is connected.";
}
