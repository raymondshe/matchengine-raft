// Read-only perp/options/delivery ledger console. Every value comes from the
// status listener's summary/lookup endpoints; no writes or actions are exposed.

const $ = (id) => document.getElementById(id);

function text(value) {
  if (value === null || value === undefined) return "—";
  if (typeof value === "object") return JSON.stringify(value);
  return String(value);
}

function table(rows, columns) {
  const wrap = document.createElement("div");
  if (!rows || rows.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = "no rows";
    wrap.append(empty);
    return wrap;
  }
  const el = document.createElement("table");
  const thead = document.createElement("thead");
  const headRow = document.createElement("tr");
  for (const [label] of columns) {
    const th = document.createElement("th");
    th.textContent = label;
    headRow.append(th);
  }
  thead.append(headRow);
  const tbody = document.createElement("tbody");
  for (const row of rows) {
    const tr = document.createElement("tr");
    for (const [, get] of columns) {
      const td = document.createElement("td");
      const value = get(row);
      td.textContent = text(value);
      if (value !== null && typeof value === "object") td.className = "wrap";
      tr.append(td);
    }
    tbody.append(tr);
  }
  el.append(thead, tbody);
  wrap.append(el);
  return wrap;
}

function renderInto(id, rows, columns) {
  const node = $(id);
  node.replaceChildren(table(rows, columns));
}

async function fetchJSON(path) {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) {
    const detail = await response.text().catch(() => "");
    throw new Error(`${response.status} ${response.statusText} ${detail}`.trim());
  }
  return response.json();
}

function setChip(id, label, tone) {
  const chip = $(id);
  chip.classList.remove("ok", "err");
  if (tone) chip.classList.add(tone);
  chip.textContent = label;
}

function render(data) {
  const product = data.product === "options"
    ? "options"
    : data.product === "delivery" ? "delivery" : "perp";
  const node = data.node || {};
  const stats = data.stats || {};
  const title = product === "options"
    ? "Options ledger"
    : product === "delivery" ? "Delivery futures ledger" : "Perpetual ledger";
  const productName = product === "delivery" ? "delivery futures ledger" : `${product} ledger`;
  $("product-label").textContent = `${productName} · read-only`;
  $("product-title").textContent = title;
  document.title = `${title} — Read-only Console`;
  $("node-chip").textContent = `node ${text(node.id)}`;
  $("node-meta").textContent =
    `leader ${text(node.leader)} · term ${text(node.term)} · applied ${text(node.applied)} / log ${text(node.last_log)} · seq ${text(stats.seq)}`;
  setChip("cluster-chip", node.leader !== null && node.leader !== undefined ? "cluster up" : "no leader",
    node.leader !== null && node.leader !== undefined ? "ok" : "err");
  $("leader-chip").textContent = `Leader ${text(node.leader)}`;
  $("term-chip").textContent = `Term ${text(node.term)}`;
  $("cluster-meta").textContent = `${(node.nodes || []).length} node(s)`;

  const cardKeys = product === "options"
    ? ["seq", "accounts", "holds", "contracts", "contracts_trading", "positions", "orders", "pending_outbox", "outbox_leases", "bridge_pending"]
    : product === "delivery"
      ? ["seq", "accounts", "holds", "contracts", "positions", "orders", "conditional_orders", "settlement_records", "insurance_pools", "liquidations", "pending_outbox", "outbox_leases", "bridge_pending"]
      : ["seq", "accounts", "holds", "instruments", "positions", "orders", "conditional_orders", "pending_outbox", "outbox_leases", "bridge_pending"];
  const cards = document.createDocumentFragment();
  for (const key of cardKeys) {
    if (!(key in stats)) continue;
    const card = document.createElement("div");
    card.className = "card";
    const title = document.createElement("h3");
    title.textContent = key.replaceAll("_", " ");
    const value = document.createElement("div");
    value.className = "value";
    value.textContent = text(stats[key]);
    card.append(title, value);
    cards.append(card);
  }
  $("cards").replaceChildren(cards);

  renderInto("cluster", node.nodes || [], [
    ["id", (row) => row.id],
    ["address", (row) => row.addr],
    ["voter", (row) => (row.voter ? "yes" : "no")],
  ]);

  const isOptions = product === "options";
  const isDelivery = product === "delivery";
  const contractLabel = isOptions || isDelivery ? "contract" : "instrument";
  $("book-title").textContent = isOptions || isDelivery ? "Contracts" : "Instruments";
  if (isOptions) {
    $("book-meta").textContent = `${(data.contracts || []).length} contract(s)`;
    renderInto("book", data.contracts || [], [
      ["contract", (row) => row.contract_id],
      ["target", (row) => row.target],
      ["strike", (row) => row.strike],
      ["right", (row) => row.right],
      ["expiry", (row) => row.expiry_ts],
      ["status", (row) => row.status],
      ["tick", (row) => row.price_tick],
    ]);
  } else if (isDelivery) {
    $("book-meta").textContent = `${(data.contracts || []).length} contract(s)`;
    renderInto("book", data.contracts || [], [
      ["contract", (row) => row.contractId],
      ["target", (row) => row.target],
      ["alias", (row) => row.displayAlias],
      ["type", (row) => row.contractType],
      ["expiry", (row) => row.expiryTs],
      ["status", (row) => row.status],
      ["tick", (row) => row.priceTick],
      ["leverage", (row) => row.maxLeverage],
    ]);
  } else {
    $("book-meta").textContent = `${(data.instruments || []).length} instrument(s)`;
    renderInto("book", data.instruments || [], [
      ["instrument", (row) => row.instrument_id],
      ["target", (row) => row.target],
      ["symbol", (row) => row.symbol_id],
      ["base", (row) => row.base_asset],
      ["quote", (row) => row.quote_asset],
      ["tick", (row) => row.price_tick],
      ["leverage", (row) => row.max_leverage],
    ]);
  }

  $("accounts-meta").textContent = `${(data.accounts || []).length} row(s)`;
  renderInto("accounts", data.accounts || [], [
    ["owner / account", (row) => row.owner ?? row.account],
    ["asset", (row) => row.asset],
    ["available", (row) => row.available],
    ["held", (row) => row.held],
  ]);

  const rawPositions = data.positions;
  const positions = Array.isArray(rawPositions)
    ? rawPositions
    : (rawPositions?.positions || []).map((position) => ({
        position,
        mark: rawPositions.marks?.[position.contract] ?? null,
        contract: rawPositions.contracts?.[position.contract] ?? null,
      }));
  $("positions-meta").textContent = `${positions.length} row(s)`;
  renderInto("positions", positions, [
    ["user", (row) => (row.position || row).user],
    [contractLabel, (row) => (row.position || row).contract ?? (row.position || row).instrument],
    ["size", (row) => (row.position || row).size],
    ["entry", (row) => (row.position || row).entry_price],
    ["margin", (row) => (row.position || row).margin],
    ["realized", (row) => (row.position || row).realized_pnl],
    ["mark", (row) => row.mark?.mark],
  ]);

  $("orders-meta").textContent = `${(data.orders || []).length} row(s)`;
  renderInto("orders", data.orders || [], [
    ["id", (row) => (row.order || row).id],
    ["user", (row) => (row.order || row).user],
    [contractLabel, (row) => (row.order || row).contract ?? (row.order || row).instrument],
    ["side", (row) => (row.order || row).side],
    ["price", (row) => (row.order || row).price],
    ["volume", (row) => (row.order || row).volume],
    ["filled", (row) => (row.order || row).filled_volume],
    ["state", (row) => (row.order || row).state],
  ]);

  $("outbox-meta").textContent = `${(data.outbox || []).length} row(s)`;
  renderInto("outbox", data.outbox || [], [
    ["order", (row) => row.order_id],
    ["kind", (row) => row.kind],
    ["state", (row) => row.state],
    ["attempts", (row) => row.attempts],
    ["seq", (row) => row.seq],
  ]);

  const bridge = data.bridge || {};
  const bridgeStats = bridge.stats || {};
  $("bridge-meta").textContent =
    `${text(bridgeStats.pending)} pending · ${text(bridgeStats.complete)} complete · ${text(bridgeStats.failed)} failed · ${text(bridgeStats.total)} total`;
  renderInto("bridge", bridge.pending || [], [
    ["transfer", (row) => row.transfer_id],
    ["user", (row) => row.user],
    ["amount", (row) => row.amount],
    ["direction", (row) => row.direction],
    ["state", (row) => row.state],
    ["updated", (row) => row.updated_ms],
  ]);
}

let loading = false;

async function refresh() {
  if (loading) return;
  loading = true;
  try {
    const data = await fetchJSON("/console/api/summary");
    render(data);
    $("updated").textContent = new Date().toLocaleTimeString();
  } catch (error) {
    setChip("cluster-chip", "unreachable", "err");
    $("node-meta").textContent = String(error);
  } finally {
    loading = false;
  }
}

$("refresh-button").addEventListener("click", refresh);

$("lookup-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const key = $("lookup-key").value.trim();
  if (!key) return;
  const result = $("lookup-result");
  result.textContent = "reading…";
  try {
    const data = await fetchJSON(`/console/api/lookup?key=${encodeURIComponent(key)}`);
    result.textContent = JSON.stringify(data.value, null, 2);
  } catch (error) {
    result.textContent = String(error);
  }
});

refresh();
setInterval(() => {
  if ($("auto-refresh").checked) refresh();
}, 2000);
