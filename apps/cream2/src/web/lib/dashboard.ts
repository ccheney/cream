export type Position = {
	symbol: string;
	side: "long" | "short";
	quantity: number;
	currentPrice: number;
	profitLoss: number;
	thesis: string;
	agentColor: string;
};

export type DashboardSnapshot = {
	totalValue: number;
	todayProfitLoss: number;
	todayProfitLossPercent: number;
	equityCurve: number[];
	positions: Position[];
	updatedAt: string;
};

export const dashboardSnapshot: DashboardSnapshot = {
	totalValue: 152_847.23,
	todayProfitLoss: -1_234.56,
	todayProfitLossPercent: -0.82,
	equityCurve: [
		1_530_000, 1_500_000, 1_482_000, 1_455_000, 1_421_000, 1_392_000, 1_370_000, 1_334_000,
		1_301_000, 1_272_000, 1_238_000, 1_204_000, 1_178_000, 1_142_000, 1_109_000, 1_073_000,
		1_041_000, 1_004_000, 963_000, 929_000, 894_000, 858_000, 823_000, 786_000, 751_000, 712_000,
		681_000, 642_000, 609_000, 572_000, 538_000, 501_000, 468_000, 432_000, 401_000, 363_000,
		331_000, 294_000, 260_000, 224_000, 190_000, 152_847,
	],
	positions: [
		{
			symbol: "AAPL",
			side: "long",
			quantity: 120,
			currentPrice: 213.22,
			profitLoss: 1482.4,
			thesis: "Consumer hardware strength remains intact while services margin supports the long.",
			agentColor: "#10b981",
		},
		{
			symbol: "NVDA",
			side: "long",
			quantity: 45,
			currentPrice: 182.42,
			profitLoss: 2540.18,
			thesis: "AI accelerator demand and networking attach rates keep revisions biased upward.",
			agentColor: "#f5a623",
		},
		{
			symbol: "SPY",
			side: "short",
			quantity: 80,
			currentPrice: 427.18,
			profitLoss: -842.2,
			thesis: "Index hedge offsets portfolio beta while macro breadth remains fragile.",
			agentColor: "#ef4444",
		},
		{
			symbol: "TSLA",
			side: "long",
			quantity: 35,
			currentPrice: 241.03,
			profitLoss: -510.75,
			thesis: "Position is intentionally small until delivery and margin data confirm demand.",
			agentColor: "#8b5cf6",
		},
		{
			symbol: "SPY Jun 19 $430 Put",
			side: "long",
			quantity: 5,
			currentPrice: 8.36,
			profitLoss: 730.0,
			thesis: "Buy $430 Put 061926 anchors downside convexity for the index hedge.",
			agentColor: "#ef4444",
		},
		{
			symbol: "SPY Jun 19 $410 Put",
			side: "short",
			quantity: 5,
			currentPrice: 3.12,
			profitLoss: -215.0,
			thesis: "Sell $410 Put 061926 finances the downside hedge while defining max payout.",
			agentColor: "#ef4444",
		},
		{
			symbol: "NVDA Jul 17 $475 Call",
			side: "long",
			quantity: 3,
			currentPrice: 14.8,
			profitLoss: 1180.0,
			thesis: "Buy $475 Call 071726 keeps upside exposure into semiconductor momentum.",
			agentColor: "#f5a623",
		},
		{
			symbol: "NVDA Jul 17 $500 Call",
			side: "short",
			quantity: 3,
			currentPrice: 7.45,
			profitLoss: -420.0,
			thesis: "Sell $500 Call 071726 caps upside to reduce debit and harvest skew.",
			agentColor: "#f5a623",
		},
		{
			symbol: "MSFT Aug 21 $460 Call",
			side: "long",
			quantity: 2,
			currentPrice: 19.35,
			profitLoss: 390.0,
			thesis: "Buy $460 Call 082126 expresses software earnings strength with limited risk.",
			agentColor: "#10b981",
		},
		{
			symbol: "QQQ Sep 18 $480 Put",
			side: "long",
			quantity: 4,
			currentPrice: 12.9,
			profitLoss: 840.0,
			thesis: "Buy $480 Put 091826 protects against crowded mega-cap unwind.",
			agentColor: "#ef4444",
		},
		{
			symbol: "QQQ Sep 18 $540 Call",
			side: "long",
			quantity: 4,
			currentPrice: 10.15,
			profitLoss: -160.0,
			thesis: "Buy $540 Call 091826 preserves upside participation if breadth expands.",
			agentColor: "#8b5cf6",
		},
		{
			symbol: "IWM Jul 17 $220 Call",
			side: "long",
			quantity: 6,
			currentPrice: 4.65,
			profitLoss: -260.0,
			thesis: "Buy $220 Call 071726 targets small-cap catch-up if yields stabilize.",
			agentColor: "#0ea5e9",
		},
		{
			symbol: "IWM Aug 21 $220 Call",
			side: "long",
			quantity: 6,
			currentPrice: 6.1,
			profitLoss: 310.0,
			thesis: "Buy $220 Call 082126 extends duration on the same small-cap recovery view.",
			agentColor: "#0ea5e9",
		},
	],
	updatedAt: new Date().toISOString(),
};
