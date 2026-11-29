// Mux Mobile PWA — Fleet-first Tailnet mobile workspace controller.
(function () {
  "use strict";

  const TOKEN_KEY = "mux_web_token";
  const FONT_KEY = "mux_web_font_size";
  const NOTIFY_KEY = "mux_web_notify";

  // Exact 5x7 dot-matrix glyphs from apps/mux/src/chrome.rs
  const GLYPHS = {
    m: [0x00, 0x00, 0x1a, 0x15, 0x15, 0x15, 0x15],
    u: [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0d],
    x: [0x00, 0x00, 0x11, 0x0a, 0x04, 0x0a, 0x11],
  };

  function drawDotMatrix(canvas, text, pitch) {
    if (!canvas) {
      return;
    }
    const cols = [];
    for (let i = 0; i < text.length; i++) {
      const ch = text[i].toLowerCase();
      const rows = GLYPHS[ch];
      if (!rows) {
        continue;
      }
      if (i > 0) {
        cols.push([false, false, false, false, false, false, false]);
      }
      for (let c = 0; c < 5; c++) {
        const bit = 1 << (4 - c);
        cols.push(rows.map((r) => (r & bit) !== 0));
      }
    }
    const panelRows = 9;
    const width = Math.ceil(cols.length * pitch);
    const height = Math.ceil(panelRows * pitch);
    const dpr = Math.min(window.devicePixelRatio || 1, 3);
    canvas.width = width * dpr;
    canvas.height = height * dpr;
    canvas.style.width = `${width}px`;
    canvas.style.height = `${height}px`;

    const ctx = canvas.getContext("2d");
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, width, height);
    const radius = pitch * 0.4;
    for (let x = 0; x < cols.length; x++) {
      for (let y = 0; y < panelRows; y++) {
        const lit = y >= 1 && y <= 7 && cols[x][y - 1];
        if (!lit && pitch < 4) {
          continue;
        }
        ctx.beginPath();
        ctx.arc(pitch * (x + 0.5), pitch * (y + 0.5), radius, 0, Math.PI * 2);
        ctx.fillStyle = lit ? "#f29a6b" : "rgba(242, 154, 107, 0.08)";
        ctx.fill();
      }
    }
  }

  function bytesToBase64(bytes) {
    let bin = "";
    for (let i = 0; i < bytes.length; i++) {
      bin += String.fromCharCode(bytes[i]);
    }
    return btoa(bin);
  }

  function strToBase64(str) {
    return bytesToBase64(new TextEncoder().encode(str));
  }

  function base64ToBytes(b64) {
    if (!b64) {
      return new Uint8Array(0);
    }
    const bin = atob(b64);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) {
      out[i] = bin.charCodeAt(i);
    }
    return out;
  }

  function formatAgo(ms) {
    const diff = Math.max(0, Math.floor((Date.now() - ms) / 1000));
    if (diff < 10) {
      return "just now";
    }
    if (diff < 60) {
      return `${diff}s ago`;
    }
    const mins = Math.floor(diff / 60);
    if (mins < 60) {
      return `${mins}m ago`;
    }
    const hrs = Math.floor(mins / 60);
    return `${hrs}h ago`;
  }

  function stateLabel(state) {
    switch (state) {
      case "blocked":
        return "waiting on you";
      case "error":
        return "failed";
      case "working":
        return "working";
      case "done":
        return "done";
      case "idle":
        return "idle";
      case "ended":
        return "ended";
      default:
        return "running";
    }
  }

  function stateRank(state) {
    const map = {
      blocked: 0,
      error: 1,
      done: 2,
      working: 3,
      unknown: 4,
      idle: 5,
      ended: 6,
    };
    return map[state] !== undefined ? map[state] : 9;
  }

  function wantsUser(state) {
    return state === "blocked" || state === "error";
  }

  function safeHttpUrl(raw) {
    if (!raw || typeof raw !== "string") {
      return null;
    }
    try {
      const parsed = new URL(raw);
      if (parsed.protocol === "http:" || parsed.protocol === "https:") {
        return parsed.href;
      }
    } catch (_) {}
    return null;
  }

  const state = {
    token: "",
    authRequired: false,
    hostInfo: null,
    activeView: "fleet",
    fleetFilter: "all",
    fleet: [],
    expandedPanes: new Set(),
    sessions: [],
    hosts: [],
    ports: [],
    activePaneId: null,
    notifyEnabled: localStorage.getItem(NOTIFY_KEY) === "1",
    ws: null,
    wsConnected: false,
    wsRetryMs: 500,
    wsTimer: null,
    pingTimer: null,
    toastTimer: null,
    terminal: null,
  };

  const dom = {
    authGate: document.getElementById("auth-gate"),
    authForm: document.getElementById("auth-form"),
    authInput: document.getElementById("auth-token-input"),
    authReveal: document.getElementById("auth-reveal-btn"),
    authError: document.getElementById("auth-error"),
    appShell: document.getElementById("app-shell"),
    hostPill: document.getElementById("host-pill"),
    connPill: document.getElementById("conn-pill"),
    connText: document.getElementById("conn-text"),
    notifyBtn: document.getElementById("notify-btn"),
    logoutBtn: document.getElementById("logout-btn"),
    fleetWaitingChip: document.getElementById("fleet-waiting-chip"),
    fleetTotalLabel: document.getElementById("fleet-total-label"),
    fleetList: document.getElementById("fleet-list"),
    hostsList: document.getElementById("hosts-list"),
    sessionsList: document.getElementById("sessions-list"),
    newSessionToggle: document.getElementById("new-session-toggle"),
    newSessionForm: document.getElementById("new-session-form"),
    newSessionName: document.getElementById("new-session-name"),
    newSessionCwd: document.getElementById("new-session-cwd"),
    newSessionCancel: document.getElementById("new-session-cancel"),
    termPaneSelect: document.getElementById("term-pane-select"),
    termDims: document.getElementById("term-dims"),
    termStage: document.getElementById("term-stage"),
    termCanvas: document.getElementById("term-canvas"),
    termInput: document.getElementById("term-input"),
    termJumpBottom: document.getElementById("term-jump-bottom"),
    termAccessory: document.getElementById("term-accessory"),
    accCtrlBtn: document.getElementById("acc-ctrl-btn"),
    fontDecBtn: document.getElementById("font-dec-btn"),
    fontIncBtn: document.getElementById("font-inc-btn"),
    portsList: document.getElementById("ports-list"),
    navWaitingBadge: document.getElementById("nav-waiting-badge"),
    toast: document.getElementById("toast"),
  };

  function showToast(message) {
    dom.toast.textContent = message;
    dom.toast.classList.remove("hidden");
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(() => {
      dom.toast.classList.add("hidden");
    }, 2400);
  }

  function setConnStatus(mode, text) {
    dom.connPill.className = `conn-pill conn-${mode}`;
    dom.connText.textContent = text;
  }

  function extractHandoffToken() {
    let found = null;
    if (window.location.hash && window.location.hash.includes("token=")) {
      const hashParams = new URLSearchParams(window.location.hash.slice(1));
      found = hashParams.get("token");
    }
    if (!found && window.location.search && window.location.search.includes("token=")) {
      const searchParams = new URLSearchParams(window.location.search);
      found = searchParams.get("token");
    }
    if (found) {
      localStorage.setItem(TOKEN_KEY, found);
      // Immediately strip token from address bar & history.
      if (window.history && window.history.replaceState) {
        window.history.replaceState(null, "", window.location.pathname);
      }
    }
    return localStorage.getItem(TOKEN_KEY) || "";
  }

  async function apiFetch(path, options) {
    const opts = Object.assign({}, options);
    const headers = Object.assign({ Accept: "application/json" }, opts.headers || {});
    if (state.token) {
      headers.Authorization = `Bearer ${state.token}`;
    }
    if (opts.body && !headers["Content-Type"]) {
      headers["Content-Type"] = "application/json";
    }
    opts.headers = headers;

    const res = await fetch(path, opts);
    if (res.status === 401) {
      handleUnauthorized("Session expired or invalid token.");
      throw new Error("unauthorized");
    }
    if (!res.ok) {
      let msg = `HTTP ${res.status}`;
      try {
        const body = await res.json();
        if (body && body.error) {
          msg = body.error;
        }
      } catch (_) {}
      throw new Error(msg);
    }
    return res.json();
  }

  function showAuthGate(errorMsg) {
    closeWebSocket();
    dom.appShell.classList.add("hidden");
    dom.authGate.classList.remove("hidden");
    if (errorMsg) {
      dom.authError.textContent = errorMsg;
      dom.authError.classList.remove("hidden");
    } else {
      dom.authError.classList.add("hidden");
    }
    dom.authInput.focus();
  }

  function handleUnauthorized(msg) {
    localStorage.removeItem(TOKEN_KEY);
    state.token = "";
    showAuthGate(msg || "Bearer token required.");
  }

  function showAppShell() {
    dom.authGate.classList.add("hidden");
    dom.appShell.classList.remove("hidden");
    dom.logoutBtn.classList.toggle("hidden", !state.authRequired);
    initTerminal();
  }

  function switchView(viewName) {
    state.activeView = viewName;
    document.querySelectorAll(".view").forEach((el) => {
      el.classList.toggle("active", el.id === `view-${viewName}`);
    });
    document.querySelectorAll(".nav-btn").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.view === viewName);
    });
    if (viewName === "terminal" && state.terminal) {
      requestAnimationFrame(() => {
        state.terminal.fit(true);
        if (!state.activePaneId) {
          const firstPane = findFirstPaneId();
          if (firstPane) {
            openPane(firstPane, false);
          }
        }
      });
    }
  }

  function findFirstPaneId() {
    for (const s of state.sessions) {
      for (const t of s.tabs || []) {
        if (t.panes && t.panes.length > 0) {
          return t.panes[0].id;
        }
      }
    }
    return null;
  }

  // ---- Rendering: Fleet ----
  function sortFleet(list) {
    return list.slice().sort((a, b) => {
      const d = stateRank(a.state) - stateRank(b.state);
      if (d !== 0) {
        return d;
      }
      return (b.since_ms || 0) - (a.since_ms || 0);
    });
  }

  function renderFleet() {
    const sorted = sortFleet(state.fleet);
    const waitingCount = sorted.filter((a) => wantsUser(a.state)).length;

    dom.fleetWaitingChip.textContent = `${waitingCount} waiting`;
    dom.fleetWaitingChip.classList.toggle("hidden", waitingCount === 0);
    dom.fleetTotalLabel.textContent = `${sorted.length} agent${sorted.length === 1 ? "" : "s"}`;
    dom.navWaitingBadge.textContent = String(waitingCount);
    dom.navWaitingBadge.classList.toggle("hidden", waitingCount === 0);

    const filtered = sorted.filter((a) => {
      if (state.fleetFilter === "waiting") {
        return wantsUser(a.state);
      }
      if (state.fleetFilter === "working") {
        return a.state === "working";
      }
      if (state.fleetFilter === "done") {
        return a.state === "done" || a.state === "idle" || a.state === "ended";
      }
      return true;
    });

    dom.fleetList.innerHTML = "";
    if (filtered.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-slab";
      empty.textContent =
        state.fleetFilter === "all"
          ? "No coding agents running yet. Start one in a session pane to monitor it here."
          : `No ${state.fleetFilter} agents right now.`;
      dom.fleetList.appendChild(empty);
      return;
    }

    for (const agent of filtered) {
      const isExpanded = state.expandedPanes.has(agent.pane_id);
      const isWaiting = wantsUser(agent.state);

      const card = document.createElement("article");
      card.className = `slab-card state-${agent.state}`;

      const head = document.createElement("div");
      head.className = "card-head";
      head.style.cursor = "pointer";
      head.addEventListener("click", () => {
        if (state.expandedPanes.has(agent.pane_id)) {
          state.expandedPanes.delete(agent.pane_id);
        } else {
          state.expandedPanes.add(agent.pane_id);
        }
        renderFleet();
      });

      const left = document.createElement("div");
      left.className = "card-meta-left";

      const hostBadge = document.createElement("span");
      hostBadge.className = "badge badge-host";
      hostBadge.textContent = agent.host_name || "local";
      left.appendChild(hostBadge);

      const projBadge = document.createElement("span");
      projBadge.className = "badge badge-project";
      projBadge.textContent = agent.project;
      left.appendChild(projBadge);

      const kindBadge = document.createElement("span");
      kindBadge.className = "badge";
      kindBadge.textContent = agent.kind_label || agent.kind;
      left.appendChild(kindBadge);

      const pill = document.createElement("span");
      pill.className = `status-pill status-${agent.state}`;
      pill.textContent = stateLabel(agent.state);

      head.appendChild(left);
      head.appendChild(pill);
      card.appendChild(head);

      const headlineText =
        (isWaiting ? agent.message : agent.state === "working" ? agent.activity || agent.message : agent.message || agent.task) ||
        agent.task ||
        agent.cwd;
      const headline = document.createElement("div");
      headline.className = "card-headline";
      headline.textContent = headlineText;
      headline.style.cursor = "pointer";
      headline.addEventListener("click", () => {
        if (state.expandedPanes.has(agent.pane_id)) {
          state.expandedPanes.delete(agent.pane_id);
        } else {
          state.expandedPanes.add(agent.pane_id);
        }
        renderFleet();
      });
      card.appendChild(headline);

      const sub = document.createElement("div");
      sub.className = "card-sub";
      const subLeft = document.createElement("span");
      subLeft.textContent = `${agent.session_name} · ${agent.cwd}`;
      const subRight = document.createElement("span");
      subRight.textContent = `${formatAgo(agent.since_ms)} · ${isExpanded ? "hide" : "expand"}`;
      sub.appendChild(subLeft);
      sub.appendChild(subRight);
      card.appendChild(sub);

      if (agent.tail && agent.tail.length > 0) {
        const tailBox = document.createElement("pre");
        tailBox.className = "tail-box";
        const visibleLines = isExpanded ? agent.tail : agent.tail.slice(-3);
        tailBox.textContent = visibleLines.join("\n");
        card.appendChild(tailBox);
      }

      if (isWaiting || isExpanded) {
        const actions = document.createElement("div");
        actions.className = "card-actions";

        if (isWaiting || isExpanded) {
          const approveBtn = document.createElement("button");
          approveBtn.type = "button";
          approveBtn.className = "act-btn act-approve";
          approveBtn.textContent = "Approve (y)";
          approveBtn.addEventListener("click", () => approveAgent(agent.pane_id, true));
          actions.appendChild(approveBtn);

          const denyBtn = document.createElement("button");
          denyBtn.type = "button";
          denyBtn.className = "act-btn act-deny";
          denyBtn.textContent = "Deny (n)";
          denyBtn.addEventListener("click", () => approveAgent(agent.pane_id, false));
          actions.appendChild(denyBtn);
        }

        const openBtn = document.createElement("button");
        openBtn.type = "button";
        openBtn.className = "act-btn act-open";
        openBtn.textContent = "Open Pane";
        openBtn.addEventListener("click", () => openPane(agent.pane_id, true));
        actions.appendChild(openBtn);

        card.appendChild(actions);
      }

      if (isExpanded) {
        const form = document.createElement("form");
        form.className = "prompt-bar";
        const inp = document.createElement("input");
        inp.type = "text";
        inp.placeholder = `Send prompt to ${agent.kind_label || agent.kind}…`;
        inp.autocomplete = "off";
        const btn = document.createElement("button");
        btn.type = "submit";
        btn.textContent = "Send";
        form.appendChild(inp);
        form.appendChild(btn);
        form.addEventListener("submit", async (ev) => {
          ev.preventDefault();
          const text = inp.value.trim();
          if (!text) {
            return;
          }
          inp.disabled = true;
          try {
            await apiFetch(`/api/v1/fleet/${encodeURIComponent(agent.pane_id)}/prompt`, {
              method: "POST",
              body: JSON.stringify({ text, submit: true }),
            });
            inp.value = "";
            showToast("Prompt sent");
            await refreshFleet();
          } catch (err) {
            showToast(`Failed: ${err.message}`);
          } finally {
            inp.disabled = false;
          }
        });
        card.appendChild(form);
      }

      dom.fleetList.appendChild(card);
    }
  }

  async function approveAgent(paneId, approved) {
    try {
      await apiFetch(`/api/v1/fleet/${encodeURIComponent(paneId)}/approve`, {
        method: "POST",
        body: JSON.stringify({ approved }),
      });
      showToast(approved ? "Approved (y)" : "Denied (n)");
      await refreshFleet();
    } catch (err) {
      showToast(`Action failed: ${err.message}`);
    }
  }

  // ---- Rendering: Hosts & Sessions ----
  function renderHosts() {
    dom.hostsList.innerHTML = "";
    if (!state.hosts || state.hosts.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted-label";
      empty.textContent = "No Tailnet peers discovered.";
      dom.hostsList.appendChild(empty);
      return;
    }
    for (const host of state.hosts) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `peer-card${host.is_self ? " is-self" : ""}${host.online ? "" : " offline"}`;

      const top = document.createElement("div");
      top.className = "peer-top";
      const name = document.createElement("span");
      name.className = "peer-name";
      name.textContent = host.name + (host.is_self ? " (this)" : "");
      const dot = document.createElement("span");
      dot.className = `peer-dot${host.online ? " online" : ""}`;
      top.appendChild(name);
      top.appendChild(dot);

      const meta = document.createElement("div");
      meta.className = "peer-meta";
      const parts = [host.os || "peer", `${host.sessions_count} sess`];
      meta.textContent = parts.join(" · ");

      btn.appendChild(top);
      btn.appendChild(meta);

      if (host.waiting_agents > 0) {
        const w = document.createElement("div");
        w.className = "peer-meta peer-waiting";
        w.textContent = `${host.waiting_agents} waiting`;
        btn.appendChild(w);
      }

      btn.addEventListener("click", () => {
        if (host.is_self) {
          showToast(`Connected to ${host.name}`);
        } else if (host.online && host.pwa_url) {
          const safeUrl = safeHttpUrl(host.pwa_url);
          if (safeUrl) {
            window.open(safeUrl, "_blank", "noopener");
          } else {
            showToast(`Unsupported URL for ${host.name}`);
          }
        } else {
          showToast(`${host.name} is offline`);
        }
      });

      dom.hostsList.appendChild(btn);
    }
  }

  function renderSessions() {
    dom.sessionsList.innerHTML = "";
    renderPaneSelect();

    if (!state.sessions || state.sessions.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-slab";
      empty.textContent = "No active sessions. Tap + new session above to start one.";
      dom.sessionsList.appendChild(empty);
      return;
    }

    for (const session of state.sessions) {
      const card = document.createElement("article");
      card.className = "slab-card";

      const head = document.createElement("div");
      head.className = "session-head";

      const name = document.createElement("span");
      name.className = "session-name";
      name.textContent = session.name;

      const actions = document.createElement("div");
      actions.style.display = "flex";
      actions.style.gap = "6px";

      const newTabBtn = document.createElement("button");
      newTabBtn.type = "button";
      newTabBtn.className = "btn-mini";
      newTabBtn.textContent = "+ tab";
      newTabBtn.addEventListener("click", () => {
        sendWs({
          type: "workspace_action",
          session_id: session.id,
          action: { kind: "new_tab", title: null },
        });
        showToast("Opened new tab");
      });
      actions.appendChild(newTabBtn);

      head.appendChild(name);
      head.appendChild(actions);
      card.appendChild(head);

      for (const tab of session.tabs || []) {
        const tabGroup = document.createElement("div");
        tabGroup.className = "tab-group";

        const tabHead = document.createElement("div");
        tabHead.className = "tab-head";

        const chip = document.createElement("span");
        chip.className = "tab-chip";
        const dot = document.createElement("span");
        dot.className = `ink-dot ink-${tab.ink || "peach"}`;
        const title = document.createElement("span");
        title.textContent = tab.title;
        chip.appendChild(dot);
        chip.appendChild(title);

        tabHead.appendChild(chip);

        if (tab.panes && tab.panes.length > 0) {
          const splitBtn = document.createElement("button");
          splitBtn.type = "button";
          splitBtn.className = "btn-mini";
          splitBtn.textContent = "+ split";
          const targetPane = tab.panes[tab.panes.length - 1].id;
          splitBtn.addEventListener("click", () => {
            sendWs({
              type: "workspace_action",
              session_id: session.id,
              action: { kind: "split_right", pane_id: targetPane },
            });
            showToast("Split pane created");
          });
          tabHead.appendChild(splitBtn);
        }

        tabGroup.appendChild(tabHead);

        for (const pane of tab.panes || []) {
          const row = document.createElement("button");
          row.type = "button";
          row.className = "pane-row";

          const main = document.createElement("div");
          main.className = "pane-row-main";
          const pt = document.createElement("div");
          pt.className = "pane-title";
          pt.textContent = pane.title || pane.id;
          const pc = document.createElement("div");
          pc.className = "pane-cwd";
          pc.textContent = `${pane.cwd} · ${pane.cols}×${pane.rows}`;
          main.appendChild(pt);
          main.appendChild(pc);

          row.appendChild(main);

          if (pane.agent_state) {
            const st = document.createElement("span");
            st.className = `status-pill status-${pane.agent_state}`;
            st.textContent = stateLabel(pane.agent_state);
            row.appendChild(st);
          }

          row.addEventListener("click", () => openPane(pane.id, true));
          tabGroup.appendChild(row);
        }

        card.appendChild(tabGroup);
      }

      dom.sessionsList.appendChild(card);
    }
  }

  function renderPaneSelect() {
    dom.termPaneSelect.innerHTML = "";
    for (const s of state.sessions) {
      for (const t of s.tabs || []) {
        for (const p of t.panes || []) {
          const opt = document.createElement("option");
          opt.value = p.id;
          opt.textContent = `${s.name} / ${p.title || p.id}`;
          if (p.id === state.activePaneId) {
            opt.selected = true;
          }
          dom.termPaneSelect.appendChild(opt);
        }
      }
    }
  }

  // ---- Rendering: Ports ----
  function resolvePortUrl(item) {
    const raw = item.url || "";
    const isWildcard =
      item.bind_addr === "0.0.0.0" ||
      item.bind_addr === "::" ||
      item.bind_addr === "*" ||
      item.bind_addr === "";
    if (isWildcard && window.location && window.location.hostname) {
      const host =
        window.location.hostname.includes(":") && !window.location.hostname.startsWith("[")
          ? `[${window.location.hostname}]`
          : window.location.hostname;
      return `http://${host}:${item.port}`;
    }
    return raw;
  }

  function renderPorts() {
    dom.portsList.innerHTML = "";
    if (!state.ports || state.ports.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-slab";
      empty.textContent = "No listening TCP ports detected on this host.";
      dom.portsList.appendChild(empty);
      return;
    }

    for (const item of state.ports) {
      const portUrl = resolvePortUrl(item);
      const card = document.createElement("article");
      card.className = "slab-card port-row";

      const info = document.createElement("div");
      const num = document.createElement("div");
      num.className = "port-num";
      num.textContent = `:${item.port}`;

      const meta = document.createElement("div");
      meta.className = "port-meta";
      const proc = item.process_name || "tcp";
      const pidStr = item.pid ? ` · pid ${item.pid}` : "";
      meta.textContent = `${proc} · ${item.bind_addr}${pidStr}`;

      info.appendChild(num);
      info.appendChild(meta);

      const actions = document.createElement("div");
      actions.className = "port-actions";

      if (item.pane_id) {
        const paneBtn = document.createElement("button");
        paneBtn.type = "button";
        paneBtn.className = "btn-mini";
        paneBtn.textContent = "pane";
        paneBtn.addEventListener("click", () => openPane(item.pane_id, true));
        actions.appendChild(paneBtn);
      }

      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "btn-mini";
      copyBtn.textContent = "copy";
      copyBtn.addEventListener("click", async () => {
        try {
          if (navigator.clipboard && navigator.clipboard.writeText) {
            await navigator.clipboard.writeText(portUrl);
            showToast(`Copied ${portUrl}`);
          } else {
            showToast(portUrl);
          }
        } catch (_) {
          showToast(portUrl);
        }
      });
      actions.appendChild(copyBtn);

      const safePortUrl = safeHttpUrl(portUrl);
      if (safePortUrl) {
        const openLink = document.createElement("a");
        openLink.className = "btn-mini accent";
        openLink.href = safePortUrl;
        openLink.target = "_blank";
        openLink.rel = "noopener noreferrer";
        openLink.style.textDecoration = "none";
        openLink.style.display = "inline-flex";
        openLink.style.alignItems = "center";
        openLink.textContent = "open";
        actions.appendChild(openLink);
      }

      card.appendChild(info);
      card.appendChild(actions);
      dom.portsList.appendChild(card);
    }
  }

  // ---- Terminal & Accessory Bar ----
  function initTerminal() {
    if (state.terminal) {
      return;
    }
    const savedSize = Number(localStorage.getItem(FONT_KEY)) || 13;
    state.terminal = new window.MuxTerminal({
      stage: dom.termStage,
      canvas: dom.termCanvas,
      input: dom.termInput,
      jumpBtn: dom.termJumpBottom,
      fontSize: savedSize,
      onData: (text) => {
        if (!state.activePaneId) {
          return;
        }
        sendWs({
          type: "input",
          pane_id: state.activePaneId,
          data_b64: strToBase64(text),
        });
      },
      onResize: (cols, rows) => {
        dom.termDims.textContent = `${cols}×${rows}`;
        if (state.activePaneId) {
          sendWs({
            type: "resize",
            pane_id: state.activePaneId,
            cols,
            rows,
          });
        }
      },
      onCtrlChange: (armed) => {
        dom.accCtrlBtn.classList.toggle("armed", armed);
        dom.accCtrlBtn.setAttribute("aria-pressed", armed ? "true" : "false");
      },
    });
    dom.termDims.textContent = `${state.terminal.cols}×${state.terminal.rows}`;
  }

  function openPane(paneId, navigate) {
    state.activePaneId = paneId;
    renderPaneSelect();
    if (navigate) {
      switchView("terminal");
    }
    if (state.terminal) {
      state.terminal.reset();
    }
    sendWs({ type: "attach_pane", pane_id: paneId });
  }

  // ---- Notifications ----
  function updateNotifyButton() {
    dom.notifyBtn.classList.toggle("active", state.notifyEnabled);
    dom.notifyBtn.setAttribute("aria-pressed", state.notifyEnabled ? "true" : "false");
  }

  function maybeNotifyWaiting(prevAgent, nextAgent) {
    if (!state.notifyEnabled || typeof Notification === "undefined") {
      return;
    }
    if (Notification.permission !== "granted") {
      return;
    }
    const wasWaiting = prevAgent && wantsUser(prevAgent.state);
    if (!wasWaiting && wantsUser(nextAgent.state)) {
      const title = `${nextAgent.kind_label || nextAgent.kind} waiting · ${nextAgent.project}`;
      const body = nextAgent.message || nextAgent.activity || "Agent needs your attention";
      try {
        const n = new Notification(title, { body, icon: "/icon-192.png", tag: nextAgent.pane_id });
        n.onclick = () => {
          window.focus();
          openPane(nextAgent.pane_id, true);
        };
      } catch (_) {}
    }
  }

  // ---- WebSocket Manager with Exponential Backoff ----
  function sendWs(obj) {
    if (state.ws && state.ws.readyState === WebSocket.OPEN) {
      state.ws.send(JSON.stringify(obj));
    }
  }

  function closeWebSocket() {
    clearTimeout(state.wsTimer);
    clearInterval(state.pingTimer);
    state.wsConnected = false;
    if (state.ws) {
      const sock = state.ws;
      state.ws = null;
      try {
        sock.close(1000, "client close");
      } catch (_) {}
    }
  }

  function connectWebSocket() {
    closeWebSocket();
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const wsUrl = `${proto}//${window.location.host}/api/v1/ws`;
    setConnStatus("connecting", "connecting…");

    const ws = new WebSocket(wsUrl);
    state.ws = ws;

    ws.addEventListener("open", () => {
      state.wsRetryMs = 500;
      clearInterval(state.pingTimer);
      state.pingTimer = setInterval(() => {
        sendWs({ type: "ping", ts: Date.now() });
      }, 25000);
    });

    ws.addEventListener("message", (ev) => {
      let msg;
      try {
        msg = JSON.parse(ev.data);
      } catch (_) {
        return;
      }
      handleWsMessage(msg);
    });

    ws.addEventListener("close", () => {
      clearInterval(state.pingTimer);
      state.wsConnected = false;
      if (state.ws !== ws) {
        return;
      }
      state.ws = null;
      scheduleReconnect();
    });

    ws.addEventListener("error", () => {
      // Close handler schedules backoff reconnect.
    });
  }

  function scheduleReconnect() {
    if (!dom.authGate.classList.contains("hidden")) {
      return;
    }
    setConnStatus("reconnecting", "reconnecting…");
    const jitter = Math.floor(Math.random() * 250);
    const delay = state.wsRetryMs + jitter;
    state.wsRetryMs = Math.min(15000, state.wsRetryMs * 2);
    clearTimeout(state.wsTimer);
    state.wsTimer = setTimeout(connectWebSocket, delay);
  }

  function handleWsMessage(msg) {
    switch (msg.type) {
      case "hello":
        if (msg.host) {
          state.hostInfo = msg.host;
          dom.hostPill.textContent = (msg.host.hostname || msg.host.host_id).split(".")[0];
        }
        if (msg.authenticated) {
          state.wsConnected = true;
          setConnStatus("live", "live");
          sendWs({ type: "subscribe_fleet" });
          if (state.activePaneId) {
            sendWs({ type: "attach_pane", pane_id: state.activePaneId });
          }
        } else if (state.token) {
          sendWs({ type: "auth", token: state.token });
        } else {
          showAuthGate("Authentication required.");
        }
        break;

      case "sessions":
        state.sessions = msg.sessions || [];
        renderSessions();
        break;

      case "attached":
        if (state.terminal && msg.panes && msg.panes.length > 0) {
          const target =
            msg.panes.find((p) => p.pane.id === state.activePaneId) || msg.panes[0];
          state.activePaneId = target.pane.id;
          renderPaneSelect();
          state.terminal.reset();
          if (target.replay_b64) {
            state.terminal.writeBytes(base64ToBytes(target.replay_b64));
          }
          state.terminal.fit(true);
        }
        break;

      case "pane_output":
        if (state.terminal && msg.pane_id === state.activePaneId && msg.data_b64) {
          state.terminal.writeBytes(base64ToBytes(msg.data_b64));
        }
        break;

      case "pane_exited":
        if (state.terminal && msg.pane_id === state.activePaneId) {
          const code = msg.exit_code !== null && msg.exit_code !== undefined ? msg.exit_code : 0;
          state.terminal.writeText(`\r\n\x1b[2m[pane exited: ${code}]\x1b[0m\r\n`);
        }
        break;

      case "fleet_snapshot":
        state.fleet = msg.agents || [];
        renderFleet();
        break;

      case "fleet_event":
        if (msg.event) {
          if (msg.event.kind === "updated" && msg.event.agent) {
            const incoming = msg.event.agent;
            const idx = state.fleet.findIndex((a) => a.pane_id === incoming.pane_id);
            const prev = idx >= 0 ? state.fleet[idx] : null;
            if (idx >= 0) {
              state.fleet[idx] = incoming;
            } else {
              state.fleet.push(incoming);
            }
            maybeNotifyWaiting(prev, incoming);
            renderFleet();
          } else if (msg.event.kind === "removed") {
            state.fleet = state.fleet.filter((a) => a.pane_id !== msg.event.pane_id);
            renderFleet();
          }
        }
        break;

      case "listening_ports":
        state.ports = msg.ports || [];
        renderPorts();
        break;

      case "error":
        if (msg.code === "unauthorized") {
          handleUnauthorized(msg.message || "Invalid bearer token.");
        } else {
          showToast(msg.message || "Server error");
        }
        break;

      case "pong":
      default:
        break;
    }
  }

  // ---- Data Loading ----
  async function refreshFleet() {
    const data = await apiFetch("/api/v1/fleet");
    state.fleet = data.agents || [];
    renderFleet();
  }

  async function refreshAll() {
    const [info, fleet, sessions, hosts, ports] = await Promise.all([
      apiFetch("/api/v1/info"),
      apiFetch("/api/v1/fleet"),
      apiFetch("/api/v1/sessions"),
      apiFetch("/api/v1/hosts"),
      apiFetch("/api/v1/ports"),
    ]);
    state.hostInfo = info;
    dom.hostPill.textContent = (info.hostname || info.host_id).split(".")[0];
    state.fleet = fleet.agents || [];
    state.sessions = sessions.sessions || [];
    state.hosts = hosts.hosts || [];
    state.ports = ports.ports || [];
    renderFleet();
    renderHosts();
    renderSessions();
    renderPorts();
  }

  // ---- Wire UI Controls ----
  function bindUi() {
    dom.authReveal.addEventListener("click", () => {
      const showing = dom.authInput.type === "text";
      dom.authInput.type = showing ? "password" : "text";
      dom.authReveal.textContent = showing ? "show" : "hide";
    });

    dom.authForm.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const token = dom.authInput.value.trim();
      if (!token) {
        return;
      }
      state.token = token;
      localStorage.setItem(TOKEN_KEY, token);
      dom.authError.classList.add("hidden");
      try {
        await refreshAll();
        dom.authInput.value = "";
        showAppShell();
        connectWebSocket();
      } catch (err) {
        showAuthGate("Invalid bearer token. Please try again.");
      }
    });

    dom.logoutBtn.addEventListener("click", () => {
      handleUnauthorized("");
      showToast("Signed out");
    });

    dom.notifyBtn.addEventListener("click", async () => {
      if (typeof Notification === "undefined") {
        showToast("Notifications not supported in this browser");
        return;
      }
      if (!state.notifyEnabled) {
        const perm =
          Notification.permission === "granted"
            ? "granted"
            : await Notification.requestPermission();
        if (perm === "granted") {
          state.notifyEnabled = true;
          localStorage.setItem(NOTIFY_KEY, "1");
          showToast("Waiting agent alerts enabled");
        } else {
          showToast("Notification permission denied");
        }
      } else {
        state.notifyEnabled = false;
        localStorage.setItem(NOTIFY_KEY, "0");
        showToast("Alerts muted");
      }
      updateNotifyButton();
    });

    document.querySelectorAll(".nav-btn").forEach((btn) => {
      btn.addEventListener("click", () => switchView(btn.dataset.view));
    });

    document.querySelectorAll(".pill[data-filter]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.fleetFilter = btn.dataset.filter;
        document.querySelectorAll(".pill[data-filter]").forEach((b) => {
          b.classList.toggle("active", b === btn);
        });
        renderFleet();
      });
    });

    dom.newSessionToggle.addEventListener("click", () => {
      dom.newSessionForm.classList.toggle("hidden");
      if (!dom.newSessionForm.classList.contains("hidden")) {
        dom.newSessionName.focus();
      }
    });

    dom.newSessionCancel.addEventListener("click", () => {
      dom.newSessionForm.classList.add("hidden");
    });

    dom.newSessionForm.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      try {
        const created = await apiFetch("/api/v1/sessions", {
          method: "POST",
          body: JSON.stringify({
            name: dom.newSessionName.value.trim() || null,
            cwd: dom.newSessionCwd.value.trim() || null,
          }),
        });
        dom.newSessionName.value = "";
        dom.newSessionCwd.value = "";
        dom.newSessionForm.classList.add("hidden");
        showToast(`Created ${created.name}`);
        const data = await apiFetch("/api/v1/sessions");
        state.sessions = data.sessions || [];
        renderSessions();
        if (created.tabs && created.tabs[0] && created.tabs[0].panes[0]) {
          openPane(created.tabs[0].panes[0].id, true);
        }
      } catch (err) {
        showToast(`Error: ${err.message}`);
      }
    });

    document.getElementById("refresh-hosts-btn").addEventListener("click", async () => {
      try {
        const data = await apiFetch("/api/v1/hosts");
        state.hosts = data.hosts || [];
        renderHosts();
        showToast("Peers refreshed");
      } catch (_) {}
    });

    document.getElementById("refresh-ports-btn").addEventListener("click", async () => {
      try {
        const data = await apiFetch("/api/v1/ports");
        state.ports = data.ports || [];
        renderPorts();
        showToast("Ports refreshed");
      } catch (_) {}
    });

    dom.termPaneSelect.addEventListener("change", () => {
      if (dom.termPaneSelect.value) {
        openPane(dom.termPaneSelect.value, false);
      }
    });

    dom.fontDecBtn.addEventListener("click", () => {
      if (!state.terminal) {
        return;
      }
      const next = state.terminal.setFontSize(state.terminal.fontSize - 1);
      localStorage.setItem(FONT_KEY, String(next));
      showToast(`Font ${next}px`);
    });

    dom.fontIncBtn.addEventListener("click", () => {
      if (!state.terminal) {
        return;
      }
      const next = state.terminal.setFontSize(state.terminal.fontSize + 1);
      localStorage.setItem(FONT_KEY, String(next));
      showToast(`Font ${next}px`);
    });

    // Sticky touch accessory bar
    const seqMap = {
      esc: "\x1b",
      tab: "\t",
      up: "\x1b[A",
      down: "\x1b[B",
      left: "\x1b[D",
      right: "\x1b[C",
      "ctrl-c": "\x03",
      "ctrl-p": "\x10",
      enter: "\r",
    };

    dom.termAccessory.addEventListener("click", async (ev) => {
      const btn = ev.target.closest(".acc-key");
      if (!btn || !state.terminal) {
        return;
      }
      const key = btn.dataset.seq;
      if (key === "ctrl") {
        state.terminal.setCtrlLatched(!state.terminal.ctrlLatched);
        state.terminal.focus();
        return;
      }
      if (key === "paste") {
        try {
          if (navigator.clipboard && navigator.clipboard.readText) {
            const text = await navigator.clipboard.readText();
            if (text) {
              state.terminal.emitInput(text.replace(/\r?\n/g, "\r"));
              showToast("Pasted");
            }
          } else {
            showToast("Clipboard API requires HTTPS");
          }
        } catch (_) {
          showToast("Clipboard access blocked");
        }
        state.terminal.focus();
        return;
      }
      if (seqMap[key]) {
        state.terminal.emitInput(seqMap[key]);
        state.terminal.focus();
      }
    });
  }

  // ---- Bootstrap ----
  async function boot() {
    drawDotMatrix(document.getElementById("brand-matrix"), "mux", 3.5);
    drawDotMatrix(document.getElementById("auth-matrix"), "mux", 5.5);
    updateNotifyButton();
    bindUi();

    if ("serviceWorker" in navigator) {
      navigator.serviceWorker.register("/sw.js").catch(() => {});
    }

    state.token = extractHandoffToken();

    try {
      const health = await fetch("/api/v1/health").then((r) => r.json());
      state.authRequired = Boolean(health.auth_required);
    } catch (_) {
      state.authRequired = false;
    }

    if (state.authRequired && !state.token) {
      showAuthGate("");
      return;
    }

    try {
      await refreshAll();
      showAppShell();
      connectWebSocket();
    } catch (err) {
      if (err.message !== "unauthorized") {
        showAppShell();
        connectWebSocket();
      }
    }
  }

  boot();
})();
