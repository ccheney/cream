export type CreamEnvironment = "PAPER" | "LIVE";

export function parseCreamEnvironment(value: string | undefined): CreamEnvironment {
	const environment = value ?? "PAPER";

	if (environment === "PAPER" || environment === "LIVE") {
		return environment;
	}

	throw new Error(`CREAM_ENV must be PAPER or LIVE, received: ${environment}`);
}
