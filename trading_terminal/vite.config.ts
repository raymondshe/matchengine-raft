import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// Dev proxy mirrors the nginx routes the container uses. Defaults point at
// the live OrbStack fleet; override them for the local perp MVP:
//   TERMINAL_MD_UPSTREAM=http://127.0.0.1:24800
//   TERMINAL_DESK_UPSTREAM=http://127.0.0.1:24500
const env = (globalThis as typeof globalThis & { process?: { env?: Record<string, string | undefined> } }).process?.env ?? {};
const mdTarget = env.TERMINAL_MD_UPSTREAM ?? "http://ws-fx-eu-02.match-eu-1.example";
const mdOptionsTarget = env.TERMINAL_MD_OPTIONS_UPSTREAM ?? "http://ws-options-qqq.match-eu-1.example";
const deskTarget = env.TERMINAL_DESK_UPSTREAM ?? "http://orders.match-eu-1.example";

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      "/md/ws": {
        target: mdTarget,
        ws: true,
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/md/, ""),
      },
      "/md/stream": {
        target: mdTarget,
        ws: true,
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/md/, ""),
      },
      "/md": {
        target: mdTarget,
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/md/, ""),
      },
      "/mdopt/ws": {
        target: mdOptionsTarget,
        ws: true,
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/mdopt/, ""),
      },
      "/mdopt/stream": {
        target: mdOptionsTarget,
        ws: true,
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/mdopt/, ""),
      },
      "/mdopt": {
        target: mdOptionsTarget,
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/mdopt/, ""),
      },
      "/api/v1": {
        target: deskTarget,
        changeOrigin: true,
        ws: true,
      },
      "/demo/api": {
        target: deskTarget,
        changeOrigin: true,
        ws: true,
      },
      "/api/v3": {
        target: deskTarget,
        changeOrigin: true,
      },
      "/fapi/v1": {
        target: deskTarget,
        changeOrigin: true,
      },
      "/options/v1": {
        target: deskTarget,
        changeOrigin: true,
      },
      "/eapi/v1": {
        target: deskTarget,
        changeOrigin: true,
      },
    },
  },
});
