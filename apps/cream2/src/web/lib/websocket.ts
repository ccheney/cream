import { useEffect, useState } from "react";
import type { ServerMessage } from "./types";

const HEARTBEAT_MS = 20_000;
const RECONNECT_MS = 2_000;

type ScannerSocketState = {
	connected: boolean;
	lastMessage: ServerMessage | null;
	lastError: string | null;
};

export function useScannerSocket(): ScannerSocketState {
	const [state, setState] = useState<ScannerSocketState>({
		connected: false,
		lastMessage: null,
		lastError: null,
	});

	useEffect(() => {
		let closed = false;
		let activeSocket: WebSocket | null = null;
		let reconnectTimer: number | undefined;
		let heartbeatTimer: number | undefined;

		const connect = () => {
			const protocol = window.location.protocol === "https:" ? "wss" : "ws";
			const socket = new WebSocket(`${protocol}://${window.location.host}/ws`);
			activeSocket = socket;

			socket.onopen = () => {
				setState((current) => ({ ...current, connected: true, lastError: null }));
				subscribeToScanner(socket);
				heartbeatTimer = window.setInterval(() => {
					if (socket.readyState === WebSocket.OPEN) {
						socket.send(JSON.stringify({ type: "ping" }));
					}
				}, HEARTBEAT_MS);
			};

			socket.onmessage = (event) => {
				try {
					const message = JSON.parse(event.data as string) as ServerMessage;
					setState((current) => ({ ...current, lastMessage: message }));
				} catch {
					setState((current) => ({
						...current,
						lastError: "Received invalid WebSocket message",
					}));
				}
			};

			socket.onerror = () => {
				setState((current) => ({ ...current, lastError: "WebSocket error" }));
			};

			socket.onclose = () => {
				window.clearInterval(heartbeatTimer);
				setState((current) => ({ ...current, connected: false }));

				if (!closed) {
					reconnectTimer = window.setTimeout(connect, RECONNECT_MS);
				}
			};
		};

		connect();

		return () => {
			closed = true;
			window.clearTimeout(reconnectTimer);
			window.clearInterval(heartbeatTimer);
			activeSocket?.close();
		};
	}, []);

	return state;
}

function subscribeToScanner(socket: WebSocket): void {
	socket.send(JSON.stringify({ type: "subscribe", channels: ["scanner"] }));
	socket.send(JSON.stringify({ type: "request_state", channel: "scanner" }));
}
