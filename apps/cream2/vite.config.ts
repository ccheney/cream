import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
	plugins: [react()],
	resolve: {
		alias: {
			"@": new URL("./src/web", import.meta.url).pathname,
		},
	},
	server: {
		cors: false,
		hmr: {
			path: "/vite-hmr",
		},
		port: 5173,
		proxy: {
			"/api": {
				target: "http://localhost:3011",
				changeOrigin: true,
			},
			"/health": {
				target: "http://localhost:3011",
				changeOrigin: true,
			},
			"/ws": {
				target: "http://localhost:3011",
				changeOrigin: true,
				ws: true,
			},
		},
	},
	build: {
		outDir: "dist/web",
	},
});
