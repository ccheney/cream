type ConnectionBadgeProps = {
	label: string;
	connected: boolean;
	offLabel?: string;
};

export function ConnectionBadge({
	label,
	connected,
	offLabel = "Disconnected",
}: ConnectionBadgeProps) {
	return (
		<span className={`connection-badge ${connected ? "is-connected" : "is-degraded"}`}>
			<span className="connection-badge__dot" />
			{label}: {connected ? "Connected" : offLabel}
		</span>
	);
}
