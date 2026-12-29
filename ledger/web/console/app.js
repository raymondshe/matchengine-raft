(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const state = {
    node: null,
    cluster: null,
    ledger: null,
    actions: [],
    timer: null,
    loading: false,
  };

  const fmt = (value) => (value === null || value === undefined ? "—" : String(value));
  const fmtTime = (ms) => {
    if (!ms) return "—";
    const date = new Date(ms);
    return Number.isNaN(date.getTime()) ? "—" : date.toLocaleString();
  };
  const esc = (value) =>
    String(value ?? "")
      .replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;")
      .replaceAll('"', "&quot;")
      .replaceAll("'", "&#39;");
  const short = (value, limit = 18) => {
    const text = String(value ?? "");
    return text.length > limit ? `${text.slice(0, limit)}…` : text;
  };
  const number = (value) =>
    value === null || value === undefined ? "—" : Number(value).toLocaleString();

  function setChip(id, label, kind) {
    const element = $(id);
    if (!element) return;
    element.className = `chip ${kind || ""}`.trim();
    element.textContent = "";
    const dot = document.createElement("span");
    dot.className = `dot ${kind || ""}`.trim();
    element.appendChild(dot);
    element.appendChild(document.createTextNode(` ${label}`));
  }

  function setBadge(id, label, kind) {
    const element = $(id);
    if (!element) return;
    element.className = `badge ${kind || ""}`.trim();
    element.textContent = label;
  }

  function text(id, value) {
    const element = $(id);
    if (element) element.textContent = fmt(value);
  }

  function tableRows(id, rows, colspan, emptyText) {
    const body = $(id);
    if (!body) return;
    if (!rows.length) {
      body.innerHTML = `<tr><td colspan="${colspan}" class="muted">${esc(emptyText)}</td></tr>`;
      return;
    }
    body.innerHTML = rows.join("");
  }

  async function fetchJSON(url, options = {}) {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 4000);
    try {
      const response = await fetch(url, {
        ...options,
        signal: controller.signal,
        headers: { Accept: "application/json", ...(options.headers || {}) },
      });
      const body = await response.json().catch(() => null);
      if (!response.ok) {
        throw new Error(body?.error || body?.message || `HTTP ${response.status}`);
      }
      return body;
    } finally {
      clearTimeout(timeout);
    }
  }

  async function action(path, body, resultElement) {
    if (resultElement) {
      resultElement.className = "result muted";
      resultElement.textContent = "working…";
    }
    try {
      const response = await fetch(path, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Console-Action": "1",
        },
        body: JSON.stringify(body || {}),
      });
      const payload = await response.json().catch(() => null);
      const message =
        payload?.message ||
        payload?.error ||
        (response.ok ? "accepted" : `HTTP ${response.status}`);
      if (resultElement) {
        resultElement.className = `result ${response.ok ? "good" : "bad"}`;
        resultElement.textContent = message;
      }
      await refresh();
    } catch (error) {
      if (resultElement) {
        resultElement.className = "result bad";
        resultElement.textContent = error.message;
      }
    }
  }

  function leaderSnapshot(cluster) {
    if (!cluster || cluster.leaderId === null || cluster.leaderId === undefined) return null;
    const leader = cluster.nodes.find((node) => node.nodeId === cluster.leaderId);
    return leader?.snapshot || null;
  }

  function renderTop() {
    const node = state.node;
    const cluster = state.cluster;
    if (!node) return;
    setChip(
      "cluster-chip",
      node.healthy ? "Healthy" : "Unhealthy",
      node.healthy ? "good" : "bad",
    );
    text("leader-chip", `Leader ${fmt(node.leaderId)}`);
    text("term-chip", `Term ${node.term}`);
    text("updated", `updated ${new Date().toLocaleTimeString()}`);
    text("node-chip", `node-${node.nodeId}`);
    text("node-title", `node-${node.nodeId}`);
    text(
      "node-meta",
      `${node.raftState} · applied ${number(node.lastAppliedIndex)} / log ${number(node.lastLogIndex)} · seq ${number(node.ledger?.seq)}`,
    );
    text("footer-version", `v${node.version} · node ${node.nodeId}`);

    const nodes = cluster?.nodes || [];
    const reachable = nodes.filter((member) => member.reachable).length;
    text("member-count", `${nodes.length} members`);
    text("stat-leader", fmt(node.leaderId));
    text(
      "stat-leader-foot",
      node.leaderId === node.nodeId ? "this node is the leader" : "remote leader",
    );
    text("stat-reachable", `${reachable}/${nodes.length}`);
    text("stat-reachable-foot", cluster ? "cluster aggregate" : "waiting for cluster");
    text("stat-seq", number(node.ledger?.seq));
    text("stat-orders", number(node.ledger?.orders));
    text("stat-outbox", number(node.ledger?.outbox));
    text(
      "stat-outbox-foot",
      `${number(node.ledger?.outboxPending)} pending · ${number(node.ledger?.outboxQuarantined)} quarantined`,
    );

    const warnings = [...(cluster?.warnings || []), ...(node.errors || [])];
    const banner = $("warning-banner");
    if (warnings.length) {
      banner.hidden = false;
      $("warning-text").textContent = warnings.join(" · ");
    } else {
      banner.hidden = true;
    }
  }

  function renderNodes() {
    const cluster = state.cluster;
    if (!cluster) return;
    const rows = cluster.nodes.map((member) => {
      const snapshot = member.snapshot;
      const healthy = member.local
        ? state.node?.healthy
        : snapshot?.healthy;
      const role = member.role || "member";
      const stateText = snapshot?.raftState || "—";
      const leader = snapshot?.leaderId ?? cluster.leaderId;
      const health = member.reachable
        ? healthy
          ? "healthy"
          : "degraded"
        : "unreachable";
      const healthClass = health === "healthy" ? "good" : health === "degraded" ? "warn" : "bad";
      const lag = snapshot
        ? Math.max(0, (snapshot.lastLogIndex ?? 0) - (snapshot.lastAppliedIndex ?? 0))
        : null;
      return `<tr>
        <td><div class="node-id"><span class="dot ${healthClass}"></span><strong>node-${member.nodeId}</strong>${member.local ? ' <span class="muted">this node</span>' : ""}</div><div class="mono muted">${esc(member.addr || "—")}</div></td>
        <td><span class="badge ${role === "voter" ? "leader" : "neutral"}">${esc(role)}</span></td>
        <td>${esc(stateText)}</td>
        <td><span class="badge ${healthClass}">${esc(health)}</span></td>
        <td>${leader === null || leader === undefined ? "—" : `node-${leader}`}</td>
        <td class="mono">${number(snapshot?.lastLogIndex)}</td>
        <td class="mono">${number(snapshot?.lastAppliedIndex)}</td>
        <td class="mono">${lag === null ? "—" : number(lag)}</td>
      </tr>`;
    });
    tableRows("nodes-body", rows, 8, "no membership");
  }

  function renderRaft() {
    const node = state.node;
    if (!node) return;
    setBadge("raft-health", node.healthy ? "healthy" : "stopped", node.healthy ? "good" : "bad");
    text("raft-role", node.raftState);
    text("raft-term", node.term);
    text("raft-last-log", number(node.lastLogIndex));
    text("raft-local-committed", number(node.localCommittedIndex));
    text("raft-cluster-committed", number(node.clusterCommittedIndex));
    text("raft-applied", number(node.lastAppliedIndex));
    text("raft-snapshot", number(node.snapshotIndex));
    text("raft-purged", number(node.purgedIndex));
    text("raft-voters", `voters ${node.voters?.length ?? 0}`);
    text("raft-learners", `learners ${node.learners?.length ?? 0}`);
    const rows = (node.replication || []).map(
      (row) => `<tr>
        <td>node-${row.nodeId}</td>
        <td class="mono">${number(row.matchedIndex)}</td>
        <td class="mono">${number(row.lag)}</td>
      </tr>`,
    );
    tableRows("replication-body", rows, 3, "leader view unavailable");
    setBadge(
      "replication-scope",
      node.leaderId === node.nodeId ? "leader view" : "follower",
      node.leaderId === node.nodeId ? "leader" : "neutral",
    );
  }

  function orderStateClass(orderState) {
    if (["filled", "cancelled", "rejected", "expired"].includes(orderState)) {
      return orderState === "filled" ? "good" : "neutral";
    }
    if (orderState === "partially_filled") return "warn";
    return "leader";
  }

  function renderLedger() {
    const ledger = state.ledger;
    if (!ledger) return;
    text("stat-accounts", number(ledger.stats?.accountRows));
    text("stat-holds", number(ledger.stats?.holds));
    text("stat-cursors", ledger.cursors?.length ?? 0);
    text("stat-leases", number(ledger.stats?.outboxLeases));
    const showInternal = $("show-internal-accounts")?.checked ?? false;
    const userAccounts = ledger.accounts || [];
    const internalAccounts = ledger.internalAccounts || [];
    const visibleAccounts = showInternal
      ? [...userAccounts, ...internalAccounts]
      : userAccounts;
    text(
      "accounts-count",
      showInternal
        ? `${userAccounts.length} users · ${internalAccounts.length} internal`
        : `${userAccounts.length} users · ${internalAccounts.length} internal hidden`,
    );
    text("holds-count", `${ledger.holds?.length ?? 0} shown`);
    text("orders-count", `${ledger.orders?.length ?? 0} shown`);
    text("outbox-count", `${ledger.outbox?.length ?? 0} shown`);

    const accounts = visibleAccounts.map(
      (row) => `<tr>
        <td class="mono">${esc(row.owner)}</td>
        <td class="mono">${esc(row.asset)}</td>
        <td>${esc(row.bucket)}</td>
        <td class="mono num">${esc(row.amount)}</td>
      </tr>`,
    );
    tableRows("accounts-body", accounts, 4, "no accounts");

    const holds = (ledger.holds || []).map(
      (row) => `<tr>
        <td class="mono mono-wrap" title="${esc(row.id)}">${esc(short(row.id))}</td>
        <td>${esc(row.user)}</td>
        <td class="mono">${esc(row.asset)}</td>
        <td class="mono mono-wrap" title="${esc(row.orderId || "")}">${esc(row.orderId ? short(row.orderId) : "—")}</td>
        <td class="mono num">${esc(row.remaining)}</td>
      </tr>`,
    );
    tableRows("holds-body", holds, 5, "no holds");

    const orders = (ledger.orders || []).map(
      (row) => `<tr>
        <td class="mono mono-wrap" title="${esc(row.id)}">${esc(short(row.id))}</td>
        <td>${esc(row.user)}</td>
        <td>${esc(row.target)}</td>
        <td>${esc(row.side)}</td>
        <td class="mono">${esc(row.price)}</td>
        <td class="mono num">${esc(row.openVolume)}</td>
        <td><span class="badge ${orderStateClass(row.state)}">${esc(row.state)}</span></td>
        <td class="mono">${esc(row.engineSequence)}</td>
        <td class="mono">${esc(row.holdAmount)} <span class="muted">asset ${esc(row.holdAsset)}</span></td>
      </tr>`,
    );
    tableRows("orders-body", orders, 9, "no order intents");

    const outbox = (ledger.outbox || []).map(
      (row) => `<tr>
        <td class="mono mono-wrap" title="${esc(row.orderId)}">${esc(short(row.orderId))}</td>
        <td>${esc(row.kind)}</td>
        <td><span class="badge ${row.state === "pending" ? "warn" : row.state === "dead" || row.state === "quarantined" ? "bad" : "good"}">${esc(row.state)}</span></td>
        <td class="mono num">${esc(row.attempts)}</td>
        <td class="mono num">${esc(row.seq)}</td>
      </tr>`,
    );
    tableRows("outbox-body", outbox, 5, "outbox empty");

    const cursors = (ledger.cursors || []).map(
      (row) => `<tr>
        <td class="mono">${esc(row.target)}</td>
        <td class="mono">${esc(row.engineId)}</td>
        <td class="mono">${number(row.logIndex)}</td>
        <td class="mono">${esc(row.ordinal)}</td>
      </tr>`,
    );
    tableRows("cursors-body", cursors, 4, "no engine cursors");

    const targets = (ledger.targets || []).map(
      (row) => `<tr>
        <td class="mono">${esc(row.target)}</td>
        <td><span class="badge ${row.closeOnly ? "bad" : "good"}">${row.closeOnly ? "close-only" : "open"}</span></td>
        <td class="mono mono-wrap">${esc(row.reason || "—")}</td>
        <td class="mono num">${esc(row.updatedSeq)}</td>
      </tr>`,
    );
    tableRows("targets-body", targets, 4, "all targets open");
  }

  function renderRecentOrders() {
    const ledger = state.ledger;
    if (!ledger) return;
    text("recent-orders-count", `${ledger.orders?.length ?? 0} shown`);
    const rows = (ledger.orders || []).map(
      (row) => `<tr>
        <td class="mono mono-wrap" title="${esc(row.id)}">${esc(short(row.id))}</td>
        <td>${esc(row.user)}</td>
        <td>${esc(row.target)}</td>
        <td>${esc(row.side)}</td>
        <td class="mono">${esc(row.price)}</td>
        <td class="mono">${esc(row.openVolume)}</td>
        <td><span class="badge ${orderStateClass(row.state)}">${esc(row.state)}</span></td>
        <td class="mono">${esc(row.engineSequence)}</td>
        <td class="mono">${esc(row.holdAmount)}</td>
        <td class="mono">${esc(row.updatedSeq)}</td>
      </tr>`,
    );
    tableRows("recent-orders-body", rows, 10, "no order intents");
  }

  function renderActions() {
    const select = $("action-transfer-target");
    const cluster = state.cluster;
    if (select && cluster) {
      const current = select.value;
      const options = cluster.nodes
        .filter((node) => node.nodeId !== state.node?.nodeId)
        .map((node) => `<option value="${node.nodeId}">node-${node.nodeId} · ${esc(node.role)}</option>`)
        .join("");
      select.innerHTML = options || '<option value="">no other node</option>';
      if ([...select.options].some((option) => option.value === current)) {
        select.value = current;
      }
    }
    const rows = (state.actions || []).map(
      (record) => `<tr>
        <td class="mono">${esc(new Date(record.atMs).toLocaleTimeString())}</td>
        <td>${esc(record.action)}</td>
        <td><span class="badge ${record.result === "accepted" ? "good" : "bad"}">${esc(record.result)}</span></td>
        <td class="muted mono-wrap" title="${esc(record.error || "")}">${esc(record.error || "—")}</td>
      </tr>`,
    );
    tableRows("action-log-body", rows, 4, "no actions yet");
  }

  function renderDiagnostics() {
    if (!state.node) return;
    $("raw-json").textContent = JSON.stringify(state.node, null, 2);
  }

  async function refresh() {
    if (state.loading) return;
    state.loading = true;
    try {
      const [node, cluster, ledger, actions] = await Promise.all([
        fetchJSON("/console/api/node"),
        fetchJSON("/console/api/cluster"),
        fetchJSON("/console/api/ledger"),
        fetchJSON("/console/api/actions"),
      ]);
      state.node = node;
      state.cluster = cluster;
      state.ledger = ledger;
      state.actions = actions;
      renderTop();
      renderNodes();
      renderRaft();
      renderLedger();
      renderRecentOrders();
      renderActions();
      renderDiagnostics();
    } catch (error) {
      setChip("cluster-chip", error.message, "bad");
    } finally {
      state.loading = false;
    }
  }

  function schedule() {
    if (state.timer) clearInterval(state.timer);
    state.timer = null;
    if ($("auto-refresh").checked && !document.hidden) {
      state.timer = setInterval(refresh, 2000);
    }
  }

  function renderSearchResult(result) {
    const card = $("search-result");
    card.hidden = false;
    if (!result || !result.found || !result.order) {
      card.innerHTML = `<div class="result-head"><strong>No order intent found</strong></div>
        <p class="muted">Check the target and sequence. The search uses the replicated engine sequence index, not a client order id.</p>`;
      return;
    }
    const order = result.order;
    card.innerHTML = `<div class="result-head">
        <strong class="mono">${esc(order.id)}</strong>
        <span class="badge ${orderStateClass(order.state)}">${esc(order.state)}</span>
      </div>
      <div class="kv-grid">
        <div class="kv"><span>User</span><span>${esc(order.user)}</span></div>
        <div class="kv"><span>Target</span><span>${esc(order.target)}</span></div>
        <div class="kv"><span>Side</span><span>${esc(order.side)}</span></div>
        <div class="kv"><span>Price</span><span class="mono">${esc(order.price)}</span></div>
        <div class="kv"><span>Open volume</span><span class="mono">${esc(order.openVolume)}</span></div>
        <div class="kv"><span>Filled</span><span class="mono">${esc(order.filledVolume)}</span></div>
        <div class="kv"><span>Engine sequence</span><span class="mono">${esc(order.engineSequence)}</span></div>
        <div class="kv"><span>Engine id</span><span class="mono">${esc(order.engineId)}</span></div>
        <div class="kv"><span>Hold</span><span class="mono">${esc(order.holdAmount)} asset ${esc(order.holdAsset)}</span></div>
        <div class="kv"><span>Submit / cancel / amend</span><span class="mono">${esc(order.submit)} / ${esc(order.cancel || "—")} / ${esc(order.amend || "—")}</span></div>
        <div class="kv"><span>Created / updated</span><span class="mono">${esc(order.createdSeq)} / ${esc(order.updatedSeq)}</span></div>
        <div class="kv"><span>Pending</span><span>${order.cancelPending ? "cancel" : order.amendPending ? "amend" : "none"}</span></div>
      </div>
      <div class="result-actions">
        <button class="btn" type="button" id="search-rebind">Rebind engine sequence</button>
        <button class="btn" type="button" id="search-confirm-amend">Confirm pending amend</button>
        <button class="btn" type="button" id="search-reject-amend">Reject pending amend</button>
        <button class="btn" type="button" id="search-cancel">Release ledger hold</button>
      </div>
      <p class="inline-note">Rebind moves the sequence index without changing terms. Confirm applies the pending amend terms and binds the engine sequence; reject releases its reserved delta. Release only when the engine order is already gone.</p>`;

    $("search-rebind").addEventListener("click", async () => {
      const engine = window.prompt("Engine id", String(order.engineId ?? 0));
      if (engine === null) return;
      const sequence = window.prompt("Engine sequence to bind", String(order.engineSequence ?? ""));
      if (sequence === null || sequence.trim() === "") return;
      await action(
        "/console/api/ledger/rebind",
        { orderId: order.id, engineId: Number(engine), sequence: Number(sequence) },
        null,
      );
      await searchOrder();
    });
    $("search-confirm-amend").addEventListener("click", async () => {
      const sequence = window.prompt(
        "Engine sequence of the amended resting order",
        String(order.engineSequence ?? ""),
      );
      if (sequence === null || sequence.trim() === "") return;
      await action(
        "/console/api/ledger/reconcile-amend",
        {
          orderId: order.id,
          engineId: order.engineId ?? undefined,
          sequence: Number(sequence),
        },
        null,
      );
      await searchOrder();
    });
    $("search-reject-amend").addEventListener("click", async () => {
      if (!window.confirm("Reject the pending amend and release its reserved hold delta?")) return;
      await action("/console/api/ledger/reject-amend", { orderId: order.id }, null);
      await searchOrder();
    });
    $("search-cancel").addEventListener("click", async () => {
      if (!window.confirm("Release this ledger hold and mark the intent cancelled? This does not cancel an engine order.")) return;
      await action("/console/api/ledger/cancel-intent", { orderId: order.id }, null);
      await searchOrder();
    });
  }

  async function searchOrder() {
    const target = $("search-target").value.trim();
    const sequence = $("search-sequence").value.trim();
    const orderId = $("search-order-id").value.trim();
    const params = new URLSearchParams();
    if (orderId) params.set("order_id", orderId);
    if (target) params.set("target", target);
    if (sequence) params.set("sequence", sequence);
    if (!params.toString()) {
      renderSearchResult(null);
      return;
    }
    try {
      const result = await fetchJSON(`/console/api/ledger/order?${params.toString()}`);
      renderSearchResult(result);
    } catch (error) {
      const card = $("search-result");
      card.hidden = false;
      card.innerHTML = `<div class="bad">${esc(error.message)}</div>`;
    }
  }

  $("refresh-button").addEventListener("click", refresh);
  $("show-internal-accounts").addEventListener("change", renderLedger);
  $("auto-refresh").addEventListener("change", schedule);
  $("order-search-form").addEventListener("submit", (event) => {
    event.preventDefault();
    searchOrder();
  });
  $("search-clear").addEventListener("click", () => {
    $("search-target").value = "";
    $("search-sequence").value = "";
    $("search-order-id").value = "";
    $("search-result").hidden = true;
  });

  $("action-transfer").addEventListener("click", () => {
    const target = Number($("action-transfer-target").value);
    if (!Number.isFinite(target) || target <= 0) return;
    action("/console/api/actions/transfer-leader", { target }, $("action-transfer-result"));
  });
  $("action-snapshot").addEventListener("click", () => {
    action("/console/api/actions/snapshot", {}, $("action-snapshot-result"));
  });
  $("action-purge").addEventListener("click", () => {
    const raw = $("action-purge-upto").value.trim();
    action(
      "/console/api/actions/purge-log",
      raw ? { upto: Number(raw) } : {},
      $("action-purge-result"),
    );
  });
  $("action-prune-quarantine").addEventListener("click", () => {
    const maxOrders = Number($("action-prune-max").value) || 1024;
    if (
      !window.confirm(
        "Confirm the engine has no order for these unbound quarantined submits. This releases their ledger holds; bound cancel/amend records are left alone.",
      )
    ) {
      return;
    }
    action(
      "/console/api/ledger/prune-quarantined",
      { engineAbsent: true, maxOrders },
      $("action-prune-result"),
    );
  });
  $("action-target-close").addEventListener("click", () => {
    const target = Number($("action-target-id").value);
    if (!Number.isFinite(target) || target <= 0) return;
    const reason = window.prompt("Reason for close-only", "cursor expired") || "operator close-only";
    action(
      "/console/api/ledger/target-status",
      { target, closeOnly: true, reason },
      $("action-target-result"),
    );
  });
  $("action-target-open").addEventListener("click", () => {
    const target = Number($("action-target-id").value);
    if (!Number.isFinite(target) || target <= 0) return;
    if (!window.confirm("Reopen this target? The cursor and engine book must already be reconciled.")) return;
    action(
      "/console/api/ledger/target-status",
      { target, closeOnly: false },
      $("action-target-result"),
    );
  });

  document.addEventListener("visibilitychange", schedule);
  refresh();
  schedule();
})();
