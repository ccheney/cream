import { createRootRoute, createRoute, createRouter, Outlet } from "@tanstack/react-router";
import { DashboardPage } from "./components/DashboardPage";
import { ScannerLivePage } from "./components/ScannerLivePage";

const rootRoute = createRootRoute({
	component: () => <Outlet />,
});

const indexRoute = createRoute({
	getParentRoute: () => rootRoute,
	path: "/",
	component: ScannerLivePage,
});

const scannerRoute = createRoute({
	getParentRoute: () => rootRoute,
	path: "/scanner",
	component: ScannerLivePage,
});

const portfolioRoute = createRoute({
	getParentRoute: () => rootRoute,
	path: "/portfolio",
	component: DashboardPage,
});

const routeTree = rootRoute.addChildren([indexRoute, scannerRoute, portfolioRoute]);

export const router = createRouter({ routeTree });

declare module "@tanstack/react-router" {
	interface Register {
		router: typeof router;
	}
}
