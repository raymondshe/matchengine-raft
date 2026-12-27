#!/usr/bin/env python3
"""Generate rustdoc and API documentation for the GitHub Pages docs site.

The script builds rustdoc for every Rust crate in the repository (with no
third-party dependency docs), publishes trader-facing client API references
(REST JSON, public WebSocket, private WebSocket, Binance compatibility) into
standalone HTML, extracts the client-facing Actix route catalogue from source,
and writes everything under ``../docs`` for GitHub Pages:

    ../docs/rust/index.html      crate documentation hub
    ../docs/rust/<crate>/...     cargo doc output with working relative links
    ../docs/api/index.html       client REST / public WS / private WS API hub
    ../docs/api/rest-api.html    REST JSON endpoints and payload fields
    ../docs/api/public-websocket.html    public market-data WebSocket API
    ../docs/api/private-websocket.html   private user-data WebSocket API
    ../docs/api/binance-compatibility.html  Binance-shaped mapping and gaps
    ../docs/api/api-reference.html  full product API reference
    ../docs/api/routes.html      source-derived client API route catalogue
    ../docs/api/routes.json      machine-readable route inventory
    ../docs/.nojekyll            serve rustdoc assets as-is on Pages

Usage (from the repository root):

    python3 scripts/generate-rust-docs.py
    python3 scripts/generate-rust-docs.py --skip-rustdoc   # API pages only
    python3 scripts/generate-rust-docs.py --skip-api       # rustdoc only
    python3 scripts/generate-rust-docs.py --skip-build     # reuse target/doc

Only the Python standard library, ``cargo`` and the Rust toolchain are needed.
The script is intentionally safe to re-run; it replaces only the managed
``../docs/rust`` and ``../docs/api`` directories and leaves the rest of the
documentation site untouched.
"""

from __future__ import annotations

import argparse
import html
import os
import posixpath
import re
import shutil
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parent.parent
GITHUB_BLOB = "https://github.com/raymondshe/matchengine-raft/blob/master/"
GITHUB_RAW = "https://raw.githubusercontent.com/raymondshe/matchengine-raft/master/"
GITHUB_REPO = "https://github.com/raymondshe/matchengine-raft"


# ---------------------------------------------------------------------------
# Crate and documentation page configuration
# ---------------------------------------------------------------------------

CRATES = [
    {
        "id": "shared",
        "manifest": "shared/Cargo.toml",
        "title": "Shared crates",
        "subtitle": "matchengine-service · matchengine-ledger-kit",
        "description": (
            "Lightweight service helpers and product-generic ledger infrastructure: "
            "Kubernetes lease/lifecycle utilities, wire framing, Raft gRPC transport, "
            "submit coalescing and the collateral-bridge state machine."
        ),
        "entries": [
            ("matchengine_service", "matchengine-service"),
            ("matchengine_ledger_kit", "matchengine-ledger-kit"),
        ],
        "extra_args": ["--workspace"],
        "private_items": False,
    },
    {
        "id": "match_engine",
        "manifest": "match_engine/Cargo.toml",
        "title": "Match engine",
        "subtitle": "matchengine-raft",
        "description": (
            "The deterministic Raft-replicated matching core: order book and schema v11 "
            "order types, storage/WAL/snapshots, engine API, Raft gRPC transport and "
            "the deterministic market-data tap."
        ),
        "entries": [("matchengine_raft", "matchengine-raft")],
        "extra_args": ["--lib"],
        "private_items": False,
    },
    {
        "id": "ledger",
        "manifest": "ledger/Cargo.toml",
        "title": "Spot ledger",
        "subtitle": "matchengine-ledger",
        "description": (
            "Spot accounts, holds, intents and replicated outbox: ledger API, dispatcher, "
            "ingestor, settlement and escrow bridge."
        ),
        "entries": [("matchengine_ledger", "matchengine-ledger")],
        "extra_args": ["--lib"],
        "private_items": False,
    },
    {
        "id": "perp_ledger",
        "manifest": "perp_ledger/Cargo.toml",
        "title": "Perpetual ledger",
        "subtitle": "matchengine-perp-ledger",
        "description": (
            "Isolated-margin perpetual accounting, positions, risk/funding/liquidation, "
            "intent/outbox API and worker binaries."
        ),
        "entries": [("matchengine_perp_ledger", "matchengine-perp-ledger")],
        "extra_args": ["--lib"],
        "private_items": False,
    },
    {
        "id": "options_ledger",
        "manifest": "options_ledger/Cargo.toml",
        "title": "Options ledger",
        "subtitle": "matchengine-options-ledger",
        "description": (
            "Options-native ledger, pricing/risk models, expiry and risk workers, and "
            "the gRPC API for contracts, intents, positions and user events."
        ),
        "entries": [("matchengine_options_ledger", "matchengine-options-ledger")],
        "extra_args": ["--lib"],
        "private_items": False,
    },
    {
        "id": "delivery_ledger",
        "manifest": "delivery_ledger/Cargo.toml",
        "title": "Delivery ledger",
        "subtitle": "matchengine-delivery-ledger",
        "description": (
            "Inverse base-coin-margined delivery futures ledger plus dispatcher, "
            "ingestor, bridge, mark, expiry and liquidation workers."
        ),
        "entries": [("matchengine_delivery_ledger", "matchengine-delivery-ledger")],
        "extra_args": ["--lib"],
        "private_items": False,
    },
    {
        "id": "order_system",
        "manifest": "order_system/Cargo.toml",
        "title": "Order entry BFF",
        "subtitle": "matchengine-raft-demo",
        "description": (
            "The standalone order-entry BFF and WebSocket edge: native /api/v1 paths, "
            "Spot/Perp/Options Binance-compatible REST adapters, JSON payload types, "
            "public/private WebSocket routes, ledger flows and target routing. This is a "
            "binary crate, so its modules are documented with --document-private-items."
        ),
        "entries": [("matchengine_raft_demo", "matchengine-raft-demo")],
        "extra_args": [],
        "private_items": True,
    },
    {
        "id": "market_data_system",
        "manifest": "market_data_system/Cargo.toml",
        "title": "Market-data system",
        "subtitle": "matchengine-marketdata",
        "description": (
            "Public Binance-style WebSocket market-data hub: stream protocol and JSON "
            "payload encoders, sessions, discovery, Aeron/NATS/JSONL sources, options "
            "mark projection, history/TDengine and the HTTP snapshot endpoints."
        ),
        "entries": [("matchengine_marketdata", "matchengine-marketdata")],
        "extra_args": ["--lib"],
        "private_items": False,
    },
    {
        "id": "k8s_control_plane",
        "manifest": "k8s_control_plane/Cargo.toml",
        "title": "Kubernetes control plane",
        "subtitle": "matchengine-k8s-control-plane",
        "description": (
            "CRD-shaped catalog model, validation, manifest rendering, operator "
            "reconciliation, manager API/GUI, billboard and backup/restore."
        ),
        "entries": [("matchengine_k8s_control_plane", "matchengine-k8s-control-plane")],
        "extra_args": ["--lib"],
        "private_items": False,
    },
]

PAGES = [
    {
        "output": "rest-api.html",
        "title": "REST API — JSON endpoints and payloads",
        "label": "REST API",
        "summary": "Client-facing JSON REST endpoints, tickets, state, limits and errors for Spot, Perpetual, Options and Delivery futures.",
        "intro": """# REST API reference

> Client-facing JSON REST API for Spot, Perpetual, Options and Delivery futures: native BFF
> endpoints plus the Binance-shaped `/api/v3`, `/fapi/v1` and `/eapi/v1` adapters.
>
> See also: [Public WebSocket API](public-websocket.html) · [Private WebSocket API](private-websocket.html) · [Binance compatibility](binance-compatibility.html) · [Full product API reference](api-reference.html)

Composed from [`docs/API_REFERENCE.md`](https://github.com/raymondshe/matchengine-raft/blob/master/docs/API_REFERENCE.md) sections 1–5, 8 and 9 (topology, conventions, Spot/Perpetual/Options/Delivery REST, limits and compatibility).
""",
        "parts": [
            ("docs/API_REFERENCE.md", ["1", "2", "3", "4", "5", "8", "9"]),
        ],
    },
    {
        "output": "public-websocket.html",
        "title": "Public WebSocket API — Binance-style market streams",
        "label": "Public WebSocket API",
        "summary": "Public market-data streams: endpoints, SUBSCRIBE/UNSUBSCRIBE control, stream names, JSON payloads, depth sync, reconnect and limits.",
        "intro": """# Public WebSocket API

> Client-facing public market-data WebSocket API: one market-data hub for Spot, Perpetual and
> Options streams, Binance-style stream names and control frames, combined streams and JSON payloads.
>
> See also: [REST API](rest-api.html) · [Private WebSocket API](private-websocket.html) · [Binance compatibility](binance-compatibility.html) · [Full product API reference](api-reference.html)

Composed from [`docs/API_REFERENCE.md`](https://github.com/raymondshe/matchengine-raft/blob/master/docs/API_REFERENCE.md) §6, [`docs/MARKET_DATA_WEBSOCKET.md`](https://github.com/raymondshe/matchengine-raft/blob/master/docs/MARKET_DATA_WEBSOCKET.md) §5–12 and [`docs/options/OPTIONS_BINANCE_API.md`](https://github.com/raymondshe/matchengine-raft/blob/master/docs/options/OPTIONS_BINANCE_API.md) §7.
""",
        "parts": [
            ("docs/API_REFERENCE.md", ["6"]),
            ("docs/MARKET_DATA_WEBSOCKET.md", ["5", "6", "7", "8", "9", "10", "11", "12"]),
            ("docs/options/OPTIONS_BINANCE_API.md", ["7"]),
        ],
    },
    {
        "output": "private-websocket.html",
        "title": "Private WebSocket API — user data, listen keys and reconnect",
        "label": "Private WebSocket API",
        "summary": "Private user-data sockets for Spot, Perpetual and Options: listen keys, snapshots, overview patches, normalized events, assets/events feeds and replay.",
        "intro": """# Private WebSocket API

> Client-facing private user-data WebSocket API: listen-key lifecycle, the unified desk/options
> sockets, account/order/position frames, reconnect cursors and resync behavior.
>
> See also: [REST API](rest-api.html) · [Public WebSocket API](public-websocket.html) · [Binance compatibility](binance-compatibility.html) · [Full product API reference](api-reference.html)

Composed from [`docs/API_REFERENCE.md`](https://github.com/raymondshe/matchengine-raft/blob/master/docs/API_REFERENCE.md) §7 and [`docs/options/OPTIONS_BINANCE_API.md`](https://github.com/raymondshe/matchengine-raft/blob/master/docs/options/OPTIONS_BINANCE_API.md) §8.
""",
        "parts": [
            ("docs/API_REFERENCE.md", ["7"]),
            ("docs/options/OPTIONS_BINANCE_API.md", ["8"]),
        ],
    },
    {
        "output": "binance-compatibility.html",
        "title": "Binance compatibility — REST, public streams and user data",
        "label": "Binance compatibility",
        "summary": "Binance-shaped Spot, Perpetual and Options REST/WebSocket contracts, authentication, rate limits, deviations and gaps.",
        "intro": """# Binance compatibility contract

> How the local order-entry BFF and market-data hub map Binance's Spot `/api/v3`, Perpetual
> `/fapi/v1` and Options `/eapi/v1` REST and WebSocket surfaces onto this platform.
>
> See also: [REST API](rest-api.html) · [Public WebSocket API](public-websocket.html) · [Private WebSocket API](private-websocket.html) · [Full product API reference](api-reference.html)

Composed from [`docs/options/OPTIONS_BINANCE_API.md`](https://github.com/raymondshe/matchengine-raft/blob/master/docs/options/OPTIONS_BINANCE_API.md) sections 1–9, 11 and 12 (contract, auth, REST, public/private WebSocket streams, deviations and rate limits).
""",
        "parts": [
            ("docs/options/OPTIONS_BINANCE_API.md", ["1", "2", "3", "4", "5", "6", "7", "8", "9", "11", "12"]),
        ],
    },
    {
        "source": "docs/API_REFERENCE.md",
        "output": "api-reference.html",
        "title": "Product API reference — Spot, Perpetual, Options and Delivery",
        "label": "Full product API reference",
        "summary": "The complete client-facing reference in one page: REST JSON payloads, public/private WebSocket APIs and Binance compatibility map.",
    },
]
PAGE_BY_SOURCE = {page["source"]: page["output"] for page in PAGES if "source" in page}
PAGE_OUTPUTS = {page["output"] for page in PAGES} | {"routes.html", "index.html"}


# ---------------------------------------------------------------------------
# Shared HTML shell and CSS
# ---------------------------------------------------------------------------

BASE_CSS = r"""
:root {
  --bg: #05080f;
  --bg-2: #070d19;
  --panel: rgba(13, 22, 38, .72);
  --panel-strong: #0b1424;
  --line: rgba(148, 163, 184, .16);
  --line-strong: rgba(148, 163, 184, .3);
  --text: #eef4fb;
  --muted: #97a8c1;
  --faint: #65758d;
  --cyan: #22d3ee;
  --teal: #2dd4bf;
  --green: #34d399;
  --green-soft: #86efac;
  --amber: #fbbf24;
  --orange: #fb923c;
  --violet: #a78bfa;
  --rose: #fb7185;
  --grad: linear-gradient(120deg, #22d3ee 0%, #2dd4bf 42%, #86efac 100%);
  --mono: ui-monospace, "SFMono-Regular", "JetBrains Mono", "Cascadia Code", Menlo, Consolas, monospace;
  --sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Inter, Roboto, Helvetica, Arial, sans-serif;
  --radius: 16px;
  --radius-sm: 10px;
  --shadow: 0 24px 80px rgba(0, 0, 0, .45);
}
* { box-sizing: border-box; }
html { scroll-behavior: smooth; scroll-padding-top: 88px; }
body {
  margin: 0;
  background:
    radial-gradient(1000px 620px at 82% -8%, rgba(34, 211, 238, .11), transparent 62%),
    radial-gradient(820px 560px at 2% 12%, rgba(52, 211, 153, .07), transparent 62%),
    var(--bg);
  color: var(--text);
  font-family: var(--sans);
  font-size: 15.5px;
  line-height: 1.68;
  -webkit-font-smoothing: antialiased;
}
a { color: var(--cyan); text-decoration: none; }
a:hover { text-decoration: underline; }
img { max-width: 100%; height: auto; }
code {
  font-family: var(--mono);
  font-size: .86em;
  background: rgba(148, 163, 184, .1);
  border: 1px solid rgba(148, 163, 184, .14);
  padding: .1em .38em;
  border-radius: 6px;
  color: #cde9f5;
}
pre {
  margin: 1.1rem 0;
  padding: 16px 18px;
  overflow-x: auto;
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  background: #07101d;
  box-shadow: inset 0 1px 0 rgba(255, 255, 255, .025);
}
pre code {
  background: transparent;
  border: 0;
  padding: 0;
  border-radius: 0;
  color: #d7e7f7;
  font-size: .82rem;
  line-height: 1.58;
  white-space: pre;
}
.site-header {
  position: sticky;
  top: 0;
  z-index: 60;
  background: rgba(5, 8, 15, .84);
  backdrop-filter: blur(18px) saturate(140%);
  -webkit-backdrop-filter: blur(18px) saturate(140%);
  border-bottom: 1px solid var(--line);
}
.container { width: min(1180px, calc(100% - 48px)); margin: 0 auto; }
.nav { display: flex; align-items: center; gap: 18px; min-height: 64px; padding: 10px 0; flex-wrap: wrap; }
.brand { display: inline-flex; align-items: center; gap: 9px; font-weight: 750; color: var(--text); white-space: nowrap; letter-spacing: -.02em; }
.brand:hover { text-decoration: none; }
.brand-mark {
  width: 29px; height: 29px; border-radius: 9px; display: grid; place-items: center;
  background: linear-gradient(135deg, rgba(34,211,238,.22), rgba(52,211,153,.14));
  border: 1px solid rgba(34, 211, 238, .38); color: var(--cyan);
}
.brand-mark svg { width: 16px; height: 16px; }
.site-nav { display: flex; align-items: center; gap: 4px; flex-wrap: wrap; }
.site-nav a { padding: 7px 10px; border-radius: 8px; color: var(--muted); font-size: .84rem; white-space: nowrap; }
.site-nav a:hover, .site-nav a.active { color: var(--text); background: rgba(148, 163, 184, .09); text-decoration: none; }
.nav-spacer { margin-left: auto; }
.hero { padding: 58px 0 30px; }
.eyebrow { display: inline-flex; align-items: center; gap: 9px; font-family: var(--mono); font-size: .68rem; letter-spacing: .16em; text-transform: uppercase; color: var(--cyan); margin-bottom: 12px; }
.eyebrow::before { content: ""; width: 22px; height: 1px; background: var(--cyan); opacity: .7; }
h1, h2, h3, h4 { line-height: 1.16; letter-spacing: -.03em; }
.hero h1 { font-size: clamp(2.2rem, 4.4vw, 3.4rem); margin: 0 0 14px; font-weight: 760; }
.hero h1 .grad, .section-head h2 .grad { background: var(--grad); -webkit-background-clip: text; background-clip: text; color: transparent; }
.lead { color: #b3c2d7; max-width: 820px; font-size: 1.02rem; line-height: 1.72; margin: 0; }
.hero-actions { display: flex; flex-wrap: wrap; gap: 10px; margin-top: 24px; }
.btn { display: inline-flex; align-items: center; gap: 7px; padding: 9px 14px; border-radius: 10px; border: 1px solid var(--line-strong); background: rgba(255,255,255,.03); color: var(--text); font-weight: 620; font-size: .86rem; }
.btn:hover { border-color: rgba(34, 211, 238, .45); background: rgba(34, 211, 238, .07); text-decoration: none; }
.btn-primary { border-color: transparent; color: #031016; background: var(--grad); }
.btn-primary:hover { background: var(--grad); filter: brightness(1.05); }
.section { padding: 28px 0 44px; }
.section-head { margin-bottom: 20px; max-width: 780px; }
.section-head h2 { margin: 0 0 8px; font-size: clamp(1.5rem, 2.6vw, 2.05rem); }
.section-head p { margin: 0; color: var(--muted); }
.card-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(270px, 1fr)); gap: 16px; }
.card { display: block; border: 1px solid var(--line); border-radius: var(--radius); padding: 20px; background: linear-gradient(150deg, rgba(255,255,255,.035), rgba(255,255,255,.01)); color: var(--text); transition: border-color .2s ease, transform .2s ease; }
.card:hover { border-color: rgba(34, 211, 238, .34); transform: translateY(-2px); text-decoration: none; }
.card h3 { margin: 8px 0 7px; font-size: 1.08rem; letter-spacing: -.02em; }
.card p { margin: 0; color: var(--muted); font-size: .86rem; line-height: 1.62; }
.card .card-kicker { font-family: var(--mono); font-size: .64rem; letter-spacing: .13em; text-transform: uppercase; color: var(--cyan); }
.card .card-links { display: flex; flex-wrap: wrap; gap: 8px 14px; margin-top: 14px; font-size: .8rem; }
.card .card-links a { color: var(--teal); }
.badge { display: inline-flex; align-items: center; gap: 5px; padding: 3px 8px; border-radius: 999px; border: 1px solid var(--line); background: rgba(255,255,255,.025); color: #b6c5d9; font-family: var(--mono); font-size: .66rem; white-space: nowrap; }
.badge.info { border-color: rgba(34, 211, 238, .24); background: rgba(34, 211, 238, .06); color: #b6effa; }
.badge.good { border-color: rgba(52, 211, 153, .25); background: rgba(52, 211, 153, .07); color: #b3f4d6; }
.badge.warn { border-color: rgba(251, 191, 36, .24); background: rgba(251, 191, 36, .07); color: #fde7ad; }
.badge.violet { border-color: rgba(167, 139, 250, .26); background: rgba(167, 139, 250, .08); color: #ddd0ff; }
.stats { display: grid; grid-template-columns: repeat(auto-fit, minmax(145px, 1fr)); gap: 1px; background: var(--line); border: 1px solid var(--line); border-radius: var(--radius); overflow: hidden; margin-top: 30px; }
.stat { background: rgba(7, 13, 25, .88); padding: 16px 18px; }
.stat .v { font-family: var(--mono); font-size: 1.45rem; letter-spacing: -.04em; color: #f4f9ff; }
.stat .k { color: var(--muted); font-size: .76rem; margin-top: 2px; }
.callout { border: 1px solid var(--line); border-radius: var(--radius); padding: 20px 22px; background: linear-gradient(135deg, rgba(34,211,238,.055), rgba(255,255,255,.015)); margin-top: 18px; }
.callout h3 { margin: 0 0 8px; font-size: 1rem; }
.callout p { margin: 0; color: var(--muted); font-size: .88rem; }
.callout p + p { margin-top: 8px; }
.doc-layout { display: grid; grid-template-columns: 260px minmax(0, 1fr); gap: 34px; padding-top: 30px; padding-bottom: 72px; }
.doc-sidebar { position: sticky; top: 82px; align-self: start; max-height: calc(100vh - 102px); overflow: auto; padding-right: 4px; }
.sidebar-block { margin-bottom: 22px; }
.sidebar-title { margin: 0 0 8px; font-family: var(--mono); font-size: .64rem; letter-spacing: .14em; text-transform: uppercase; color: var(--faint); }
.sidebar-list { list-style: none; margin: 0; padding: 0; }
.sidebar-list li { margin: 2px 0; }
.sidebar-list a { display: block; padding: 4px 8px; border-radius: 7px; color: var(--muted); font-size: .8rem; line-height: 1.4; }
.sidebar-list a:hover { color: var(--text); background: rgba(148, 163, 184, .08); text-decoration: none; }
.sidebar-list a.active { color: var(--text); background: rgba(34, 211, 238, .1); }
.sidebar-list .toc-h3 a { padding-left: 18px; font-size: .76rem; color: #8293aa; }
.doc-main { min-width: 0; }
.markdown-body { min-width: 0; }
.markdown-body h1 { font-size: clamp(1.85rem, 3.2vw, 2.5rem); margin: 0 0 18px; letter-spacing: -.04em; font-weight: 760; }
.markdown-body h2 { font-size: clamp(1.35rem, 2.3vw, 1.75rem); margin: 2.2rem 0 .8rem; padding-bottom: .35rem; border-bottom: 1px solid var(--line); letter-spacing: -.03em; }
.markdown-body h3 { font-size: 1.2rem; margin: 1.7rem 0 .55rem; }
.markdown-body h4, .markdown-body h5, .markdown-body h6 { font-size: 1.02rem; margin: 1.3rem 0 .45rem; }
.markdown-body p { margin: .75rem 0; color: #cbd7e8; }
.markdown-body strong { color: #f2f8ff; font-weight: 650; }
.markdown-body ul, .markdown-body ol { padding-left: 1.45rem; margin: .7rem 0; }
.markdown-body li { margin: .28rem 0; color: #cbd7e8; }
.markdown-body li > p { margin: .3rem 0; }
.markdown-body hr { border: 0; border-top: 1px solid var(--line); margin: 2rem 0; }
.markdown-body blockquote { margin: 1rem 0; padding: 10px 16px; border-left: 3px solid rgba(34, 211, 238, .48); background: rgba(34, 211, 238, .045); color: var(--muted); border-radius: 0 10px 10px 0; }
.markdown-body blockquote p { margin: .35rem 0; color: inherit; }
.table-wrap { width: 100%; overflow-x: auto; margin: 1rem 0 1.3rem; border: 1px solid var(--line); border-radius: var(--radius-sm); }
.markdown-body table, .route-table { width: 100%; border-collapse: collapse; font-size: .84rem; }
.markdown-body table th, .markdown-body table td, .route-table th, .route-table td { padding: 9px 11px; border-bottom: 1px solid rgba(148, 163, 184, .11); text-align: left; vertical-align: top; }
.markdown-body table th, .route-table th { color: #e6f0fc; background: rgba(148, 163, 184, .07); font-weight: 650; white-space: nowrap; }
.markdown-body table tr:last-child td, .route-table tr:last-child td { border-bottom: 0; }
.markdown-body table tr:nth-child(even) td, .route-table tbody tr:nth-child(even) td { background: rgba(255, 255, 255, .014); }
.markdown-body table code, .route-table code { white-space: nowrap; }
.route-table code.path { white-space: normal; word-break: break-word; color: #d9ecfa; }
.route-controls { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; margin: 18px 0; }
.route-controls input { min-width: 240px; flex: 1; max-width: 420px; padding: 9px 12px; border-radius: 9px; border: 1px solid var(--line-strong); background: rgba(255,255,255,.03); color: var(--text); font-family: var(--mono); font-size: .8rem; }
.route-controls input:focus { outline: 2px solid rgba(34, 211, 238, .48); outline-offset: 1px; }
.filter-pill { padding: 6px 10px; border-radius: 999px; border: 1px solid var(--line); background: rgba(255,255,255,.025); color: var(--muted); font-size: .76rem; cursor: pointer; }
.filter-pill:hover, .filter-pill.active { color: var(--text); border-color: rgba(34, 211, 238, .36); background: rgba(34, 211, 238, .08); }
.method { display: inline-block; min-width: 54px; text-align: center; padding: 2px 7px; border-radius: 6px; font-family: var(--mono); font-size: .68rem; font-weight: 700; letter-spacing: .02em; }
.method-GET { color: #8ff3c7; background: rgba(52, 211, 153, .12); border: 1px solid rgba(52, 211, 153, .25); }
.method-POST { color: #b7e5ff; background: rgba(34, 211, 238, .12); border: 1px solid rgba(34, 211, 238, .25); }
.method-DELETE { color: #ffc0c7; background: rgba(251, 113, 133, .12); border: 1px solid rgba(251, 113, 133, .25); }
.method-PUT, .method-PATCH { color: #fde7ad; background: rgba(251, 191, 36, .12); border: 1px solid rgba(251, 191, 36, .25); }
.method-HEAD, .method-ROUTE { color: #ddd0ff; background: rgba(167, 139, 250, .12); border: 1px solid rgba(167, 139, 250, .25); }
.footer { border-top: 1px solid var(--line); padding: 24px 0 34px; color: var(--faint); font-size: .8rem; }
.footer .container { display: flex; flex-wrap: wrap; gap: 8px 18px; justify-content: space-between; }
.footer a { color: var(--muted); }
.notice { border: 1px solid rgba(251, 191, 36, .24); background: rgba(251, 191, 36, .06); color: #f6e8bd; border-radius: var(--radius-sm); padding: 12px 15px; font-size: .84rem; margin: 14px 0; }
@media (max-width: 900px) {
  .container { width: min(100% - 30px, 1180px); }
  .doc-layout { grid-template-columns: 1fr; gap: 16px; padding-top: 18px; }
  .doc-sidebar { position: static; max-height: none; }
  .sidebar-block:first-child { margin-bottom: 14px; }
  .site-nav a { font-size: .78rem; padding: 6px 8px; }
  pre { font-size: .78rem; }
}
"""

LOGO_SVG = (
    '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">'
    '<path d="M14 2 5 13h5l-1 9 9-12h-5z"/></svg>'
)


def html_escape(value: str, quote: bool = True) -> str:
    return html.escape(value, quote=quote)


def api_shell(title: str, body: str, active: str = "") -> str:
    nav_items = [
        ("index.html", "API docs", "home"),
        ("rest-api.html", "REST API", "rest"),
        ("public-websocket.html", "Public WS", "public-ws"),
        ("private-websocket.html", "Private WS", "private-ws"),
        ("binance-compatibility.html", "Binance", "binance"),
        ("api-reference.html", "Full reference", "reference"),
        ("routes.html", "Routes", "routes"),
        ("../rust/index.html", "Rust docs", "rust"),
    ]
    links = "\n".join(
        f'<a class="{"active" if key == active else ""}" href="{href}">{label}</a>'
        for href, label, key in nav_items
    )
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{html_escape(title)} — Matchengine Raft API</title>
  <meta name="description" content="Matchengine Raft REST JSON, public WebSocket, private WebSocket and Binance-compatible API documentation.">
  <meta name="theme-color" content="#05080f">
  <style>{BASE_CSS}</style>
</head>
<body>
  <header class="site-header">
    <div class="container nav">
      <a class="brand" href="../index.html"><span class="brand-mark">{LOGO_SVG}</span>Matchengine Raft</a>
      <nav class="site-nav" aria-label="API documentation">{links}</nav>
    </div>
  </header>
  {body}
  <footer class="footer">
    <div class="container">
      <span>Generated from source by <code>scripts/generate-rust-docs.py</code>.</span>
      <span><a href="index.html">API docs</a> · <a href="../rust/index.html">Rust docs</a> · <a href="{GITHUB_REPO}" target="_blank" rel="noopener">GitHub</a></span>
    </div>
  </footer>
</body>
</html>
"""


def rust_shell(title: str, body: str, depth: int = 0, active: str = "") -> str:
    if depth == 0:
        home = "../index.html"
        nav_items = [
            ("index.html", "Rust docs", "rust"),
            ("../api/index.html", "API docs", "api"),
            ("../api/rest-api.html", "REST API", "rest"),
            ("../api/public-websocket.html", "Public WS", "public-ws"),
            ("../api/private-websocket.html", "Private WS", "private-ws"),
        ]
        api_docs = "../api/index.html"
    else:
        prefix = "../" * depth
        home = f"{prefix}index.html"
        api_docs = f"{prefix}api/index.html"
        nav_items = [
            (home, "Home", "home"),
            (f"{prefix}rust/index.html", "Rust docs", "rust"),
            (api_docs, "API docs", "api"),
            (f"{prefix}api/rest-api.html", "REST API", "rest"),
            (f"{prefix}api/public-websocket.html", "Public WS", "public-ws"),
            (f"{prefix}api/private-websocket.html", "Private WS", "private-ws"),
        ]
    links = "\n".join(
        f'<a class="{"active" if key == active else ""}" href="{href}">{label}</a>'
        for href, label, key in nav_items
    )
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{html_escape(title)} — Matchengine Raft Rust docs</title>
  <meta name="description" content="Rust API documentation for Matchengine Raft crates, order-system BFF and market-data system.">
  <meta name="theme-color" content="#05080f">
  <style>{BASE_CSS}</style>
</head>
<body>
  <header class="site-header">
    <div class="container nav">
      <a class="brand" href="{home}"><span class="brand-mark">{LOGO_SVG}</span>Matchengine Raft</a>
      <nav class="site-nav" aria-label="Rust documentation">{links}</nav>
    </div>
  </header>
  {body}
  <footer class="footer">
    <div class="container">
      <span>Generated with <code>cargo doc --no-deps --locked</code> by <code>scripts/generate-rust-docs.py</code>.</span>
      <span><a href="{api_docs}">Client API docs</a> · <a href="{GITHUB_REPO}" target="_blank" rel="noopener">GitHub</a></span>
    </div>
  </footer>
</body>
</html>
"""


# ---------------------------------------------------------------------------
# Markdown renderer (small, dependency-free GFM subset used by project docs)
# ---------------------------------------------------------------------------

TOKEN_RE = re.compile(r"\x00T(\d+)\x00")
LINK_RE = re.compile(r'(!?)\[([^\]]*)\]\(([^)\s]+)(?:\s+"([^"]*)")?\)')
AUTOLINK_RE = re.compile(r"<((?:https?://|mailto:)[^<>\s]+)>")


def slugify(text: str) -> str:
    value = re.sub(r"!\[([^\]]*)\]\([^)]*\)", r"\1", text)
    value = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", value)
    value = value.replace("`", "")
    value = re.sub(r"[*_~]+", "", value)
    value = html.unescape(value).strip().lower()
    value = re.sub(r"[^\w\s-]", "", value, flags=re.UNICODE)
    value = re.sub(r"\s+", "-", value)
    value = re.sub(r"-+", "-", value).strip("-")
    return value or "section"


class LinkRewriter:
    """Rewrite repository-relative Markdown links for the static Pages site."""

    def __init__(self, source_rel: str) -> None:
        self.source_rel = source_rel

    def rewrite(self, url: str, image: bool = False) -> str:
        if not url or url.startswith(("#", "//", "mailto:", "tel:")):
            return url
        parts = urlsplit(url)
        if parts.scheme in ("http", "https"):
            return url
        if not parts.path:
            return url
        if parts.path in PAGE_OUTPUTS:
            return url
        if parts.path.startswith("/"):
            # Treat root-relative links as repository-root paths so links to
            # docs or source files do not accidentally escape the Pages site.
            target = posixpath.normpath(parts.path.lstrip("/"))
        else:
            base = posixpath.dirname(self.source_rel)
            target = posixpath.normpath(posixpath.join(base, parts.path))
        fragment = f"#{parts.fragment}" if parts.fragment else ""
        query = f"?{parts.query}" if parts.query else ""
        if target in PAGE_BY_SOURCE:
            return PAGE_BY_SOURCE[target] + query + fragment
        if target.endswith(".md"):
            return GITHUB_BLOB + target + query + fragment
        host = GITHUB_RAW if image else GITHUB_BLOB
        return host + target + query + fragment


class MarkdownRenderer:
    def __init__(self, rewriter: LinkRewriter) -> None:
        self.rewriter = rewriter
        self.headings: list[tuple[int, str, str]] = []
        self._slug_counts: dict[str, int] = {}

    def render(self, text: str) -> tuple[str, list[tuple[int, str, str]]]:
        lines = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
        html_out, _ = self._render_blocks(lines)
        return html_out, self.headings

    def _unique_slug(self, heading: str) -> str:
        base = slugify(heading)
        count = self._slug_counts.get(base, 0)
        self._slug_counts[base] = count + 1
        return base if count == 0 else f"{base}-{count}"

    def _render_blocks(self, lines: list[str]) -> tuple[str, int]:
        out: list[str] = []
        i = 0
        n = len(lines)
        while i < n:
            line = lines[i]
            if not line.strip():
                i += 1
                continue

            # Fenced code block
            fence = re.match(r"^(\s*)(`{3,}|~{3,})(.*)$", line)
            if fence:
                indent = len(fence.group(1).replace("\t", "    "))
                marker = fence.group(2)
                info = fence.group(3).strip()
                lang = info.split()[0] if info else ""
                fence_char = marker[0]
                fence_len = len(marker)
                code_lines: list[str] = []
                i += 1
                close_re = re.compile(rf"^\s*{re.escape(fence_char)}{{{fence_len},}}\s*$")
                while i < n and not close_re.match(lines[i]):
                    code_line = lines[i]
                    if indent and code_line[:indent].strip() == "":
                        code_line = code_line[indent:]
                    code_lines.append(code_line)
                    i += 1
                if i < n:
                    i += 1
                css_lang = f' class="language-{html_escape(lang)}"' if lang else ""
                label = f'<span class="code-lang">{html_escape(lang)}</span>' if lang else ""
                out.append(
                    f'<div class="code-block">{label}<pre><code{css_lang}>'
                    + html.escape("\n".join(code_lines))
                    + "</code></pre></div>"
                )
                continue

            # ATX heading
            heading = re.match(r"^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$", line)
            if heading:
                level = len(heading.group(1))
                raw = heading.group(2).strip()
                slug = self._unique_slug(raw)
                plain = self._plain_inline(raw)
                self.headings.append((level, slug, plain))
                out.append(f'<h{level} id="{html_escape(slug)}">{self.render_inline(raw)}</h{level}>')
                i += 1
                continue

            # Horizontal rule
            if re.match(r"^\s{0,3}((\*\s*){3,}|(-\s*){3,}|(_\s*){3,})$", line):
                out.append("<hr>")
                i += 1
                continue

            # Table (header row + separator row)
            if "|" in line and i + 1 < n and self._is_table_separator(lines[i + 1]):
                table_html, i = self._render_table(lines, i)
                out.append(table_html)
                continue

            # Blockquote
            if re.match(r"^\s{0,3}>", line):
                quote_lines: list[str] = []
                while i < n and (re.match(r"^\s{0,3}>", lines[i]) or (quote_lines and lines[i].strip() and not self._starts_block(lines[i]))):
                    q = re.sub(r"^\s{0,3}>\s?", "", lines[i])
                    quote_lines.append(q)
                    i += 1
                inner, _ = self._render_blocks(quote_lines)
                out.append(f"<blockquote>{inner}</blockquote>")
                continue

            # Raw HTML block (the project READMEs contain a couple of <p>/<img> blocks)
            if self._is_html_block_start(line):
                raw_lines: list[str] = []
                while i < n and lines[i].strip():
                    raw_lines.append(lines[i])
                    i += 1
                raw = "\n".join(raw_lines)
                raw = self._rewrite_html_src(raw)
                out.append(raw)
                continue

            # List
            marker = self._list_marker(line)
            if marker is not None:
                list_html, i = self._render_list(lines, i, marker[0], marker[3])
                out.append(list_html)
                continue

            # Paragraph
            para_lines: list[str] = []
            while i < n and lines[i].strip():
                if para_lines and (
                    re.match(r"^\s{0,3}#{1,6}\s+", lines[i])
                    or re.match(r"^\s*(`{3,}|~{3,})", lines[i])
                    or self._list_marker(lines[i]) is not None
                    or re.match(r"^\s{0,3}>", lines[i])
                    or re.match(r"^\s{0,3}((\*\s*){3,}|(-\s*){3,}|(_\s*){3,})$", lines[i])
                    or ("|" in lines[i] and i + 1 < n and self._is_table_separator(lines[i + 1]))
                ):
                    break
                para_lines.append(lines[i].strip())
                i += 1
            if para_lines:
                out.append(f"<p>{self.render_inline(' '.join(para_lines))}</p>")

        return "\n".join(out), i

    @staticmethod
    def _plain_inline(text: str) -> str:
        value = re.sub(r"!\[([^\]]*)\]\([^)]*\)", r"\1", text)
        value = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", value)
        value = re.sub(r"[`*_~]", "", value)
        return html.unescape(value).strip()

    @staticmethod
    def _is_table_separator(line: str) -> bool:
        stripped = line.strip()
        if "|" not in stripped or "-" not in stripped:
            return False
        cells = MarkdownRenderer._split_table_row(stripped)
        if not cells:
            return False
        return all(re.match(r"^\s*:?-{3,}:?\s*$", cell) for cell in cells)

    @staticmethod
    def _split_table_row(line: str) -> list[str]:
        stripped = line.strip()
        if stripped.startswith("|"):
            stripped = stripped[1:]
        if stripped.endswith("|") and not stripped.endswith("\\|"):
            stripped = stripped[:-1]
        cells: list[str] = []
        current: list[str] = []
        ticks = 0
        i = 0
        while i < len(stripped):
            ch = stripped[i]
            if ch == "`":
                run = 1
                while i + run < len(stripped) and stripped[i + run] == "`":
                    run += 1
                ticks = run if ticks == 0 else (0 if ticks == run else ticks)
                current.append("`" * run)
                i += run
                continue
            if ch == "\\" and i + 1 < len(stripped) and stripped[i + 1] == "|":
                current.append("|")
                i += 2
                continue
            if ch == "|" and ticks == 0:
                cells.append("".join(current).strip())
                current = []
            else:
                current.append(ch)
            i += 1
        cells.append("".join(current).strip())
        return cells

    def _render_table(self, lines: list[str], i: int) -> tuple[str, int]:
        header = self._split_table_row(lines[i])
        seps = self._split_table_row(lines[i + 1])
        alignments: list[str] = []
        for idx in range(len(header)):
            cell = seps[idx] if idx < len(seps) else ""
            stripped = cell.strip()
            if stripped.startswith(":") and stripped.endswith(":"):
                alignments.append("center")
            elif stripped.endswith(":"):
                alignments.append("right")
            else:
                alignments.append("left")
        i += 2
        rows: list[list[str]] = []
        while i < len(lines) and lines[i].strip() and "|" in lines[i]:
            rows.append(self._split_table_row(lines[i]))
            i += 1
        head_cells = []
        for idx, cell in enumerate(header):
            align = alignments[idx] if idx < len(alignments) else "left"
            head_cells.append(
                f'<th style="text-align:{align}">{self.render_inline(cell)}</th>'
            )
        body_rows = []
        for row in rows:
            cells = []
            for idx in range(len(header)):
                cell = row[idx] if idx < len(row) else ""
                align = alignments[idx] if idx < len(alignments) else "left"
                cells.append(
                    f'<td style="text-align:{align}">{self.render_inline(cell)}</td>'
                )
            body_rows.append("<tr>" + "".join(cells) + "</tr>")
        html_table = (
            '<div class="table-wrap"><table><thead><tr>'
            + "".join(head_cells)
            + "</tr></thead><tbody>"
            + "".join(body_rows)
            + "</tbody></table></div>"
        )
        return html_table, i

    @staticmethod
    def _is_html_block_start(line: str) -> bool:
        return bool(
            re.match(
                r"^\s*<!--|^\s*</?(?:p|div|details|summary|table|thead|tbody|tr|td|th|img|figure|figcaption|section|article|aside|header|footer|ul|ol|li|pre|blockquote|h[1-6])(?:\s|>|/)",
                line,
                re.IGNORECASE,
            )
        )

    @staticmethod
    def _starts_block(line: str) -> bool:
        return bool(
            re.match(r"^\s{0,3}(#{1,6}\s+|`{3,}|~{3,}|([-*+]\s+|\d+[.)]\s+)|>)", line)
        )

    @staticmethod
    def _indent_width(line: str) -> int:
        width = 0
        for ch in line:
            if ch == " ":
                width += 1
            elif ch == "\t":
                width += 4
            else:
                break
        return width

    @staticmethod
    def _strip_indent(line: str, width: int) -> str:
        col = 0
        idx = 0
        while idx < len(line) and col < width:
            if line[idx] == " ":
                col += 1
                idx += 1
            elif line[idx] == "\t":
                col += 4
                idx += 1
            else:
                break
        return line[idx:]

    @staticmethod
    def _list_marker(line: str):
        match = re.match(r"^(\s*)([-+*]|\d+[.)])([ \t]+)(.*)$", line)
        if not match:
            return None
        indent = MarkdownRenderer._indent_width(match.group(1))
        marker = match.group(2)
        spaces = match.group(3)
        content = match.group(4)
        ordered = marker[0].isdigit()
        return indent, marker, len(spaces), ordered, content

    def _render_list(self, lines: list[str], i: int, base_indent: int, ordered: bool) -> tuple[str, int]:
        items: list[list[str]] = []
        start_number = None
        n = len(lines)
        while i < n:
            marker = self._list_marker(lines[i])
            if marker is None or marker[0] != base_indent or marker[3] != ordered:
                break
            if ordered and start_number is None:
                start_number = int(re.match(r"^(\d+)", marker[1]).group(1))  # type: ignore[union-attr]
            content_col = base_indent + len(marker[1]) + marker[2]
            item_lines: list[str] = [marker[4]]
            i += 1
            while i < n:
                line = lines[i]
                if not line.strip():
                    j = i + 1
                    while j < n and not lines[j].strip():
                        j += 1
                    if j < n:
                        next_line = lines[j]
                        next_marker = self._list_marker(next_line)
                        next_indent = self._indent_width(next_line)
                        if next_marker is not None and next_indent == base_indent:
                            i = j
                            break
                        if next_indent > base_indent:
                            item_lines.append("")
                            i += 1
                            continue
                    i = j
                    break
                next_marker = self._list_marker(line)
                indent = self._indent_width(line)
                if next_marker is not None and indent == base_indent:
                    break
                if indent > base_indent:
                    item_lines.append(self._strip_indent(line, content_col))
                    i += 1
                    continue
                # A non-indented continuation line ends the list.
                break
            items.append(item_lines)
            if i >= n:
                break
            next_marker = self._list_marker(lines[i])
            if next_marker is None or next_marker[0] != base_indent or next_marker[3] != ordered:
                break

        rendered_items: list[str] = []
        for item_lines in items:
            inner, _ = self._render_blocks(item_lines)
            stripped = inner.strip()
            if stripped.startswith("<p>") and stripped.endswith("</p>") and stripped.count("<p>") == 1:
                stripped = stripped[3:-4]
            rendered_items.append(f"<li>{stripped}</li>")
        tag = "ol" if ordered else "ul"
        start_attr = ""
        if ordered and start_number not in (None, 1):
            start_attr = f' start="{start_number}"'
        return f"<{tag}{start_attr}>\n" + "\n".join(rendered_items) + f"\n</{tag}>", i

    def _rewrite_html_src(self, raw: str) -> str:
        def replace(match: re.Match[str]) -> str:
            prefix, quote, url = match.group(1), match.group(2), match.group(3)
            return f"{prefix}{quote}{html_escape(self.rewriter.rewrite(html.unescape(url), image=True), quote=True)}{quote}"

        return re.sub(r'(\bsrc=)(["\'])([^"\']+)\2', replace, raw, flags=re.IGNORECASE)

    def render_inline(self, text: str) -> str:
        tokens: list[str] = []

        def add_token(value: str) -> str:
            tokens.append(value)
            return f"\x00T{len(tokens) - 1}\x00"

        # 1. Code spans (protect before any other inline processing).
        out: list[str] = []
        i = 0
        while i < len(text):
            if text[i] == "`":
                j = i
                while j < len(text) and text[j] == "`":
                    j += 1
                ticks = j - i
                k = j
                found = None
                while k < len(text):
                    if text[k] == "`":
                        m = k
                        while m < len(text) and text[m] == "`":
                            m += 1
                        if m - k == ticks:
                            found = (k, m)
                            break
                        k = m
                    else:
                        k += 1
                if found is not None:
                    code = text[j:found[0]]
                    if code.startswith(" ") and code.endswith(" ") and code.strip():
                        code = code[1:-1]
                    out.append(add_token(f"<code>{html.escape(code)}</code>"))
                    i = found[1]
                    continue
                out.append(text[i:j])
                i = j
                continue
            out.append(text[i])
            i += 1
        text = "".join(out)

        # 2. Autolinks.
        def auto_link(match: re.Match[str]) -> str:
            url = match.group(1)
            label = url.removeprefix("mailto:")
            return add_token(
                f'<a href="{html_escape(url, quote=True)}" target="_blank" rel="noopener">'
                f"{html_escape(label)}</a>"
            )

        text = AUTOLINK_RE.sub(auto_link, text)

        # 3. Escape HTML in ordinary text.
        text = html.escape(text)

        # 4. Inline images and links.
        def replace_link(match: re.Match[str]) -> str:
            is_image = match.group(1) == "!"
            label_raw = match.group(2)
            url_raw = html.unescape(match.group(3))
            title = match.group(4)
            label_html = self._emphasize(label_raw)
            if is_image:
                rewritten = self.rewriter.rewrite(url_raw, image=True)
                alt = html.escape(self._plain_inline(label_raw))
                title_attr = f' title="{html_escape(html.unescape(title), quote=True)}"' if title else ""
                return add_token(
                    f'<img src="{html_escape(rewritten, quote=True)}" alt="{alt}"{title_attr} loading="lazy">'
                )
            rewritten = self.rewriter.rewrite(url_raw)
            external = rewritten.startswith(("http://", "https://"))
            target_attr = ' target="_blank" rel="noopener"' if external else ""
            title_attr = f' title="{html_escape(html.unescape(title), quote=True)}"' if title else ""
            return add_token(
                f'<a href="{html_escape(rewritten, quote=True)}"{title_attr}{target_attr}>{label_html}</a>'
            )

        text = LINK_RE.sub(replace_link, text)

        # 5. Emphasis.
        text = self._emphasize(text)

        # 6. Restore protected fragments, including nested placeholders.
        for _ in range(12):
            if not TOKEN_RE.search(text):
                break
            text = TOKEN_RE.sub(lambda m: tokens[int(m.group(1))], text)
        return text

    @staticmethod
    def _emphasize(text: str) -> str:
        text = re.sub(r"\*\*(?=\S)(.+?)(?<=\S)\*\*", r"<strong>\1</strong>", text, flags=re.DOTALL)
        text = re.sub(r"__(?=\S)(.+?)(?<=\S)__", r"<strong>\1</strong>", text, flags=re.DOTALL)
        text = re.sub(r"~~(?=\S)(.+?)(?<=\S)~~", r"<del>\1</del>", text, flags=re.DOTALL)
        text = re.sub(r"(?<![\w*])\*(?=\S)([^*]+?)(?<=\S)\*(?![\w*])", r"<em>\1</em>", text, flags=re.DOTALL)
        text = re.sub(r"(?<!\w)_(?=\S)([^_]+?)(?<=\S)_(?!\w)", r"<em>\1</em>", text, flags=re.DOTALL)
        return text


# ---------------------------------------------------------------------------
# Source route extraction and API page generation
# ---------------------------------------------------------------------------

ROUTE_ATTR_RE = re.compile(r'#\[(get|post|put|delete|patch|head|route)\(\s*"([^"]+)"', re.M)
FN_RE = re.compile(r"(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z0-9_]+)")
KIND_LABELS = {
    "rest-native": "REST · Native BFF",
    "rest-binance-spot": "REST · Binance Spot",
    "rest-binance-perp": "REST · Binance Perpetual",
    "rest-binance-options": "REST · Binance Options",
    "rest-marketdata": "REST · Market data",
    "public-ws": "Public WebSocket",
    "private-ws": "Private WebSocket",
    "private-key": "Private listen key",
    "service": "Service / demo / ops",
}
KIND_ORDER = list(KIND_LABELS)
KIND_BADGES = {
    "rest-native": "info",
    "rest-binance-spot": "good",
    "rest-binance-perp": "good",
    "rest-binance-options": "good",
    "rest-marketdata": "info",
    "public-ws": "violet",
    "private-ws": "warn",
    "private-key": "warn",
    "service": "",
}


def classify_route(rel_path: str, path: str) -> tuple[str, str]:
    is_market_data = rel_path.startswith("market_data_system/")
    is_order_system = rel_path.startswith("order_system/")

    if path == "/ws/{listenKey}":
        return "private-ws", "Desktop / options listen-key socket"
    if (
        path in ("/ws", "/stream", "/market/stream", "/public/stream")
        or path.startswith("/ws/")
        or path.startswith("/stream?")
    ):
        return "public-ws", "Binance-style market-data stream"
    if (
        path.endswith("/listenKey")
        or path.endswith("/userDataStream")
        or path.endswith("/listen-key")
    ):
        return "private-key", "HTTP listen-key lifecycle"
    if "/private/" in path or path.startswith("/private/"):
        return "private-ws", "Private user-data socket"
    if is_market_data:
        if path in (
            "/",
            "/app.js",
            "/app.css",
            "/lightweight-charts.js",
            "/health",
            "/ready",
            "/metrics",
            "/info",
            "/discovery/status",
            "/history/status",
        ):
            return "service", "Market-data service / UI / probes"
        return "rest-marketdata", "Public market-data REST"
    if is_order_system:
        if path.startswith("/api/v3/"):
            return "rest-binance-spot", "Binance spot-compatible REST"
        if path.startswith("/fapi/v1/"):
            return "rest-binance-perp", "Binance perpetual-compatible REST"
        if path.startswith("/eapi/v1/"):
            return "rest-binance-options", "Binance options-compatible REST"
        if path.startswith(("/options/v1/", "/delivery/v1/", "/api/v1/", "/demo/api/")):
            note = "legacy /demo alias" if path.startswith("/demo/api/") else "Native BFF REST"
            return "rest-native", note
        return "service", "BFF UI / health / ops"
    return "service", "Service route"


def extract_routes(root: Path) -> list[dict[str, object]]:
    routes: list[dict[str, object]] = []
    for rel_dir in ("order_system/src", "market_data_system/src"):
        base = root / rel_dir
        for path in sorted(base.rglob("*.rs")):
            rel_path = path.relative_to(root).as_posix()
            text = path.read_text(encoding="utf-8")
            for match in ROUTE_ATTR_RE.finditer(text):
                macro = match.group(1)
                route_path = match.group(2)
                line = text.count("\n", 0, match.start()) + 1
                method = macro.upper() if macro != "route" else "GET"
                if macro == "route":
                    attr_tail = text[match.start() : text.find("]", match.start()) + 1]
                    m = re.search(r'method\s*=\s*"([A-Za-z]+)"', attr_tail)
                    if m:
                        method = m.group(1).upper()
                fn_match = FN_RE.search(text[match.end() : match.end() + 700])
                handler = fn_match.group(1) if fn_match else ""
                kind, note = classify_route(rel_path, route_path)
                if kind == "service":
                    # The trader-facing catalogue only includes REST/WS API routes;
                    # UI assets, probes and ops endpoints are intentionally omitted.
                    continue
                routes.append(
                    {
                        "method": method,
                        "path": route_path,
                        "handler": handler,
                        "source": rel_path,
                        "line": line,
                        "kind": kind,
                        "kind_label": KIND_LABELS[kind],
                        "note": note,
                    }
                )
    routes.sort(
        key=lambda r: (
            KIND_ORDER.index(str(r["kind"])),
            str(r["path"]),
            str(r["method"]),
            str(r["source"]),
            int(r["line"]),
        )
    )
    return routes


def route_counts(routes: list[dict[str, object]]) -> dict[str, int]:
    counts = {key: 0 for key in KIND_ORDER}
    for route in routes:
        counts[str(route["kind"])] += 1
    counts["rest"] = sum(v for k, v in counts.items() if k.startswith("rest-"))
    counts["binance"] = sum(
        counts[k]
        for k in ("rest-binance-spot", "rest-binance-perp", "rest-binance-options")
    )
    counts["public-ws"] = counts["public-ws"]
    counts["private"] = counts["private-ws"] + counts["private-key"]
    return counts


def render_routes_page(routes: list[dict[str, object]], counts: dict[str, int]) -> str:
    rows = []
    for route in routes:
        kind = str(route["kind"])
        badge = KIND_BADGES.get(kind, "")
        if kind == "public-ws":
            display_kind = "Public WebSocket"
        elif kind == "private-ws":
            display_kind = "Private WebSocket"
        elif kind == "private-key":
            display_kind = "Private listen key"
        elif kind == "service":
            display_kind = "Service / ops"
        else:
            display_kind = str(route["kind_label"])
        method = str(route["method"])
        source = str(route["source"])
        line = int(route["line"])
        handler = str(route["handler"])
        rows.append(
            f'<tr data-kind="{html_escape(kind)}">'
            f'<td><span class="method method-{html_escape(method)}">{html_escape(method)}</span></td>'
            f'<td><code class="path">{html_escape(str(route["path"]))}</code></td>'
            f'<td><span class="badge {badge}">{html_escape(display_kind)}</span>'
            f'<div class="route-note">{html_escape(str(route["note"]))}</div></td>'
            f'<td><code>{html_escape(handler)}</code></td>'
            f'<td><a href="{GITHUB_BLOB}{html_escape(source)}#L{line}" target="_blank" rel="noopener">'
            f"{html_escape(source)}:{line}</a></td>"
            f"</tr>"
        )
    filter_buttons = ['<button class="filter-pill active" type="button" data-filter="all">All</button>']
    for key in KIND_ORDER:
        if counts.get(key, 0) == 0:
            continue
        label = KIND_LABELS[key]
        filter_buttons.append(
            f'<button class="filter-pill" type="button" data-filter="{key}">'
            f"{html_escape(label)} ({counts[key]})</button>"
        )
    body = f"""
  <section class="hero">
    <div class="container">
      <div class="eyebrow">Source-derived catalogue</div>
      <h1>Route <span class="grad">catalogue.</span></h1>
      <p class="lead">Every client-facing Actix route declared in <code>order_system/src</code> and <code>market_data_system/src</code>, classified into REST JSON endpoints, the public market-data WebSocket API and the private user-data/listen-key API. UI assets, probes and internal ops routes are omitted. Counts: <strong>{counts['rest']} REST</strong>, <strong>{counts['public-ws']} public WebSocket</strong>, <strong>{counts['private']} private WebSocket / key</strong>, <strong>{counts['binance']} Binance-compatible</strong>.</p>
    </div>
  </section>
  <section class="section" style="padding-top:8px">
    <div class="container">
      <div class="route-controls">
        <input id="route-search" type="search" placeholder="Filter by path, handler, source or note…" aria-label="Filter routes">
        {''.join(filter_buttons)}
      </div>
      <div class="table-wrap">
        <table class="route-table" id="route-table">
          <thead><tr><th>Method</th><th>Path</th><th>Surface</th><th>Handler</th><th>Source</th></tr></thead>
          <tbody>
            {''.join(rows)}
          </tbody>
        </table>
      </div>
      <div class="notice">This table is generated from Actix attributes in source and covers client-facing API routes only. Human-readable request/response fields, JSON payload examples, pagination and compatibility notes live in the <a href="rest-api.html">REST API</a>, <a href="public-websocket.html">Public WebSocket API</a>, <a href="private-websocket.html">Private WebSocket API</a> and <a href="binance-compatibility.html">Binance compatibility</a> pages.</div>
    </div>
  </section>
  <script>
    (() => {{
      const rows = Array.from(document.querySelectorAll('#route-table tbody tr'));
      const search = document.getElementById('route-search');
      const pills = Array.from(document.querySelectorAll('.filter-pill'));
      let active = 'all';
      const apply = () => {{
        const needle = (search.value || '').toLowerCase().trim();
        for (const row of rows) {{
          const kindOk = active === 'all' || row.dataset.kind === active;
          const textOk = !needle || row.textContent.toLowerCase().includes(needle);
          row.style.display = kindOk && textOk ? '' : 'none';
        }}
      }};
      search.addEventListener('input', apply);
      for (const pill of pills) {{
        pill.addEventListener('click', () => {{
          active = pill.dataset.filter;
          for (const other of pills) other.classList.toggle('active', other === pill);
          apply();
        }});
      }}
    }})();
  </script>
"""
    return api_shell("Route catalogue", body, active="routes")


def render_toc(headings: list[tuple[int, str, str]], active_label: str) -> str:
    sidebar_pages = "\n".join(
        f'<li><a class="{ "active" if page["output"] == active_label else "" }" href="{page["output"]}">{html_escape(page["label"])}</a></li>'
        for page in PAGES
    )
    toc_items = []
    for level, slug, text in headings:
        if level not in (2, 3):
            continue
        cls = "toc-h3" if level == 3 else "toc-h2"
        toc_items.append(
            f'<li class="{cls}"><a href="#{html_escape(slug)}">{html_escape(text)}</a></li>'
        )
    toc_html = ""
    if toc_items:
        toc_html = (
            '<div class="sidebar-block"><p class="sidebar-title">On this page</p>'
            '<ul class="sidebar-list">' + "\n".join(toc_items) + "</ul></div>"
        )
    return (
        '<div class="sidebar-block"><p class="sidebar-title">API documents</p>'
        f'<ul class="sidebar-list">{sidebar_pages}</ul></div>' + toc_html
    )


def split_h2_sections(markdown: str) -> dict[str, str]:
    """Split a Markdown document into numbered ``## N. ...`` sections."""
    sections: dict[str, str] = {}
    current: str | None = None
    buf: list[str] = []
    for line in markdown.splitlines():
        match = re.match(r"^##\s+(\d+)(?:\.|\s|$)", line)
        if match:
            if current is not None:
                sections[current] = "\n".join(buf).strip()
            current = match.group(1)
            buf = [line]
        elif current is not None:
            buf.append(line)
    if current is not None:
        sections[current] = "\n".join(buf).strip()
    return sections


def select_sections(source_rel: str, numbers: list[str]) -> str:
    text = (ROOT / source_rel).read_text(encoding="utf-8")
    sections = split_h2_sections(text)
    missing = [number for number in numbers if number not in sections]
    if missing:
        raise SystemExit(
            f"cannot extract section(s) {', '.join(missing)} from {source_rel}; "
            f"available: {', '.join(sorted(sections, key=int))}"
        )
    return "\n\n---\n\n".join(sections[number] for number in numbers)


def render_markdown_page(page: dict[str, str]) -> str:
    parts: list[tuple[str, str]] = []
    if "source" in page:
        parts.append((page["source"], (ROOT / page["source"]).read_text(encoding="utf-8")))
    else:
        if page.get("intro"):
            parts.append(("docs/API_REFERENCE.md", page["intro"]))
        for source_rel, numbers in page["parts"]:  # type: ignore[index]
            parts.append((source_rel, select_sections(source_rel, numbers)))

    renderer = MarkdownRenderer(LinkRewriter(""))
    rendered: list[str] = []
    headings: list[tuple[int, str, str]] = []
    for source_rel, markdown in parts:
        renderer.rewriter = LinkRewriter(source_rel)
        html_part, headings = renderer.render(markdown)
        rendered.append(html_part)
    content_html = "\n".join(rendered)
    sidebar = render_toc(headings, page["output"])
    body = f"""
  <div class="container doc-layout">
    <aside class="doc-sidebar">{sidebar}</aside>
    <main class="doc-main">
      <article class="markdown-body">
        {content_html}
      </article>
    </main>
  </div>
"""
    active = {
        "rest-api.html": "rest",
        "public-websocket.html": "public-ws",
        "private-websocket.html": "private-ws",
        "binance-compatibility.html": "binance",
        "api-reference.html": "reference",
    }.get(page["output"], "")
    return api_shell(page["title"], body, active=active)


def render_api_home(routes: list[dict[str, object]], counts: dict[str, int]) -> str:
    body = f"""
  <section class="hero">
    <div class="container">
      <div class="eyebrow">Matchengine Raft · client API documentation for automation traders</div>
      <h1>REST JSON, public WebSocket and private WebSocket <span class="grad">APIs.</span></h1>
      <p class="lead">Client-facing documentation for automated trading clients: the order-entry BFF REST JSON API, the Binance-style public market-data WebSocket API, the private user-data WebSocket API, and the Binance-compatible subsets. Payload fields, examples, limits, errors and reconnect rules are composed from the source references.</p>
      <div class="hero-actions">
        <a class="btn btn-primary" href="rest-api.html">REST API</a>
        <a class="btn" href="public-websocket.html">Public WebSocket API</a>
        <a class="btn" href="private-websocket.html">Private WebSocket API</a>
        <a class="btn" href="routes.html">Route catalogue</a>
      </div>
      <div class="stats">
        <div class="stat"><div class="v">{counts['rest']}</div><div class="k">REST JSON routes</div></div>
        <div class="stat"><div class="v">{counts['public-ws']}</div><div class="k">Public WebSocket routes</div></div>
        <div class="stat"><div class="v">{counts['private']}</div><div class="k">Private WebSocket / key routes</div></div>
        <div class="stat"><div class="v">{counts['binance']}</div><div class="k">Binance-compatible routes</div></div>
        <div class="stat"><div class="v">{len(PAGES)}</div><div class="k">Client API documents</div></div>
      </div>
    </div>
  </section>

  <section class="section">
    <div class="container">
      <div class="section-head">
        <h2>Client-facing API surfaces</h2>
        <p>Start with the three client surfaces. The Binance compatibility page maps the Binance-shaped subsets onto these endpoints and documents every gap.</p>
      </div>
      <div class="card-grid">
        <a class="card" href="rest-api.html">
          <div class="card-kicker">REST · JSON payloads</div>
          <h3>REST API</h3>
          <p>Native BFF <code>/api/v1</code>, <code>/options/v1</code>, <code>/delivery/v1</code> and legacy <code>/demo/api</code> endpoints plus Binance-shaped <code>/api/v3</code>, <code>/fapi/v1</code> and <code>/eapi/v1</code>. Exact decimal strings, error envelopes, pagination, order tickets, state and wallet shapes.</p>
          <div class="card-links"><span>REST API reference →</span><span>REST routes →</span></div>
        </a>
        <a class="card" href="public-websocket.html">
          <div class="card-kicker">Public WebSocket · Binance style</div>
          <h3>Public market-data WebSocket API</h3>
          <p><code>/ws</code>, <code>/ws/&lt;stream&gt;</code>, <code>/stream?streams=…</code>, <code>/market/stream</code> and <code>/public/stream</code>. SUBSCRIBE/UNSUBSCRIBE control, combined streams, trade/bookTicker/depth/kline/mark/options payloads, order-book sync rules and resync behavior.</p>
          <div class="card-links"><span>Public WebSocket reference →</span><span>Public WS routes →</span></div>
        </a>
        <a class="card" href="private-websocket.html">
          <div class="card-kicker">Private WebSocket · user data</div>
          <h3>Private user-data WebSocket API</h3>
          <p><code>/private/stream</code>, <code>/api/v1/private/stream</code>, <code>/ws/&lt;listenKey&gt;</code>, <code>/api/v1/private/assets</code> and <code>/api/v1/private/events</code>. Listen-key lifecycle, snapshots and patches, normalized <code>executionReport</code>/<code>ORDER_TRADE_UPDATE</code>/<code>ACCOUNT_UPDATE</code> frames and reconnect replay.</p>
          <div class="card-links"><span>Private WebSocket reference →</span><span>Private WS routes →</span></div>
        </a>
        <a class="card" href="binance-compatibility.html">
          <div class="card-kicker">Binance standard mapping</div>
          <h3>Binance compatibility</h3>
          <p>Spot <code>/api/v3</code>, Perpetual <code>/fapi/v1</code> and Options <code>/eapi/v1</code> REST, public streams and private user-data streams: authentication, symbol conventions, response projections, rate limits and documented deviations.</p>
          <div class="card-links"><span>Binance compatibility contract →</span><span>Compatibility gaps →</span></div>
        </a>
      </div>
    </div>
  </section>

  <section class="section" style="padding-top:6px">
    <div class="container">
      <div class="section-head">
        <h2>Reference documents</h2>
        <p>All client API references rendered to HTML. The source Markdown remains canonical; links outside the client API set open on GitHub.</p>
      </div>
      <div class="card-grid">
        {''.join(
            f'<a class="card" href="{page["output"]}"><div class="card-kicker">Client API reference</div>'
            f'<h3>{html_escape(page["label"])}</h3><p>{html_escape(page["summary"])}</p>'
            f'<div class="card-links"><span>Open rendered document →</span></div></a>'
            for page in PAGES
        )}
      </div>
      <div class="callout">
        <h3>Conventions at a glance</h3>
        <p><strong>JSON decimals</strong> are exact strings (never JSON numbers/floats) for prices, quantities, balances, fees and margin. All times are Unix milliseconds. Errors use the shared <code>{{code,msg,kind,retryable,retryAfterMs,data}}</code> envelope with Binance numeric codes; native routes also retain the legacy <code>error</code> wrapper.</p>
        <p><strong>Public API</strong> means the public market-data WebSocket streams. <strong>Private API</strong> means the private user-data WebSocket sockets and listen-key lifecycles. <strong>REST API</strong> means the client-facing JSON order/account/market-data endpoints.</p>
      </div>
    </div>
  </section>
"""
    return api_shell("API documentation", body, active="home")


def render_rust_hub() -> str:
    cards = []
    for crate in CRATES:
        links = []
        for entry, label in crate["entries"]:
            links.append(
                f'<a href="{crate["id"]}/{entry}/index.html">{html_escape(label)} rustdoc →</a>'
            )
        links.append(f'<a href="{crate["id"]}/index.html">crate index →</a>')
        kind_badge = (
            '<span class="badge warn">binary · private items</span>'
            if crate["private_items"]
            else '<span class="badge info">library</span>'
        )
        cards.append(
            f'<div class="card"><div class="card-kicker">{html_escape(crate["subtitle"])}</div>'
            f'<h3>{html_escape(crate["title"])} {kind_badge}</h3>'
            f'<p>{html_escape(crate["description"])}</p>'
            f'<div class="card-links">{"".join(links)}</div></div>'
        )
    body = f"""
  <section class="hero">
    <div class="container">
      <div class="eyebrow">Rust API documentation</div>
      <h1>Rust crate docs for the <span class="grad">matching platform.</span></h1>
      <p class="lead">Generated with <code>cargo doc --no-deps --locked</code> for every Rust crate in the repository. The order-entry BFF is documented with private items so its REST handlers, JSON payload structs and private WebSocket modules are visible; the market-data crate exposes its public stream protocol and JSON payload functions.</p>
      <div class="hero-actions">
        <a class="btn btn-primary" href="../api/index.html">Client API docs</a>
        <a class="btn" href="../api/rest-api.html">REST API</a>
        <a class="btn" href="../api/public-websocket.html">Public WebSocket</a>
        <a class="btn" href="../api/private-websocket.html">Private WebSocket</a>
      </div>
    </div>
  </section>

  <section class="section">
    <div class="container">
      <div class="section-head">
        <h2>Public API entry points</h2>
        <p>For client-facing REST JSON, public market-data WebSocket and private user-data WebSocket contracts, use these generated pages alongside the rustdoc modules.</p>
      </div>
      <div class="card-grid">
        <a class="card" href="../api/index.html">
          <div class="card-kicker">Client API documentation</div>
          <h3>REST, public and private WebSocket APIs</h3>
          <p>REST JSON payloads, public market-data WebSocket, private user-data WebSocket, Binance compatibility and source-derived route catalogue for automation traders.</p>
          <div class="card-links"><span>Open API docs →</span></div>
        </a>
        <a class="card" href="order_system/matchengine_raft_demo/index.html">
          <div class="card-kicker">Order-system BFF rustdoc</div>
          <h3>BFF modules &amp; payload types</h3>
          <p>Actix handlers, request/response structs, native and Binance-compatible REST modules, private stream/listen-key code and ledger flows.</p>
          <div class="card-links"><span>Open rustdoc →</span></div>
        </a>
        <a class="card" href="market_data_system/matchengine_marketdata/index.html">
          <div class="card-kicker">Market-data rustdoc</div>
          <h3>Streams, protocol &amp; payloads</h3>
          <p><code>protocol</code>, <code>server</code>, <code>session</code>, discovery, feed sources, options marks and history.</p>
          <div class="card-links"><span>Open rustdoc →</span></div>
        </a>
      </div>
    </div>
  </section>

  <section class="section" style="padding-top:8px">
    <div class="container">
      <div class="section-head">
        <h2>Crate documentation</h2>
        <p>Each crate is documented in its own rustdoc tree. The client-facing API contract lives in the API docs above; rustdoc covers the implementation types behind it.</p>
      </div>
      <div class="card-grid">
        {''.join(cards)}
      </div>
    </div>
  </section>
"""
    return rust_shell("Rust documentation", body, depth=0, active="rust")


def render_crate_group_index(crate: dict[str, object]) -> str:
    links = []
    for entry, label in crate["entries"]:  # type: ignore[index]
        links.append(
            f'<a class="card" href="{entry}/index.html"><div class="card-kicker">{html_escape(entry)}</div>'
            f'<h3>{html_escape(label)}</h3><p>Open the rustdoc index for this crate target.</p>'
            f'<div class="card-links"><span>Open rustdoc →</span></div></a>'
        )
    body = f"""
  <section class="hero">
    <div class="container">
      <div class="eyebrow">Rust crate documentation</div>
      <h1>{html_escape(str(crate["title"]))}</h1>
      <p class="lead">{html_escape(str(crate["description"]))}</p>
      <div class="hero-actions">
        <a class="btn" href="../index.html">All Rust docs</a>
        <a class="btn" href="../../api/index.html">REST / WebSocket API docs</a>
      </div>
    </div>
  </section>
  <section class="section">
    <div class="container">
      <div class="card-grid">{''.join(links)}</div>
    </div>
  </section>
"""
    return rust_shell(str(crate["title"]), body, depth=2, active="rust")


# ---------------------------------------------------------------------------
# Build actions
# ---------------------------------------------------------------------------

def run_cargo_doc(crate: dict[str, object]) -> Path:
    manifest = ROOT / str(crate["manifest"])
    cmd = [
        "cargo",
        "doc",
        "--manifest-path",
        str(manifest),
        "--no-deps",
        "--locked",
    ]
    cmd.extend(str(arg) for arg in crate.get("extra_args", []))
    if crate.get("private_items"):
        cmd.append("--document-private-items")
    print(f"[rustdoc] {' '.join(cmd)}", flush=True)
    subprocess.run(cmd, cwd=ROOT, check=True)
    doc_dir = manifest.parent / "target" / "doc"
    if not doc_dir.is_dir():
        raise SystemExit(f"cargo doc did not create {doc_dir}")
    return doc_dir


def build_rust_docs(docs_dir: Path, skip_build: bool) -> None:
    out_root = docs_dir / "rust"
    if out_root.exists():
        shutil.rmtree(out_root)
    out_root.mkdir(parents=True)

    for crate in CRATES:
        doc_dir = ROOT / str(crate["manifest"])
        doc_dir = doc_dir.parent / "target" / "doc"
        if not skip_build:
            doc_dir = run_cargo_doc(crate)
        elif not doc_dir.is_dir():
            raise SystemExit(
                f"--skip-build requested but {doc_dir} does not exist; run cargo doc first"
            )
        destination = out_root / str(crate["id"])
        print(f"[publish] {crate['id']} <- {doc_dir.relative_to(ROOT)}", flush=True)
        shutil.copytree(
            doc_dir,
            destination,
            ignore=shutil.ignore_patterns(".lock"),
        )
        for entry, _label in crate["entries"]:  # type: ignore[index]
            entry_index = destination / entry / "index.html"
            if not entry_index.exists():
                raise SystemExit(
                    f"missing rustdoc entry {entry_index}; check crate target names in helper config"
                )
        (destination / "index.html").write_text(
            render_crate_group_index(crate), encoding="utf-8"
        )

    (out_root / "index.html").write_text(render_rust_hub(), encoding="utf-8")
    print(f"[publish] Rust docs hub -> {out_root / 'index.html'}")


def build_api_docs(docs_dir: Path) -> None:
    out_root = docs_dir / "api"
    if out_root.exists():
        shutil.rmtree(out_root)
    out_root.mkdir(parents=True)

    routes = extract_routes(ROOT)
    counts = route_counts(routes)
    (out_root / "routes.json").write_text(
        __import__("json").dumps(
            {
                "source_repository": GITHUB_REPO,
                "classification": KIND_LABELS,
                "counts": counts,
                "routes": routes,
            },
            indent=2,
            ensure_ascii=False,
        )
        + "\n",
        encoding="utf-8",
    )
    (out_root / "routes.html").write_text(render_routes_page(routes, counts), encoding="utf-8")
    for page in PAGES:
        print(f"[api] render {page['label']} -> api/{page['output']}", flush=True)
        (out_root / page["output"]).write_text(render_markdown_page(page), encoding="utf-8")
    (out_root / "index.html").write_text(render_api_home(routes, counts), encoding="utf-8")
    print(
        f"[publish] API docs -> {out_root / 'index.html'} "
        f"({len(routes)} routes: {counts['rest']} REST, "
        f"{counts['public-ws']} public WS, {counts['private']} private)"
    )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Generate rustdoc and REST/WebSocket API docs into the docs Pages repository.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    parser.add_argument(
        "--docs-dir",
        default=str((ROOT / ".." / "docs").resolve()),
        help="target GitHub Pages project directory (default: ../docs)",
    )
    parser.add_argument(
        "--skip-rustdoc",
        action="store_true",
        help="do not run cargo doc or replace ../docs/rust",
    )
    parser.add_argument(
        "--skip-api",
        action="store_true",
        help="do not render Markdown API pages or replace ../docs/api",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="reuse existing crate target/doc output instead of running cargo doc",
    )
    args = parser.parse_args()

    docs_dir = Path(args.docs_dir).resolve()
    if not docs_dir.is_dir():
        print(
            f"error: docs site directory does not exist: {docs_dir}\n"
            "Clone https://github.com/raymondshe/docs beside this repository first.",
            file=sys.stderr,
        )
        return 2
    if args.skip_rustdoc and args.skip_api:
        print("error: --skip-rustdoc and --skip-api together leave nothing to do", file=sys.stderr)
        return 2

    # Make sure GitHub Pages serves rustdoc's generated files (including any
    # underscore-prefixed paths) without Jekyll processing.
    (docs_dir / ".nojekyll").touch()

    if not args.skip_rustdoc:
        build_rust_docs(docs_dir, args.skip_build)
    if not args.skip_api:
        build_api_docs(docs_dir)

    print("generate-rust-docs: done")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
