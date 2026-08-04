import { describe, expect, test } from "bun:test";
import { parseCreamEnvironment } from "./environment";

describe("parseCreamEnvironment", () => {
	test("defaults to PAPER", () => {
		expect(parseCreamEnvironment(undefined)).toBe("PAPER");
	});

	test.each(["PAPER", "LIVE"])("accepts %s", (environment) => {
		expect(parseCreamEnvironment(environment)).toBe(environment);
	});

	test("rejects unsupported environments", () => {
		expect(() => parseCreamEnvironment("production")).toThrow(
			"CREAM_ENV must be PAPER or LIVE, received: production",
		);
	});
});
