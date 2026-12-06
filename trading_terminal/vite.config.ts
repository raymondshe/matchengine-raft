import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// Dev proxy mirrors the nginx routes the container uses. Defaults point at
// the live OrbStack fleet; override them for the local perp MVP:
//   TERMINAL_MD_UPSTREAM=http://127.0.0.1:24800
//   TERMINAL_DESK_UPSTREAM=http://127.0.0.1:24500
const env = (globalThis as typeof globalThis & { process?: { env?: Record<string, string | undefined> } }).process?.env ?? {};
const mdTarget = env.TERMINAL_MD_UPSTREAM ?? "http://ws-fx-eu-02.match-eu-1.example";
const deskTarget = env.TERMINAL_DESK_UPSTREAM ?? "http://orders.match-eu-1.example";

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      "/md/ws": {
        target: mdTarget,
        ws: true,
        rewrite: (path) => path.replace(/^\/md/, ""),
      },
      "/md/stream": {
        target: mdTarget,
        ws: true,
        rewrite: (path) => path.replace(/^\/md/, ""),
      },
      "/md": {
        target: mdTarget,
        rewrite: (path) => path.replace(/^\/md/, ""),
      },
      "/demo/api": {
        target: deskTarget,
      },
    },
  },
});
