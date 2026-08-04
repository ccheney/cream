export function EnvironmentStatus() {
	const environment = import.meta.env.CREAM_ENV;
	const label = environment === "LIVE" ? "Live" : "Paper";

	return (
		<span className={`environment-status environment-status--${environment.toLowerCase()}`}>
			<span aria-hidden="true" className="environment-status__dot" />
			{label}
		</span>
	);
}
