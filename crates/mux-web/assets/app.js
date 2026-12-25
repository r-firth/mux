// Mux Mobile PWA — Warm slabs, living dithered grain, and dot-matrix strip.
(function () {
  "use strict";

  const TOKEN_KEY = "mux_web_token";
  const FONT_KEY = "mux_web_font_size_v2";
  const NOTIFY_KEY = "mux_web_notify";
  const FLEET_MODE_KEY = "mux_web_fleet_mode";

  // Exact 5x7 dot-matrix glyphs from apps/mux/src/chrome.rs
  const GLYPHS = {
    a: [0x00, 0x00, 0x0e, 0x01, 0x0f, 0x11, 0x0f],
    b: [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x1e],
    c: [0x00, 0x00, 0x0e, 0x10, 0x10, 0x11, 0x0e],
    d: [0x01, 0x01, 0x0d, 0x13, 0x11, 0x11, 0x0f],
    e: [0x00, 0x00, 0x0e, 0x11, 0x1f, 0x10, 0x0e],
    f: [0x06, 0x09, 0x08, 0x1c, 0x08, 0x08, 0x08],
    g: [0x00, 0x0f, 0x11, 0x11, 0x0f, 0x01, 0x0e],
    h: [0x10, 0x10, 0x16, 0x19, 0x11, 0x11, 0x11],
    i: [0x04, 0x00, 0x0c, 0x04, 0x04, 0x04, 0x0e],
    j: [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0c],
    k: [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
    l: [0x0c, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
    m: [0x00, 0x00, 0x1a, 0x15, 0x15, 0x15, 0x15],
    n: [0x00, 0x00, 0x16, 0x19, 0x11, 0x11, 0x11],
    o: [0x00, 0x00, 0x0e, 0x11, 0x11, 0x11, 0x0e],
    p: [0x00, 0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10],
    q: [0x00, 0x0d, 0x13, 0x11, 0x0f, 0x01, 0x01],
    r: [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
    s: [0x00, 0x00, 0x0f, 0x10, 0x0e, 0x01, 0x1e],
    t: [0x08, 0x08, 0x1c, 0x08, 0x08, 0x09, 0x06],
    u: [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0d],
    v: [0x00, 0x00, 0x11, 0x11, 0x11, 0x0a, 0x04],
    w: [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0a],
    x: [0x00, 0x00, 0x11, 0x0a, 0x04, 0x0a, 0x11],
    y: [0x00, 0x11, 0x11, 0x0f, 0x01, 0x01, 0x0e],
    z: [0x00, 0x00, 0x1f, 0x02, 0x04, 0x08, 0x1f],
    0: [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
    1: [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
    2: [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
    3: [0x1e, 0x01, 0x01, 0x0e, 0x01, 0x01, 0x1e],
    4: [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
    5: [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
    6: [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
    7: [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
    8: [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
    9: [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
    "-": [0x00, 0x00, 0x00, 0x0e, 0x00, 0x00, 0x00],
    "_": [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f],
    ".": [0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x0c],
    "·": [0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00],
    " ": [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
  };

  const VIEW_INK = {
    fleet: "peach",
    terminal: "teal",
    sessions: "gold",
    ports: "rose",
  };

  function drawDotMatrix(canvas, text, pitch, litColor) {
    if (!canvas) {
      return;
    }
    const clean = (text || "mux").trim().toLowerCase().slice(0, 18) || "mux";
    const cols = [];
    for (let i = 0; i < clean.length; i++) {
      const ch = clean[i];
      const rows = GLYPHS[ch] || GLYPHS["-"];
      if (i > 0) {
        cols.push([false, false, false, false, false, false, false]);
      }
      const widthCols = ch === " " ? 2 : 5;
      for (let c = 0; c < widthCols; c++) {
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
    const radius = pitch * 0.38;
    const fillLit = litColor || "#ece8df";
    const fillUnlit = "rgba(236, 232, 223, 0.085)";
    for (let x = 0; x < cols.length; x++) {
      for (let y = 0; y < panelRows; y++) {
        const lit = y >= 1 && y <= 7 && cols[x][y - 1];
        ctx.beginPath();
        ctx.arc(pitch * (x + 0.5), pitch * (y + 0.5), radius, 0, Math.PI * 2);
        ctx.fillStyle = lit ? fillLit : fillUnlit;
        ctx.fill();
      }
    }
  }

  // ---- Living WebGL2 Round-Dot LED Ground (powered by /ground.js) ----
  function initGround() {
    const canvas = document.getElementById("ground-canvas");
    if (canvas && typeof window.MuxGround === "function") {
      state.ground = new window.MuxGround(canvas);
    }
  }

  function setGroundInk(inkName, originEl) {
    if (state.ground) {
      state.ground.setInk(inkName, originEl);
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

  function stateLabel(st) {
    switch (st) {
      case "blocked":
        return "needs you";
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

  function stateWord(st) {
    switch (st) {
      case "blocked":
        return "waiting";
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

  function stateAndAge(agent) {
    const word = stateWord(agent.state);
    if (agent.state === "idle" || !agent.since_ms) {
      return word;
    }
    const diff = Math.max(0, Math.floor((Date.now() - agent.since_ms) / 1000));
    if (diff < 60) {
      return `${word} ${diff}s`;
    }
    const mins = Math.floor(diff / 60);
    if (mins < 60) {
      return `${word} ${mins}m`;
    }
    const hrs = Math.floor(mins / 60);
    return `${word} ${hrs}h`;
  }

  function shortAgentName(agent) {
    const kind = (agent.kind || "").toLowerCase();
    if (kind) {
      return kind;
    }
    return (agent.kind_label || "agent").toLowerCase();
  }

  function fleetHeadline(agent) {
    const isWaiting = wantsUser(agent.state);
    if (isWaiting) {
      if (agent.message) {
        return agent.message;
      }
      if (agent.need === "permission") {
        return "asks to be allowed something";
      }
      if (agent.need === "question") {
        return "has a question";
      }
      if (agent.need === "auth") {
        return "needs you to sign in";
      }
      return agent.activity || agent.task || "waiting on you";
    }
    if (agent.state === "working") {
      return agent.activity || agent.message || agent.task || agent.cwd || "";
    }
    return agent.message || agent.task || agent.activity || agent.cwd || "";
  }

  function isRemoteAgent(agent) {
    if (!state.hostInfo || !agent.host_id || !state.hostInfo.host_id) {
      return false;
    }
    return agent.host_id !== state.hostInfo.host_id;
  }

  function stateRank(st) {
    const map = {
      blocked: 0,
      error: 1,
      done: 2,
      working: 3,
      unknown: 4,
      idle: 5,
      ended: 6,
    };
    return map[st] !== undefined ? map[st] : 9;
  }

  function wantsUser(st) {
    return st === "blocked" || st === "error";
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

  function shortHostLabel(raw) {
    const clean = (raw || "mux").trim();
    if (!clean) {
      return "mux";
    }
    return clean.split(".")[0].toLowerCase();
  }

  const state = {
    token: "",
    authRequired: false,
    hostInfo: null,
    activeView: "fleet",
    fleetFilter: "all",
    fleetMode: localStorage.getItem(FLEET_MODE_KEY) === "wall" ? "wall" : "roster",
    fleet: [],
    sessions: [],
    hosts: [],
    ports: [],
    activePaneId: null,
    openedFromFleet: false,
    wallReplays: new Map(),
    wallRefreshTimer: null,
    wallResizeTimer: null,
    wallRenderSeq: 0,
    notifyEnabled: localStorage.getItem(NOTIFY_KEY) === "1",
    ws: null,
    wsConnected: false,
    wsRetryMs: 500,
    wsTimer: null,
    pingTimer: null,
    toastTimer: null,
    terminal: null,
    ground: null,
  };

  const dom = {
    authGate: document.getElementById("auth-gate"),
    authForm: document.getElementById("auth-form"),
    authInput: document.getElementById("auth-token-input"),
    authReveal: document.getElementById("auth-reveal-btn"),
    authError: document.getElementById("auth-error"),
    appShell: document.getElementById("app-shell"),
    brandMatrix: document.getElementById("brand-matrix"),
    hostPill: document.getElementById("host-pill"),
    connPill: document.getElementById("conn-pill"),
    connText: document.getElementById("conn-text"),
    notifyBtn: document.getElementById("notify-btn"),
    logoutBtn: document.getElementById("logout-btn"),
    viewFleet: document.getElementById("view-fleet"),
    fleetWaitingChip: document.getElementById("fleet-waiting-chip"),
    fleetTotalLabel: document.getElementById("fleet-total-label"),
    fleetFootHint: document.getElementById("fleet-foot-hint"),
    fleetList: document.getElementById("fleet-list"),
    fleetWall: document.getElementById("fleet-wall"),
    hostsList: document.getElementById("hosts-list"),
    sessionsList: document.getElementById("sessions-list"),
    newSessionToggle: document.getElementById("new-session-toggle"),
    newSessionForm: document.getElementById("new-session-form"),
    newSessionName: document.getElementById("new-session-name"),
    newSessionCwd: document.getElementById("new-session-cwd"),
    newSessionCancel: document.getElementById("new-session-cancel"),
    termBackBtn: document.getElementById("term-back-btn"),
    termPaneDot: document.getElementById("term-pane-dot"),
    termPaneSelect: document.getElementById("term-pane-select"),
    termDims: document.getElementById("term-dims"),
    termStage: document.getElementById("term-stage"),
    termCanvas: document.getElementById("term-canvas"),
    termInput: document.getElementById("term-input"),
    termJumpBottom: document.getElementById("term-jump-bottom"),
    termAgentBar: document.getElementById("term-agent-bar"),
    termAgentDot: document.getElementById("term-agent-dot"),
    termAgentLabel: document.getElementById("term-agent-label"),
    termAgentAllow: document.getElementById("term-agent-allow"),
    termAgentDeny: document.getElementById("term-agent-deny"),
    termAgentReply: document.getElementById("term-agent-reply"),
    termAgentSend: document.getElementById("term-agent-send"),
    termAccessory: document.getElementById("term-accessory"),
    accCtrlBtn: document.getElementById("acc-ctrl-btn"),
    fontDecBtn: document.getElementById("font-dec-btn"),
    fontIncBtn: document.getElementById("font-inc-btn"),
    portsList: document.getElementById("ports-list"),
    navWaitingBadge: document.getElementById("nav-waiting-badge"),
    toast: document.getElementById("toast"),
  };

  function showToast(message) {
    dom.toast.textContent = String(message).toLowerCase();
    dom.toast.classList.remove("hidden");
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(() => {
      dom.toast.classList.add("hidden");
    }, 2400);
  }

  function setConnStatus(mode, text) {
    dom.connPill.className = `conn-status conn-${mode}`;
    dom.connText.textContent = text;
  }

  function updateHostBanner(hostname) {
    const label = shortHostLabel(hostname);
    dom.hostPill.textContent = label;
    document.title = `${label} · mux`;
    drawDotMatrix(dom.brandMatrix, label, 2.4, "#ece8df");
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
      handleUnauthorized("session expired or invalid token");
      throw new Error("unauthorized");
    }
    if (!res.ok) {
      let msg = `http ${res.status}`;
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
    showAuthGate(msg || "bearer token required");
  }

  function showAppShell() {
    dom.authGate.classList.add("hidden");
    dom.appShell.classList.remove("hidden");
    dom.logoutBtn.classList.toggle("hidden", !state.authRequired);
    initTerminal();
  }

  function detachActiveMobilePane() {
    if (!state.activePaneId) {
      return;
    }
    sendWs({ type: "detach_pane", pane_id: state.activePaneId });
  }

  function switchView(viewName, opts) {
    const leavingTerminal = state.activeView === "terminal" && viewName !== "terminal";
    if (leavingTerminal) {
      // Restore the desktop machine's PTY dimensions as soon as mobile stops viewing.
      detachActiveMobilePane();
    }

    if (viewName !== "terminal") {
      state.openedFromFleet = false;
    } else if (opts && typeof opts.fromFleet === "boolean") {
      state.openedFromFleet = opts.fromFleet;
    }

    state.activeView = viewName;
    dom.appShell.classList.toggle("in-terminal", viewName === "terminal");

    document.querySelectorAll(".view").forEach((el) => {
      el.classList.toggle("active", el.id === `view-${viewName}`);
    });
    let activeNavBtn = null;
    document.querySelectorAll(".nav-btn").forEach((btn) => {
      const isTarget = btn.dataset.view === viewName;
      btn.classList.toggle("active", isTarget);
      if (isTarget) {
        activeNavBtn = btn;
      }
    });
    setGroundInk(VIEW_INK[viewName] || "peach", activeNavBtn);

    if (viewName === "fleet" && state.fleetMode === "wall") {
      scheduleWallPreviewRefresh(40);
    }

    if (viewName === "terminal") {
      updateTerminalChrome();
      if (state.terminal) {
        requestAnimationFrame(() => {
          if (state.activePaneId) {
            sendWs({ type: "attach_pane", pane_id: state.activePaneId });
          } else {
            const firstPane = findFirstPaneId();
            if (firstPane) {
              openPane(firstPane, false);
            }
          }
        });
      }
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

  // ---- Rendering: Fleet (Desktop Mux Roster + Live Ghostty Wall) ----
  function sortFleet(list) {
    return list.slice().sort((a, b) => {
      const d = stateRank(a.state) - stateRank(b.state);
      if (d !== 0) {
        return d;
      }
      return (b.since_ms || 0) - (a.since_ms || 0);
    });
  }

  function filterFleet(sorted) {
    return sorted.filter((a) => {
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
  }

  function setFleetMode(mode) {
    const next = mode === "wall" ? "wall" : "roster";
    state.fleetMode = next;
    localStorage.setItem(FLEET_MODE_KEY, next);
    syncFleetModeUi();
    renderFleet();
    if (next === "wall") {
      scheduleWallPreviewRefresh(0);
    }
  }

  function syncFleetModeUi() {
    const isWall = state.fleetMode === "wall";
    dom.viewFleet.classList.toggle("is-wall", isWall);
    dom.fleetList.classList.toggle("hidden", isWall);
    dom.fleetWall.classList.toggle("hidden", !isWall);
    document.querySelectorAll(".mode-pill[data-fleet-mode]").forEach((btn) => {
      const active = btn.dataset.fleetMode === state.fleetMode;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-pressed", active ? "true" : "false");
    });
    if (dom.fleetFootHint) {
      dom.fleetFootHint.textContent = isWall ? "live · tap tile" : "tap to open";
    }
  }

  function formatFleetRemainder(sorted) {
    const working = sorted.filter((a) => a.state === "working").length;
    const done = sorted.filter((a) => a.state === "done").length;
    const idle = sorted.filter((a) => a.state === "idle" || a.state === "unknown").length;
    const ended = sorted.filter((a) => a.state === "ended").length;
    const parts = [];
    if (working > 0) {
      parts.push(`${working} working`);
    }
    if (done > 0) {
      parts.push(`${done} done`);
    }
    if (idle > 0) {
      parts.push(`${idle} idle`);
    }
    if (ended > 0) {
      parts.push(`${ended} ended`);
    }
    if (parts.length > 0) {
      return parts.join(" · ");
    }
    return sorted.length === 0 ? "0 agents" : "";
  }

  function renderFleet() {
    const sorted = sortFleet(state.fleet);
    const waitingCount = sorted.filter((a) => wantsUser(a.state)).length;
    if (state.ground) {
      state.ground.setWaiting(waitingCount > 0);
    }

    dom.fleetWaitingChip.textContent = `${waitingCount} waiting`;
    dom.fleetWaitingChip.classList.toggle("hidden", waitingCount === 0);
    const remainder = formatFleetRemainder(sorted);
    dom.fleetTotalLabel.textContent =
      waitingCount > 0 && remainder ? `· ${remainder}` : remainder || `${sorted.length} agents`;
    dom.navWaitingBadge.textContent = String(waitingCount);
    dom.navWaitingBadge.classList.toggle("hidden", waitingCount === 0);

    syncFleetModeUi();
    const filtered = filterFleet(sorted);

    if (state.fleetMode === "wall") {
      renderFleetWall(filtered);
    } else {
      renderFleetRoster(filtered);
    }

    updateTerminalChrome();
  }

  function renderFleetRoster(filtered) {
    dom.fleetList.innerHTML = "";
    if (filtered.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-line";
      empty.textContent =
        state.fleetFilter === "all"
          ? "no coding agents running yet. start claude, codex, or copilot in any pane."
          : `no ${state.fleetFilter} agents right now.`;
      dom.fleetList.appendChild(empty);
      return;
    }

    // Group by (host, project) in priority order, matching desktop Fleet tagged_roster
    const groups = new Map();
    for (const agent of filtered) {
      const proj = (agent.project || "workspace").toLowerCase();
      const hostTag = isRemoteAgent(agent) ? shortHostLabel(agent.host_name || agent.host_id) : "";
      const key = `${hostTag}\0${proj}`;
      if (!groups.has(key)) {
        groups.set(key, { project: proj, hostTag, agents: [] });
      }
      groups.get(key).agents.push(agent);
    }

    for (const group of groups.values()) {
      const gHead = document.createElement("div");
      gHead.className = "group-head";

      const pName = document.createElement("span");
      pName.className = "group-name";
      pName.textContent = group.project;
      gHead.appendChild(pName);

      if (group.hostTag) {
        const hBadge = document.createElement("span");
        hBadge.className = "host-badge";
        hBadge.textContent = group.hostTag;
        gHead.appendChild(hBadge);
      }

      const pCount = document.createElement("span");
      pCount.className = "group-count";
      pCount.textContent = `${group.agents.length}`;
      gHead.appendChild(pCount);

      const rule = document.createElement("span");
      rule.className = "group-rule";
      gHead.appendChild(rule);

      dom.fleetList.appendChild(gHead);

      for (const agent of group.agents) {
        const row = document.createElement("button");
        row.type = "button";
        row.className = `agent-row state-${agent.state}`;
        row.dataset.paneId = agent.pane_id;
        row.addEventListener("click", () => {
          openPane(agent.pane_id, true, { fromFleet: true });
        });

        const line1 = document.createElement("div");
        line1.className = "agent-line1";

        const ident = document.createElement("div");
        ident.className = "agent-ident";

        const dot = document.createElement("span");
        dot.className = `status-dot st-dot-${agent.state}`;
        ident.appendChild(dot);

        const name = document.createElement("span");
        name.className = "agent-name";
        name.textContent = shortAgentName(agent);
        ident.appendChild(name);

        const where = document.createElement("span");
        where.className = "agent-where";
        where.textContent = (agent.session_name || "main").toLowerCase();
        ident.appendChild(where);

        const stAge = document.createElement("span");
        stAge.className = `agent-state-age st-${agent.state}`;
        stAge.textContent = stateAndAge(agent);

        line1.appendChild(ident);
        line1.appendChild(stAge);
        row.appendChild(line1);

        const msgText = fleetHeadline(agent);
        if (msgText) {
          const line2 = document.createElement("div");
          line2.className = "agent-line2";
          const msg = document.createElement("span");
          msg.className = "agent-msg";
          msg.textContent = msgText;
          line2.appendChild(msg);
          row.appendChild(line2);
        }

        dom.fleetList.appendChild(row);
      }
    }
  }

  function renderFleetWall(filtered) {
    dom.fleetWall.innerHTML = "";
    if (filtered.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-line";
      empty.textContent =
        state.fleetFilter === "all"
          ? "no coding agents running yet."
          : `no ${state.fleetFilter} agents right now.`;
      dom.fleetWall.appendChild(empty);
      return;
    }

    const tilesToPaint = [];

    for (const agent of filtered) {
      const tile = document.createElement("button");
      tile.type = "button";
      tile.className = `wall-tile state-${agent.state}`;
      tile.dataset.paneId = agent.pane_id;
      tile.addEventListener("click", () => {
        openPane(agent.pane_id, true, { fromFleet: true });
      });

      const head = document.createElement("div");
      head.className = "wall-tile-head";

      const ident = document.createElement("div");
      ident.className = "wall-tile-ident";

      const dot = document.createElement("span");
      dot.className = `status-dot st-dot-${agent.state}`;
      ident.appendChild(dot);

      const title = document.createElement("span");
      title.className = "wall-tile-title";
      title.textContent = shortAgentName(agent);
      ident.appendChild(title);

      const sep = document.createElement("span");
      sep.className = "wall-tile-sep";
      sep.textContent = "·";
      ident.appendChild(sep);

      const proj = document.createElement("span");
      proj.className = "wall-tile-proj";
      proj.textContent = (agent.project || "workspace").toLowerCase();
      ident.appendChild(proj);

      if (isRemoteAgent(agent)) {
        const hBadge = document.createElement("span");
        hBadge.className = "host-badge";
        hBadge.textContent = shortHostLabel(agent.host_name || agent.host_id);
        ident.appendChild(hBadge);
      }

      const pill = document.createElement("span");
      pill.className = `wall-state-pill st-${agent.state}`;
      pill.textContent = stateLabel(agent.state);

      head.appendChild(ident);
      head.appendChild(pill);
      tile.appendChild(head);

      const body = document.createElement("div");
      body.className = "wall-tile-body";

      const canvas = document.createElement("canvas");
      canvas.className = "wall-tile-canvas";
      body.appendChild(canvas);

      tile.appendChild(body);
      dom.fleetWall.appendChild(tile);

      tilesToPaint.push({ agent, canvas, body });
    }

    // Paint cached replays synchronously on next frame so tiles never flash blank
    requestAnimationFrame(() => {
      paintCachedWallTiles(tilesToPaint);
    });
  }

  async function paintTileWithGhostty(canvas, body, agent, replay) {
    if (!canvas || !canvas.isConnected) {
      return;
    }
    const preview = window.MuxTerminalPreview;
    const gvt = window.GhosttyVT;
    if (preview && typeof preview.renderToCanvas === "function" && replay) {
      try {
        if (gvt && typeof gvt.ready === "function" && !gvt.isReady()) {
          await gvt.ready();
        }
        if (!canvas.isConnected) {
          return;
        }
        const oldFallback = body.querySelector(".wall-tile-fallback");
        if (oldFallback) {
          oldFallback.remove();
        }
        canvas.classList.remove("hidden");
        const rendered = await preview.renderToCanvas(canvas, replay.bytes, {
          cols: replay.cols || 80,
          rows: replay.rows || 24,
          fontSize: 9,
          maxVisibleRows: 10,
          bg: "#151210",
          paddingX: 8,
          paddingY: 6,
        });
        if (rendered) {
          return;
        }
      } catch (_) {}
    }

    // Graceful fallback while replay is loading or if preview is unavailable
    if (agent && agent.tail && agent.tail.length > 0 && !body.querySelector(".wall-tile-fallback")) {
      canvas.classList.add("hidden");
      const pre = document.createElement("pre");
      pre.className = "wall-tile-fallback";
      pre.textContent = agent.tail.slice(-8).join("\n");
      body.appendChild(pre);
    }
  }

  function paintCachedWallTiles(tiles) {
    for (const item of tiles) {
      const cached = state.wallReplays.get(item.agent.pane_id);
      if (cached) {
        paintTileWithGhostty(item.canvas, item.body, item.agent, cached);
      }
    }
  }

  function scheduleWallPreviewRefresh(delayMs) {
    clearTimeout(state.wallRefreshTimer);
    if (state.fleetMode !== "wall" || state.activeView !== "fleet") {
      return;
    }
    state.wallRefreshTimer = setTimeout(() => {
      refreshWallPreviews();
    }, delayMs);
  }

  async function refreshWallPreviews() {
    if (state.fleetMode !== "wall" || state.activeView !== "fleet") {
      return;
    }
    const seq = ++state.wallRenderSeq;
    const tiles = Array.from(dom.fleetWall.querySelectorAll(".wall-tile[data-pane-id]"));
    if (tiles.length === 0) {
      return;
    }

    // Kick off WASM readiness in parallel with replay fetches
    const wasmReady =
      window.GhosttyVT && typeof window.GhosttyVT.ready === "function"
        ? window.GhosttyVT.ready().catch(() => {})
        : Promise.resolve();

    await Promise.all(
      tiles.map(async (tile) => {
        const paneId = tile.dataset.paneId;
        const canvas = tile.querySelector(".wall-tile-canvas");
        const body = tile.querySelector(".wall-tile-body");
        const agent = state.fleet.find((a) => a.pane_id === paneId);
        if (!paneId || !canvas || !body) {
          return;
        }
        try {
          const data = await apiFetch(`/api/v1/panes/${encodeURIComponent(paneId)}/replay`);
          const replay = {
            cols: data.cols || 80,
            rows: data.rows || 24,
            bytes: base64ToBytes(data.replay_b64 || ""),
          };
          state.wallReplays.set(paneId, replay);
          await wasmReady;
          if (seq !== state.wallRenderSeq || !canvas.isConnected) {
            return;
          }
          await paintTileWithGhostty(canvas, body, agent, replay);
        } catch (_) {
          const cached = state.wallReplays.get(paneId);
          if (seq === state.wallRenderSeq && canvas.isConnected) {
            await paintTileWithGhostty(canvas, body, agent, cached || null);
          }
        }
      })
    );
  }

  function updateTerminalChrome() {
    if (dom.termBackBtn) {
      dom.termBackBtn.classList.toggle("hidden", !state.openedFromFleet);
    }

    const agent = state.activePaneId
      ? state.fleet.find((a) => a.pane_id === state.activePaneId)
      : null;

    if (dom.termPaneDot) {
      dom.termPaneDot.className = agent
        ? `status-dot st-dot-${agent.state}`
        : "status-dot st-dot-shell";
    }

    if (!dom.termAgentBar) {
      return;
    }
    const shouldShow = Boolean(agent && wantsUser(agent.state));
    const wasHidden = dom.termAgentBar.classList.contains("hidden");
    dom.termAgentBar.classList.toggle("hidden", !shouldShow);

    if (shouldShow && agent) {
      const isErr = agent.state === "error";
      dom.termAgentBar.classList.toggle("is-error", isErr);
      dom.termAgentDot.className = `status-dot st-dot-${agent.state}`;
      dom.termAgentLabel.textContent = isErr ? "failed" : "needs you";
    }

    if (wasHidden === shouldShow && state.activeView === "terminal" && state.terminal) {
      requestAnimationFrame(() => {
        if (state.terminal) {
          state.terminal.fit(true);
        }
      });
    }
  }

  async function approveAgent(paneId, approved) {
    if (!paneId) {
      return;
    }
    try {
      await apiFetch(`/api/v1/fleet/${encodeURIComponent(paneId)}/approve`, {
        method: "POST",
        body: JSON.stringify({ approved }),
      });
      showToast(approved ? "allowed (y)" : "denied (n)");
      await refreshFleet();
    } catch (err) {
      showToast(`action failed: ${err.message}`);
    }
  }

  // ---- Rendering: Sessions & Tailnet ----
  function renderHosts() {
    dom.hostsList.innerHTML = "";
    if (!state.hosts || state.hosts.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-line";
      empty.textContent = "no tailnet peers discovered.";
      dom.hostsList.appendChild(empty);
      return;
    }
    for (const host of state.hosts) {
      const row = document.createElement("button");
      row.type = "button";
      row.className = `flat-row peer-row${host.online ? "" : " offline"}`;

      const dot = document.createElement("span");
      dot.className = `peer-dot${host.online ? " online" : ""}`;
      row.appendChild(dot);

      const main = document.createElement("div");
      main.className = "flat-row-main";
      const title = document.createElement("div");
      title.className = "flat-row-title";
      title.textContent =
        shortHostLabel(host.name) + (host.is_self ? " · this host" : "");
      const sub = document.createElement("div");
      sub.className = "flat-row-sub";
      const parts = [(host.os || "peer").toLowerCase()];
      if (host.sessions_count > 0) {
        parts.push(`${host.sessions_count} sessions`);
      }
      if (!host.online) {
        parts.push("offline");
      }
      sub.textContent = parts.join(" · ");
      main.appendChild(title);
      main.appendChild(sub);
      row.appendChild(main);

      const right = document.createElement("span");
      right.className = host.waiting_agents > 0 ? "signal-text" : "faint";
      right.textContent =
        host.waiting_agents > 0
          ? `${host.waiting_agents} needs you`
          : host.is_self
          ? "here"
          : host.online
          ? "open →"
          : "off";
      row.appendChild(right);

      row.addEventListener("click", () => {
        if (host.is_self) {
          showToast(`connected to ${shortHostLabel(host.name)}`);
        } else if (host.online && host.pwa_url) {
          const safeUrl = safeHttpUrl(host.pwa_url);
          if (safeUrl) {
            window.open(safeUrl, "_blank", "noopener");
          } else {
            showToast(`unsupported url for ${host.name}`);
          }
        } else {
          showToast(`${shortHostLabel(host.name)} is offline`);
        }
      });

      dom.hostsList.appendChild(row);
    }
  }

  function renderSessions() {
    dom.sessionsList.innerHTML = "";
    renderPaneSelect();

    if (!state.sessions || state.sessions.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-line";
      empty.textContent = "no active sessions. tap [n] new above to start one.";
      dom.sessionsList.appendChild(empty);
      return;
    }

    for (const session of state.sessions) {
      const block = document.createElement("div");
      block.className = "session-block";

      const head = document.createElement("div");
      head.className = "session-line";
      const title = document.createElement("span");
      title.className = "session-title";
      title.textContent = (session.name || "main").toLowerCase();

      const newTabBtn = document.createElement("button");
      newTabBtn.type = "button";
      newTabBtn.className = "inline-act";
      newTabBtn.textContent = "+ tab";
      newTabBtn.addEventListener("click", () => {
        sendWs({
          type: "workspace_action",
          session_id: session.id,
          action: { kind: "new_tab", title: null },
        });
        showToast("opened new tab");
      });

      head.appendChild(title);
      head.appendChild(newTabBtn);
      block.appendChild(head);

      for (const tab of session.tabs || []) {
        const tabLine = document.createElement("div");
        tabLine.className = "tab-line";

        const chip = document.createElement("span");
        chip.className = "tab-chip-inline";
        const dot = document.createElement("span");
        dot.className = `ink-dot ink-${tab.ink || "peach"}`;
        const lbl = document.createElement("span");
        lbl.textContent = (tab.title || "tab").toLowerCase();
        chip.appendChild(dot);
        chip.appendChild(lbl);
        tabLine.appendChild(chip);

        if (tab.panes && tab.panes.length > 0) {
          const splitBtn = document.createElement("button");
          splitBtn.type = "button";
          splitBtn.className = "inline-act";
          splitBtn.textContent = "+ split";
          const targetPane = tab.panes[tab.panes.length - 1].id;
          splitBtn.addEventListener("click", () => {
            sendWs({
              type: "workspace_action",
              session_id: session.id,
              action: { kind: "split_right", pane_id: targetPane },
            });
            showToast("split pane");
          });
          tabLine.appendChild(splitBtn);
        }

        block.appendChild(tabLine);

        for (const pane of tab.panes || []) {
          const row = document.createElement("button");
          row.type = "button";
          row.className = "flat-row";

          const caret = document.createElement("span");
          caret.className = "row-caret";
          caret.textContent = pane.id === state.activePaneId ? "›" : "·";
          row.appendChild(caret);

          const main = document.createElement("div");
          main.className = "flat-row-main";
          const pt = document.createElement("div");
          pt.className = "flat-row-title";
          pt.textContent = (pane.title || pane.id).toLowerCase();
          const pc = document.createElement("div");
          pc.className = "flat-row-sub";
          pc.textContent = `${pane.cwd} · ${pane.cols}×${pane.rows}`;
          main.appendChild(pt);
          main.appendChild(pc);
          row.appendChild(main);

          if (pane.agent_state) {
            const st = document.createElement("span");
            st.className = `agent-state st-${pane.agent_state}`;
            st.textContent = stateLabel(pane.agent_state);
            row.appendChild(st);
          }

          row.addEventListener("click", () => openPane(pane.id, true));
          block.appendChild(row);
        }
      }

      dom.sessionsList.appendChild(block);
    }
  }

  function renderPaneSelect() {
    dom.termPaneSelect.innerHTML = "";
    for (const s of state.sessions) {
      for (const t of s.tabs || []) {
        for (const p of t.panes || []) {
          const opt = document.createElement("option");
          opt.value = p.id;
          const ag = findAgentByPane(p.id);
          if (ag) {
            const who = (ag.kind_label || ag.kind || "agent").toLowerCase();
            const proj = (ag.project || s.name || "main").toLowerCase();
            opt.textContent = `${who} · ${proj}`;
          } else {
            opt.textContent = `${(s.name || "main").toLowerCase()} · ${(p.title || p.id).toLowerCase()}`;
          }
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
      empty.className = "empty-line";
      empty.textContent = "no listening tcp ports detected.";
      dom.portsList.appendChild(empty);
      return;
    }

    for (const item of state.ports) {
      const portUrl = resolvePortUrl(item);
      const line = document.createElement("div");
      line.className = "port-line";

      const info = document.createElement("div");
      const num = document.createElement("div");
      num.className = "port-num";
      num.textContent = `:${item.port}`;
      const meta = document.createElement("div");
      meta.className = "port-meta";
      const proc = (item.process_name || "tcp").toLowerCase();
      const pidStr = item.pid ? ` · pid ${item.pid}` : "";
      meta.textContent = `${proc} · ${item.bind_addr}${pidStr}`;
      info.appendChild(num);
      info.appendChild(meta);

      const actions = document.createElement("div");
      actions.className = "port-actions";

      if (item.pane_id) {
        const paneBtn = document.createElement("button");
        paneBtn.type = "button";
        paneBtn.className = "inline-act";
        paneBtn.textContent = "pane";
        paneBtn.addEventListener("click", () => openPane(item.pane_id, true));
        actions.appendChild(paneBtn);
      }

      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "inline-act";
      copyBtn.textContent = "copy";
      copyBtn.addEventListener("click", async () => {
        try {
          if (navigator.clipboard && navigator.clipboard.writeText) {
            await navigator.clipboard.writeText(portUrl);
            showToast(`copied ${portUrl}`);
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
        openLink.className = "inline-act accent";
        openLink.href = safePortUrl;
        openLink.target = "_blank";
        openLink.rel = "noopener noreferrer";
        openLink.textContent = "open →";
        actions.appendChild(openLink);
      }

      line.appendChild(info);
      line.appendChild(actions);
      dom.portsList.appendChild(line);
    }
  }

  // ---- Terminal & Accessory Bar ----
  function initTerminal() {
    if (state.terminal) {
      return;
    }
    const defaultSize = window.innerWidth <= 500 ? 10 : 12;
    const savedSize = Number(localStorage.getItem(FONT_KEY)) || defaultSize;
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
        // Only resize the remote PTY while the Terminal tab is actively visible!
        if (state.activePaneId && state.activeView === "terminal") {
          sendWs({
            type: "resize",
            pane_id: state.activePaneId,
            cols,
            rows,
          });
        }
      },
      onCtrlChange: (armed) => {
        dom.accCtrlBtn.classList.toggle("latched", armed);
        dom.accCtrlBtn.setAttribute("aria-pressed", armed ? "true" : "false");
      },
      onFontSizeChange: (next) => {
        localStorage.setItem(FONT_KEY, String(next));
      },
    });
    dom.termDims.textContent = `${state.terminal.cols}×${state.terminal.rows}`;
  }

  function openPane(paneId, navigate, opts) {
    state.activePaneId = paneId;
    renderPaneSelect();
    if (navigate) {
      switchView("terminal", opts);
      return;
    }
    updateTerminalChrome();
    if (state.terminal) {
      state.terminal.reset();
    }
    sendWs({ type: "attach_pane", pane_id: paneId });
  }

  // ---- Notifications ----
  function updateNotifyButton() {
    dom.notifyBtn.classList.toggle("is-on", state.notifyEnabled);
    dom.notifyBtn.textContent = state.notifyEnabled ? "alerts on" : "alerts off";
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
      const title = `${(nextAgent.kind_label || nextAgent.kind).toLowerCase()} needs you · ${nextAgent.project}`;
      const body = nextAgent.message || nextAgent.activity || "agent waiting on you";
      try {
        const n = new Notification(title, { body, icon: "/icon-192.png", tag: nextAgent.pane_id });
        n.onclick = () => {
          window.focus();
          openPane(nextAgent.pane_id, true, { fromFleet: true });
        };
      } catch (_) {}
    }
  }

  // ---- WebSocket Manager ----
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

    ws.addEventListener("error", () => {});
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
          updateHostBanner(msg.host.hostname || msg.host.host_id);
        }
        if (msg.authenticated) {
          state.wsConnected = true;
          setConnStatus("live", "live");
          sendWs({ type: "subscribe_fleet" });
          if (state.activePaneId && state.activeView === "terminal") {
            sendWs({ type: "attach_pane", pane_id: state.activePaneId });
          }
        } else if (state.token) {
          sendWs({ type: "auth", token: state.token });
        } else {
          showAuthGate("authentication required");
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
          updateTerminalChrome();
          const replayBytes = target.replay_b64 ? base64ToBytes(target.replay_b64) : null;
          if (typeof state.terminal.replayAt === "function") {
            state.terminal.replayAt(target.pane.cols, target.pane.rows, replayBytes);
          } else {
            state.terminal.reset();
            if (replayBytes) {
              state.terminal.writeBytes(replayBytes);
            }
          }
          if (state.activeView === "terminal") {
            requestAnimationFrame(() => {
              state.terminal.fit(true, true);
            });
          }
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
        if (state.fleetMode === "wall" && state.activeView === "fleet") {
          scheduleWallPreviewRefresh(180);
        }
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
            if (state.fleetMode === "wall" && state.activeView === "fleet") {
              scheduleWallPreviewRefresh(220);
            }
          } else if (msg.event.kind === "removed") {
            state.fleet = state.fleet.filter((a) => a.pane_id !== msg.event.pane_id);
            state.wallReplays.delete(msg.event.pane_id);
            renderFleet();
            if (state.fleetMode === "wall" && state.activeView === "fleet") {
              scheduleWallPreviewRefresh(220);
            }
          }
        }
        break;

      case "listening_ports":
        state.ports = msg.ports || [];
        renderPorts();
        break;

      case "error":
        if (msg.code === "unauthorized") {
          handleUnauthorized(msg.message || "invalid bearer token");
        } else {
          showToast(msg.message || "server error");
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
    updateHostBanner(info.hostname || info.host_id);
    state.fleet = fleet.agents || [];
    state.sessions = sessions.sessions || [];
    state.hosts = hosts.hosts || [];
    state.ports = ports.ports || [];
    renderFleet();
    renderHosts();
    renderSessions();
    renderPorts();
    if (state.fleetMode === "wall" && state.activeView === "fleet") {
      scheduleWallPreviewRefresh(40);
    }
  }

  // ---- Wire UI Controls ----
  function bindUi() {
    // Restore desktop PTY size whenever the mobile browser tab is hidden or closed
    document.addEventListener("visibilitychange", () => {
      if (document.hidden && state.activeView === "terminal") {
        detachActiveMobilePane();
      } else if (!document.hidden && state.activeView === "terminal" && state.activePaneId) {
        sendWs({ type: "attach_pane", pane_id: state.activePaneId });
      }
    });
    window.addEventListener("pagehide", () => {
      detachActiveMobilePane();
    });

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
      } catch (_) {
        showAuthGate("invalid bearer token");
      }
    });

    dom.logoutBtn.addEventListener("click", () => {
      handleUnauthorized("");
      showToast("signed out");
    });

    dom.notifyBtn.addEventListener("click", async () => {
      if (typeof Notification === "undefined") {
        showToast("notifications require https");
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
          showToast("waiting alerts enabled");
        } else {
          showToast("notification permission denied");
        }
      } else {
        state.notifyEnabled = false;
        localStorage.setItem(NOTIFY_KEY, "0");
        showToast("alerts muted");
      }
      updateNotifyButton();
    });

    document.querySelectorAll(".nav-btn").forEach((btn) => {
      btn.addEventListener("click", () => switchView(btn.dataset.view));
    });

    document.querySelectorAll(".filter-link[data-filter]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.fleetFilter = btn.dataset.filter;
        document.querySelectorAll(".filter-link[data-filter]").forEach((b) => {
          b.classList.toggle("active", b === btn);
        });
        renderFleet();
        if (state.fleetMode === "wall") {
          scheduleWallPreviewRefresh(0);
        }
      });
    });

    document.querySelectorAll(".mode-pill[data-fleet-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        setFleetMode(btn.dataset.fleetMode);
      });
    });

    if (dom.termBackBtn) {
      dom.termBackBtn.addEventListener("click", () => {
        switchView("fleet");
      });
    }

    if (dom.termAgentAllow) {
      dom.termAgentAllow.addEventListener("click", () => {
        approveAgent(state.activePaneId, true);
      });
    }

    if (dom.termAgentDeny) {
      dom.termAgentDeny.addEventListener("click", () => {
        approveAgent(state.activePaneId, false);
      });
    }

    if (dom.termAgentBar) {
      dom.termAgentBar.addEventListener("submit", async (ev) => {
        ev.preventDefault();
        const paneId = state.activePaneId;
        const text = dom.termAgentReply.value.trim();
        if (!paneId || !text) {
          return;
        }
        dom.termAgentReply.disabled = true;
        dom.termAgentSend.disabled = true;
        try {
          await apiFetch(`/api/v1/fleet/${encodeURIComponent(paneId)}/prompt`, {
            method: "POST",
            body: JSON.stringify({ text, submit: true }),
          });
          dom.termAgentReply.value = "";
          showToast("reply sent");
          await refreshFleet();
        } catch (err) {
          showToast(`failed: ${err.message}`);
        } finally {
          dom.termAgentReply.disabled = false;
          dom.termAgentSend.disabled = false;
        }
      });
    }

    window.addEventListener("resize", () => {
      if (state.fleetMode === "wall" && state.activeView === "fleet") {
        clearTimeout(state.wallResizeTimer);
        state.wallResizeTimer = setTimeout(() => {
          const tiles = Array.from(dom.fleetWall.querySelectorAll(".wall-tile[data-pane-id]")).map(
            (tile) => ({
              agent: state.fleet.find((a) => a.pane_id === tile.dataset.paneId),
              canvas: tile.querySelector(".wall-tile-canvas"),
              body: tile.querySelector(".wall-tile-body"),
            })
          );
          paintCachedWallTiles(tiles.filter((t) => t.agent && t.canvas && t.body));
        }, 140);
      }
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
        showToast(`created ${created.name}`);
        const data = await apiFetch("/api/v1/sessions");
        state.sessions = data.sessions || [];
        renderSessions();
        if (created.tabs && created.tabs[0] && created.tabs[0].panes[0]) {
          openPane(created.tabs[0].panes[0].id, true);
        }
      } catch (err) {
        showToast(`error: ${err.message}`);
      }
    });

    document.getElementById("refresh-hosts-btn").addEventListener("click", async () => {
      try {
        const data = await apiFetch("/api/v1/hosts");
        state.hosts = data.hosts || [];
        renderHosts();
        showToast("tailnet refreshed");
      } catch (_) {}
    });

    document.getElementById("refresh-ports-btn").addEventListener("click", async () => {
      try {
        const data = await apiFetch("/api/v1/ports");
        state.ports = data.ports || [];
        renderPorts();
        showToast("ports refreshed");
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
      showToast(`font ${next}px`);
    });

    dom.fontIncBtn.addEventListener("click", () => {
      if (!state.terminal) {
        return;
      }
      const next = state.terminal.setFontSize(state.terminal.fontSize + 1);
      localStorage.setItem(FONT_KEY, String(next));
      showToast(`font ${next}px`);
    });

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
              showToast("pasted");
            }
          } else {
            showToast("clipboard requires https");
          }
        } catch (_) {
          showToast("clipboard blocked");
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
    initGround();
    drawDotMatrix(dom.brandMatrix, "mux", 2.4, "#ece8df");
    drawDotMatrix(document.getElementById("auth-matrix"), "mux", 4.0, "#f29a6b");
    updateNotifyButton();
    bindUi();

    if ("serviceWorker" in navigator) {
      navigator.serviceWorker.register("/sw.js").catch(() => {});
    }

    if (window.GhosttyVT && typeof window.GhosttyVT.ready === "function") {
      window.GhosttyVT.ready().catch(() => {});
    }

    if (document.fonts && document.fonts.ready) {
      document.fonts.ready.then(() => {
        if (state.terminal) {
          state.terminal.measureFont();
          state.terminal.fit(state.activeView === "terminal");
        }
        if (state.fleetMode === "wall" && state.activeView === "fleet") {
          scheduleWallPreviewRefresh(40);
        }
      });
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
