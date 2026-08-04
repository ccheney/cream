/// <reference types="vite/client" />

interface ImportMetaEnv {
	readonly CREAM_ENV: "PAPER" | "LIVE";
}

interface ImportMeta {
	readonly env: ImportMetaEnv;
}
