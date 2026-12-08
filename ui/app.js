(() => {
  "use strict";

  const bridge = window.__TAURI__;
  const invoke = bridge?.core?.invoke?.bind(bridge.core);
  const listen = bridge?.event?.listen?.bind(bridge.event);
  const $ = (selector, root = document) => root.querySelector(selector);
  const $$ = (selector, root = document) => Array.from(root.querySelectorAll(selector));
  const escapeHtml = (value) => String(value ?? "").replace(/[&<>"']/g, (character) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[character]);
  const state = {
    snapshot: null,
    lastSnapshotString: null,
    view: "manager",
    opsDrawerOpen: true,
    drawerTab: "chat",
    priorityInterrupt: false,
    modelRequestTimer: null,
    modelRequestSequence: 0,
    modelCatalog: null,
    currentSuggestedName: "",
    keyProviderManuallySelected: false,
    busy: false,
    renderScheduled: false,
    agentMode: "teams",
    selectedTeam: null,
    brainTab: "project",
    brainTeam: "Dev",
    managerSending: false,
  };

  const roles = [
    "Ops Manager", "Product Lead", "System Architect", "Security Architect", "Frontend Dev", "Backend Dev",
    "Systems Dev", "QA Functional", "QA Visual", "Red Recon", "Red Injection", "Red Logic",
    "Blue WAF", "Blue Honeypot", "Blue Forensics", "Senior Dev",
  ];
  const suggestedNames = {
    "Ops Manager": "Oracle", "Product Lead": "Sage", "System Architect": "Axiom", "Security Architect": "Sentinel",
    "Frontend Dev": "Nova-UI", "Backend Dev": "Atlas-BE", "Systems Dev": "Vector", "QA Functional": "Verifier",
    "QA Visual": "Pixel", "Red Recon": "Scout", "Red Injection": "Payload", "Red Logic": "Cipher",
    "Blue WAF": "Bulwark", "Blue Honeypot": "Decoy", "Blue Forensics": "Trace", "Senior Dev": "Apex",
  };
  const navItems = [
    ["manager", "Manager", "crown"], ["board", "Board", "grid"], ["brain", "Brain", "brain"],
    ["tasks", "Tasks", "tasks"], ["agents", "Agents", "agents"],
    ["telemetry", "Telemetry", "pulse"], ["red", "Red Team", "sword"], ["blue", "Blue Team", "shield"],
    ["runs", "Runs", "clock"], ["profile", "Profile", "user"], ["settings", "Settings", "settings"],
  ];
  const brainTabs = [["project", "Project Brain"], ["teams", "Team Brains"], ["rules", "Standing Rules & Skills"], ["xray", "Prompt X-Ray"]];
  const teamOptions = ["Ops", "Plan", "Dev", "QA", "Red", "Blue"];
  const todoStatuses = ["pending", "in_progress", "blocked", "review", "done", "failed"];
  const stageOptions = [["plan", "Plan"], ["dev", "Dev"], ["qa", "QA"], ["red-team", "Red"], ["blue-team", "Blue"], ["shipped", "Shipped"]];
  const profileStoreKey = "ascension.profile.v1";
  const profileEmblems = [
    { id: "initials", label: "Initials" },
    { id: "prism", label: "Prism", path: '<path d="M12 3 21 19H3L12 3Z"/><path d="M12 3v16"/>' },
    { id: "orbit", label: "Orbit", path: '<circle cx="12" cy="12" r="4"/><ellipse cx="12" cy="12" rx="9" ry="4" transform="rotate(-30 12 12)"/>' },
    { id: "hex", label: "Hexagon", path: '<path d="M12 3 19.8 7.5v9L12 21 4.2 16.5v-9L12 3Z"/>' },
    { id: "steps", label: "Ascend", path: '<path d="M4 19h4v-4h4V9h4V4h4"/>' },
    { id: "grid", label: "Grid", path: '<rect x="4" y="4" width="7" height="7" rx="1"/><rect x="13" y="4" width="7" height="7" rx="1"/><rect x="4" y="13" width="7" height="7" rx="1"/><rect x="13" y="13" width="7" height="7" rx="1"/>' },
  ];

  function loadProfilePrefs() {
    try {
      const stored = JSON.parse(localStorage.getItem(profileStoreKey) || "{}");
      return stored && typeof stored === "object" ? stored : {};
    } catch (error) {
      return {};
    }
  }

  function persistProfilePrefs(patch) {
    const next = { ...loadProfilePrefs(), ...patch };
    try { localStorage.setItem(profileStoreKey, JSON.stringify(next)); } catch (error) { /* storage unavailable */ }
    return next;
  }

  function emblemMarkup(id, size = 22, username = "") {
    const emblem = profileEmblems.find((item) => item.id === id) || profileEmblems[0];
    if (emblem.id === "initials") {
      const initial = (String(username || "").trim().slice(0, 1) || "A").toUpperCase();
      return `<span class="emblem-initials" style="font-size:${Math.max(9, Math.round(size * 0.6))}px">${escapeHtml(initial)}</span>`;
    }
    return `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${emblem.path}</svg>`;
  }

  function avatarMarkup(prefs = {}, size = 22, username = "") {
    if (prefs.photo) return `<img class="avatar-photo" src="${escapeHtml(prefs.photo)}" alt="">`;
    return emblemMarkup(prefs.emblem || "initials", size, username);
  }

  function fileToAvatar(file) {
    return new Promise((resolve, reject) => {
      if (!file || !file.type.startsWith("image/")) { reject(new Error("Choose an image file.")); return; }
      if (file.size > 12 * 1024 * 1024) { reject(new Error("Choose an image smaller than 12 MB.")); return; }
      const reader = new FileReader();
      reader.onerror = () => reject(new Error("Could not read that image."));
      reader.onload = () => {
        const image = new Image();
        image.onerror = () => reject(new Error("Could not decode that image."));
        image.onload = () => {
          const size = 256;
          const canvas = document.createElement("canvas");
          canvas.width = size;
          canvas.height = size;
          const context = canvas.getContext("2d");
          const scale = Math.max(size / image.width, size / image.height);
          const width = image.width * scale;
          const height = image.height * scale;
          context.drawImage(image, (size - width) / 2, (size - height) / 2, width, height);
          resolve(canvas.toDataURL("image/jpeg", 0.86));
        };
        image.src = String(reader.result);
      };
      reader.readAsDataURL(file);
    });
  }

  const iconPaths = {
    brand: '<path d="M5 19 12 4l7 15M8.1 12.3h7.8M9.8 16.1h4.4"/><circle cx="18.3" cy="6.5" r="1.4"/>',
    grid: '<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5"/>',
    tasks: '<path d="m5 7 1.7 1.7L9.5 6M12 7h7M5 14l1.7 1.7L9.5 13M12 14h7M5 20h14"/>',
    agents: '<circle cx="9" cy="8" r="3"/><path d="M3.5 19.5a5.5 5.5 0 0 1 11 0M16 5.5a3 3 0 0 1 0 5.8M17 14a4 4 0 0 1 3.5 4"/>',
    pulse: '<path d="M3 12h4l2.2-6 4.1 12 2.2-6H21"/>',
    sword: '<path d="m5 19 4.2-4.2M8.8 12.7 17 4.5l2.5-.5-.5 2.5-8.2 8.2M5 15l4 4M4 20l2-2"/><path d="m14 7 3 3"/>',
    shield: '<path d="M12 3 19 6v5.2c0 4.5-3 7.7-7 9.8-4-2.1-7-5.3-7-9.8V6l7-3Z"/><path d="m9 12 2 2 4-4"/>',
    clock: '<circle cx="12" cy="12" r="8.5"/><path d="M12 7v5l3.5 2"/>',
    settings: '<circle cx="12" cy="12" r="3"/><circle cx="12" cy="12" r="7"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.93 4.93l2.12 2.12M16.95 16.95l2.12 2.12M4.93 19.07l2.12-2.12M16.95 7.05l2.12-2.12"/>',
    folder: '<path d="M3.5 7.5h6l2 2H20a1.5 1.5 0 0 1 1.5 1.5v7a1.5 1.5 0 0 1-1.5 1.5H4a1.5 1.5 0 0 1-1.5-1.5v-9A1.5 1.5 0 0 1 4 7.5Z"/><path d="M2.8 11h18"/>',
    play: '<path d="m8 5 11 7-11 7V5Z" fill="currentColor" stroke="none"/>',
    pause: '<path d="M8 5h3v14H8zM15 5h3v14h-3z" fill="currentColor" stroke="none"/>',
    chat: '<path d="M20 11.5a7.5 7.5 0 0 1-8 7.5 8.7 8.7 0 0 1-3.6-.8L4 20l1.2-3.5A7.2 7.2 0 0 1 4 12c0-4.1 3.6-7.5 8-7.5s8 2.9 8 7Z"/><path d="M8 12h.01M12 12h.01M16 12h.01" stroke-width="2.5"/>',
    ops: '<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>',
    plus: '<path d="M12 5v14M5 12h14"/>',
    close: '<path d="m6 6 12 12M18 6 6 18"/>',
    chevron: '<path d="m9 18 6-6-6-6"/>',
    send: '<path d="m21 3-7.2 18-3.5-7.3L3 10.2 21 3Z"/><path d="M10.3 13.7 15 9"/>',
    check: '<path d="m5 12 4 4L19 6"/>',
    bolt: '<path d="m13 2-9 12h7l-1 8 10-13h-7l.5-7Z"/>',
    trash: '<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>',
    edit: '<path d="m4 16.5-.8 4.3 4.3-.8L19 8.5 15.5 5 4 16.5Z"/><path d="m13.5 7 3.5 3.5"/>',
    test: '<path d="M5 4h14M7 4v5l5 4 5-4V4M12 13v7M8 20h8"/>',
    alert: '<path d="m12 3 9 16H3l9-16Z"/><path d="M12 9v4M12 16h.01"/>',
    shieldCheck: '<path d="M12 3 19 6v5.2c0 4.5-3 7.7-7 9.8-4-2.1-7-5.3-7-9.8V6l7-3Z"/><path d="m9 12 2 2 4-4"/>',
    spark: '<path d="m12 3 1.7 5.3L19 10l-5.3 1.7L12 17l-1.7-5.3L5 10l5.3-1.7L12 3ZM19 16l.8 2.2L22 19l-2.2.8L19 22l-.8-2.2L16 19l2.2-.8L19 16Z"/>',
    arrow: '<path d="M5 12h14M13 6l6 6-6 6"/>',
    clockArrow: '<path d="M12 7v5l3 2M20 12a8 8 0 1 1-2.3-5.6M20 4v5h-5"/>',
    user: '<circle cx="12" cy="8" r="3.5"/><path d="M4.5 20a7.5 7.5 0 0 1 15 0"/>',
    database: '<ellipse cx="12" cy="5" rx="8" ry="3"/><path d="M4 5v7c0 1.7 3.6 3 8 3s8-1.3 8-3V5M4 12v7c0 1.7 3.6 3 8 3s8-1.3 8-3v-7"/>',
    search: '<circle cx="10.8" cy="10.8" r="6.8"/><path d="m16 16 4.5 4.5"/>',
    crown: '<path d="M4 18h16M4.5 8.5 8 12l4-7 4 7 3.5-3.5L18 18H6L4.5 8.5Z"/>',
    brain: '<path d="M9.5 4.5A3 3 0 0 0 6.6 8 3 3 0 0 0 5 13.5 3 3 0 0 0 8 18h1.5V4.5ZM14.5 4.5A3 3 0 0 1 17.4 8 3 3 0 0 1 19 13.5 3 3 0 0 1 16 18h-1.5V4.5Z"/><path d="M9.5 9h5M9.5 13h5"/>',
  };

  function icon(name, size = 17) {
    return `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${iconPaths[name] || iconPaths.spark}</svg>`;
  }

  function toast(message, error = false) {
    const root = $("#toast-root");
    const item = document.createElement("div");
    item.className = `toast${error ? " error" : ""}`;
    item.textContent = String(message);
    root.appendChild(item);
    window.setTimeout(() => item.remove(), 4200);
  }

  async function call(command, args = {}) {
    if (!invoke) throw new Error("Open Ascension Dreams in its native desktop window to use local IPC.");
    try {
      return await invoke(command, args);
    } catch (error) {
      throw new Error(typeof error === "string" ? error : error?.message || String(error));
    }
  }

  async function refreshSnapshot() {
    if (!invoke) return;
    try {
      const snap = await call("get_snapshot");
      const next = JSON.stringify(snap);
      if (next === state.lastSnapshotString) return;
      state.lastSnapshotString = next;
      state.snapshot = snap;
      scheduleRender();
    } catch (error) {
      // ignore snapshot refresh failures silently
    }
  }

  function scheduleRender() {
    if (state.renderScheduled) return;
    state.renderScheduled = true;
    window.requestAnimationFrame(() => {
      state.renderScheduled = false;
      renderApp();
    });
  }

  function renderApp() {
    if (!state.snapshot) return;
    const account = state.snapshot.user;
    if (!account) {
      $("#workspace").classList.add("hidden");
      $("#gate").classList.remove("hidden");
      renderGate();
      return;
    }
    $("#gate").classList.add("hidden");
    $("#workspace").classList.remove("hidden");
    renderTopbar();
    renderRail();
    renderView();
    renderDrawer();
  }

  function renderGate() {
    $("#gate").innerHTML = `<div class="gate-card">
      <div class="gate-brand"><span class="brand-mark">${icon("brand", 19)}</span><span>Ascension Dreams</span></div>
      <h1 class="gate-title">Create your profile</h1>
      <form id="gate-form" class="gate-form">
        <label><span class="field-label">Username</span><input class="field-input" name="username" maxlength="80" autocomplete="name" placeholder="Your name" required></label>
        <label><span class="field-label">Optional PIN</span><input class="field-input" name="pin" type="password" minlength="4" maxlength="128" autocomplete="new-password" placeholder="Leave blank for no PIN"></label>
        <button class="button-primary" type="submit">Open workspace ${icon("arrow", 15)}</button>
      </form>
    </div>`;
  }

  function renderTopbar() {
    const snapshot = state.snapshot;
    const user = snapshot.user;
    const running = snapshot.is_running;
    $("#topbar").innerHTML = `<div class="project-control" title="${escapeHtml(snapshot.project_path || "Select a project directory")}">
        ${icon("folder", 16)}<span class="project-path">${escapeHtml(snapshot.project_path || "Choose project folder")}</span>
        <button class="project-select" type="button" data-action="choose-project" aria-label="Select project folder">${icon("chevron", 15)}</button>
      </div>
      <button class="button-secondary" type="button" data-action="schedule-meeting">${icon("plus",14)}Schedule Meeting</button>
      <div class="top-spacer"></div>
      ${(() => { const m = (state.snapshot.scheduled_meetings || []).find((x) => x.status === "ready_to_join" || x.status === "in_call"); return m ? `<button class="run-button is-running" type="button" data-action="join-call" data-id="${escapeHtml(m.id)}">${icon("play",15)}Join Call</button>` : ""; })()}
      <button class="user-pill" type="button" data-view="profile" title="Open profile"><span class="user-avatar">${avatarMarkup(loadProfilePrefs(), 14, user.username)}</span><span class="user-name">${escapeHtml(user.username)}</span></button>
      <button class="icon-button drawer-button${state.opsDrawerOpen ? " is-open" : ""}" type="button" data-action="toggle-drawer" aria-label="Toggle Ops Manager" title="Ops Manager">${icon("ops", 16)}</button>
      <button class="run-button${running ? " is-running" : ""}" type="button" data-action="toggle-run">${icon(running ? "pause" : "play", 15)}${running ? "Pause" : "Run"}</button>`;
  }

  function renderRail() {
    $("#rail").innerHTML = navItems.map(([view, label, glyph], index) => `${index === 2 || index === 8 ? '<div class="rail-divider"></div>' : ""}<button class="rail-button${state.view === view ? " active" : ""}" type="button" data-view="${view}" aria-label="${label}" title="${label}">${icon(glyph, 19)}</button>`).join("");
  }

  function pageHeader(title, action = "") {
    return `<div class="page-header"><h1 class="page-title">${escapeHtml(title)}</h1><div class="page-actions">${action}</div></div>`;
  }

  function card(title, body, extraClass = "") {
    return `<section class="card ${extraClass}"><div class="card-title-row"><h2 class="card-title">${escapeHtml(title)}</h2></div>${body}</section>`;
  }

  function metricCard(label, value, glyph, foot = "") {
    return `<article class="card kpi-card"><div class="kpi-label"><span class="kpi-icon">${icon(glyph, 14)}</span>${escapeHtml(label)}</div><div class="kpi-value">${escapeHtml(value)}</div>${foot ? `<div class="kpi-foot">${escapeHtml(foot)}</div>` : ""}</article>`;
  }

  function stageLabel(stage) {
    return ({ "red-team": "Red", "blue-team": "Blue", "dev": "Dev", "qa": "QA", "plan": "Plan", "shipped": "Shipped" })[stage] || stage || "Plan";
  }

  function stageClass(stage) {
    return ({ "plan": "purple", "dev": "blue", "qa": "amber", "red-team": "red", "blue-team": "green", "shipped": "green" })[stage] || "";
  }

  function statusClass(status) {
    return ({ queued: "amber", in_progress: "blue", running: "blue", done: "green", failed: "red", interrupted: "red" })[status] || "";
  }

  function formatDate(value) {
    if (!value) return "—";
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return String(value);
    return date.toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  }

  function valueFor(snapshot, metric) {
    const now = Date.now();
    const cutoff = now - 60 * 60 * 1000;
    return (snapshot.telemetry || []).filter((point) => {
      const sampledAt = new Date(point.sampled_at).getTime();
      return point.metric === metric && point.value !== null && point.value !== undefined && Number.isFinite(Number(point.value)) && Number.isFinite(sampledAt) && sampledAt >= cutoff && sampledAt <= now;
    }).sort((a, b) => new Date(a.sampled_at) - new Date(b.sampled_at));
  }

  function runActivity(snapshot) {
    const bins = Array(18).fill(0);
    const now = Date.now();
    for (const run of snapshot.runs || []) {
      const timestamp = new Date(run.started_at).getTime();
      const elapsed = now - timestamp;
      if (!Number.isFinite(timestamp) || elapsed < 0 || elapsed > 60 * 60 * 1000) continue;
      const index = Math.min(bins.length - 1, Math.floor((60 * 60 * 1000 - elapsed) / (60 * 60 * 1000) * bins.length));
      bins[index] += 1;
    }
    return bins.map((value, index) => ({ sampled_at: index, value }));
  }

  function renderTaskRows(tasks, compact = false) {
    if (!tasks.length) return `<div class="empty-state"><div><strong>No tasks yet</strong>Create work and let the stage-matched agents pick it up.</div></div>`;
    const rows = tasks.slice(0, compact ? 6 : 200).map((task) => `<tr>
      <td class="task-title-cell">${escapeHtml(task.title)}${task.description ? `<div class="form-note">${escapeHtml(task.description.slice(0, 110))}${task.description.length > 110 ? "…" : ""}</div>` : ""}</td>
      <td><select class="stage-select" data-task-stage="${escapeHtml(task.id)}" aria-label="Stage for ${escapeHtml(task.title)}">${stageOptions.map(([value, label]) => `<option value="${value}"${task.stage === value ? " selected" : ""}>${label}</option>`).join("")}</select></td>
      <td><select class="stage-select" data-task-assignee="${escapeHtml(task.id)}" aria-label="Assignee for ${escapeHtml(task.title)}"><option value="">Auto assign</option>${(state.snapshot.agents || []).map((agent) => `<option value="${escapeHtml(agent.id)}"${task.assignee_id === agent.id ? " selected" : ""}>${escapeHtml(agent.name)}</option>`).join("")}</select></td>
      <td><span class="badge ${statusClass(task.status)}">${escapeHtml((task.status || "queued").replaceAll("_", " ").toUpperCase())}</span></td>
      <td><span class="badge">${escapeHtml(task.priority || "P2")}</span></td>
      ${compact ? "" : `<td class="mono">${escapeHtml((task.allowed_files || []).length.toString())} paths</td>`}
      <td><div class="form-row">${task.status === "failed" ? `<button type="button" class="icon-button" data-action="retry-task" data-id="${escapeHtml(task.id)}" aria-label="Retry task" title="Retry">${icon("clockArrow", 15)}</button>` : ""}<button type="button" class="icon-button" data-action="delete-task" data-id="${escapeHtml(task.id)}" aria-label="Delete task" title="Remove">${icon("trash", 15)}</button></div></td>
    </tr>`).join("");
    return `<div class="data-table-wrap"><table class="data-table"><thead><tr><th>Work item</th><th>Stage</th><th>Assignee</th><th>Status</th><th>Priority</th>${compact ? "" : "<th>Allowlist</th>"}<th></th></tr></thead><tbody>${rows}</tbody></table></div>`;
  }

  function renderBoard() {
    const snapshot = state.snapshot;
    const tasks = snapshot.tasks || [];
    const agents = snapshot.agents || [];
    const completed = tasks.filter((task) => task.status === "done").length;
    const queued = tasks.filter((task) => task.status === "queued").length;
    const busy = agents.filter((agent) => agent.state === "busy").length;
    const latency = valueFor(snapshot, "latency");
    const average = latency.length ? latency.reduce((sum, point) => sum + Number(point.value || 0), 0) / latency.length : 0;
    const averageLabel = latency.length ? `${Math.round(average)} ms` : "0 ms";
    const stageColors = ["#8FABD4", "#8FABD4", "#8FABD4", "#8FABD4", "#8FABD4", "#8FABD4"];
    const stageData = stageOptions.map(([stage, label], index) => ({ label, value: tasks.filter((task) => task.stage === stage).length, color: stageColors[index] }));
    const teamData = [
      { label: "Development", value: agents.filter((agent) => agent.team === "development").length, color: "#8FABD4" },
      { label: "Operations", value: agents.filter((agent) => ["operations", "product", "architecture", "security"].includes(agent.team)).length, color: "#8FABD4" },
      { label: "Quality", value: agents.filter((agent) => agent.team === "qa").length, color: "#8FABD4" },
      { label: "Red", value: agents.filter((agent) => agent.team === "red").length, color: "#8FABD4" },
      { label: "Blue", value: agents.filter((agent) => agent.team === "blue").length, color: "#8FABD4" },
    ];
    const threatData = [
      { label: "Red findings", value: (snapshot.threats || []).filter((threat) => threat.source.toLowerCase().startsWith("red")).length, color: "#8FABD4" },
      { label: "Blue findings", value: (snapshot.threats || []).filter((threat) => threat.source.toLowerCase().startsWith("blue")).length, color: "#8FABD4" },
    ];
    const action = `<button class="button-primary" type="button" data-action="new-task">${icon("plus", 15)}New task</button>`;
    const latencyChart = window.AscensionCharts.lineChart(latency, { label: "Provider latency over the last hour", unit: "ms" });
    const activityChart = window.AscensionCharts.lineChart(runActivity(snapshot), { label: "Run activity over the last hour", unit: "runs" });
    const chatList = (snapshot.chat || []).filter((message) => ["ops", "system"].includes(message.role)).slice(-3).reverse();
    return `<div class="content-inner">${pageHeader("Command Center", action)}
      <div class="kpi-grid">${metricCard("Agents", String(agents.length), "agents", busy ? `${busy} executing a task` : agents.length ? "Ready for assignment" : "Add a role preset to begin")}${metricCard("Queued work", String(queued), "tasks", "Stage-matched routing")}${metricCard("Completed", String(completed), "check", "Shipped tasks")}${metricCard("Avg latency", averageLabel, "pulse", `${latency.length} provider samples`)}</div>
      <div class="dashboard-grid">
        ${card("Provider latency", `<div class="chart-container">${latencyChart}</div>`, "chart-card")}
        ${card("Run activity", `<div class="chart-container">${activityChart}</div>`, "chart-card")}
      </div>
      <div class="dashboard-grid three">
        ${card("Task stage breakdown", window.AscensionCharts.donutChart(stageData, { label: "Tasks by stage" }))}
        ${card("Agent allocation", window.AscensionCharts.donutChart(teamData, { label: "Agents by team" }))}
        ${card("Red / Blue posture", window.AscensionCharts.donutChart(threatData, { label: "Red and Blue findings" }))}
      </div>
      <div class="dashboard-grid">
        ${card("Priority queue", renderTaskRows(tasks.filter((task) => task.status !== "done").slice(0, 7), true))}
        ${card("Ops feed", chatList.length ? `<div>${chatList.map((entry) => `<div class="chat-message ${entry.role === "system" ? "system" : ""}"><div class="chat-role">${escapeHtml(entry.role)}</div>${escapeHtml(entry.message)}</div>`).join("")}</div>` : `<div class="empty-state"><div><strong>Ops feed is clear</strong>Action notes and replies appear here.</div></div>`)}
      </div>
    </div>`;
  }

  function renderTasks() {
    const tasks = state.snapshot.tasks || [];
    const action = `<button class="button-primary" type="button" data-action="new-task">${icon("plus", 15)}New task</button>`;
    return `<div class="content-inner">${pageHeader("Tasks", action)}${card("Work queue", renderTaskRows(tasks))}</div>`;
  }

  function aiUnits() {
    return state.snapshot.ai_units || [];
  }

  function aiTeams() {
    return state.snapshot.teams || [];
  }

  function unitById(id) {
    return aiUnits().find((unit) => unit.id === id);
  }

  function teamNames() {
    const names = aiTeams().map((team) => team.name);
    aiUnits().forEach((unit) => { if (unit.team && !names.includes(unit.team)) names.push(unit.team); });
    return names;
  }

  function teamIcon(name) {
    const lower = String(name || "").toLowerCase();
    if (lower.includes("red")) return "sword";
    if (lower.includes("blue")) return "shield";
    return "agents";
  }

  function unitStatus(unit) {
    const status = unit.status || (unit.enabled ? "active" : "paused");
    const labels = {
      standby_ready: "STANDBY READY",
      quota_exhausted: "QUOTA OUT",
      cooldown: "COOLDOWN",
      paused: "PAUSED",
      error: "ERROR",
      active: "ACTIVE",
    };
    return { key: status, label: labels[status] || status.toUpperCase(), badge: status === "error" ? "red" : status === "paused" ? "amber" : status === "cooldown" || status === "quota_exhausted" ? "blue" : "green" };
  }

  function tierLabel(tier) {
    return ({ fast: "FAST", balanced: "BALANCED", heavy_reasoning: "HEAVY" })[tier] || "BALANCED";
  }

  function tierClass(tier) {
    return tier === "heavy_reasoning" ? "heavy" : tier === "fast" ? "fast" : "";
  }

  function renderTierBadge(tier) {
    return `<span class="badge tier-badge ${tierClass(tier)}" title="Capability tier">${tierLabel(tier)}</span>`;
  }

  function statValue(value, suffix = "") {
    if (value === null || value === undefined || value === "") return "—";
    return `${value}${suffix}`;
  }

  function renderAiCard(unit) {
    const status = unitStatus(unit);
    const requests = unit.requests_remaining !== null && unit.requests_remaining !== undefined ? `${unit.requests_remaining}/${unit.requests_limit ?? "—"}` : "—";
    const tokens = unit.tokens_remaining !== null && unit.tokens_remaining !== undefined ? `${unit.tokens_remaining}/${unit.tokens_limit ?? "—"}` : "—";
    const teamOptions = teamNames().map((name) => `<option value="${escapeHtml(name)}"${name === unit.team ? " selected" : ""}>${escapeHtml(name)}</option>`).join("");
    return `<article class="card ai-card" data-unit-card data-name="${escapeHtml(`${unit.name} ${unit.primary_model} ${unit.provider}`)}" data-provider="${escapeHtml(unit.provider)}" data-team="${escapeHtml(unit.team)}" data-status="${escapeHtml(status.key)}">
      <div class="ai-card-head">
        <div class="agent-identity">
          <span class="agent-mark">${icon(teamIcon(unit.team), 18)}</span>
          <div class="agent-identity-copy"><div class="agent-name">${escapeHtml(unit.name)}</div><div class="agent-role">${escapeHtml(unit.provider)} · ${escapeHtml(unit.agent_role || unit.routing_alias || "pool")}</div></div>
        </div>
        <div class="agent-meta" style="justify-content:flex-end">${status.key === "standby_ready" ? '<span class="badge standby-badge">STANDBY READY</span>' : ""}${unit.sub_role ? `<span class="badge tier-badge">${escapeHtml(String(unit.sub_role).replaceAll("_"," ").toUpperCase())}</span>` : ""}${renderTierBadge(unit.capability_tier)}<span class="badge ${status.badge}">${escapeHtml(status.label)}</span></div>
      </div>
      <div class="ai-key-line"><span class="mono ai-masked">${escapeHtml(unit.masked || "****")}</span><span class="badge">${escapeHtml(unit.team || "Unassigned")}</span></div>
      <div class="ai-model-grid">
        <div><span class="ai-label">Primary</span><div class="agent-model">${escapeHtml(unit.primary_model || "—")}</div></div>
        <div><span class="ai-label">Fallback</span><div class="agent-model">${escapeHtml(unit.fallback_model || "—")}</div></div>
      </div>
      <div class="ai-stats">
        <div class="ai-stat"><b>${escapeHtml(statValue(unit.latency_ms === null || unit.latency_ms === undefined ? null : Math.round(unit.latency_ms), " ms"))}</b><span>latency</span></div>
        <div class="ai-stat"><b>${escapeHtml(requests)}</b><span>requests</span></div>
        <div class="ai-stat"><b>${escapeHtml(tokens)}</b><span>tokens</span></div>
      </div>
      <div class="ai-actions">
        <button class="button-secondary" type="button" data-action="unit-test" data-id="${escapeHtml(unit.id)}">${icon("test", 14)}Test AI</button>
        <button class="button-secondary" type="button" data-action="unit-toggle" data-id="${escapeHtml(unit.id)}" data-enabled="${unit.enabled ? "true" : "false"}">${icon(unit.enabled ? "pause" : "play", 14)}${unit.enabled ? "Pause" : "Enable"}</button>
        <button class="button-secondary" type="button" data-action="unit-edit" data-id="${escapeHtml(unit.id)}">${icon("edit", 14)}Edit</button>
        <button class="button-quiet" type="button" data-action="unit-logs" data-id="${escapeHtml(unit.id)}">Logs</button>
        <select class="stage-select ai-team-select" data-unit-move="${escapeHtml(unit.id)}" aria-label="Move ${escapeHtml(unit.name)} to team">${teamOptions}</select>
      </div>
    </article>`;
  }

  function renderModeSwitch() {
    return `<div class="mode-switch" role="tablist" aria-label="Agent management mode">
      <button class="mode-tab${state.agentMode === "teams" ? " active" : ""}" type="button" data-action="agent-mode" data-mode="teams" role="tab" aria-selected="${state.agentMode === "teams"}">${icon("grid", 15)}Teams</button>
      <button class="mode-tab${state.agentMode === "solo" ? " active" : ""}" type="button" data-action="agent-mode" data-mode="solo" role="tab" aria-selected="${state.agentMode === "solo"}">${icon("agents", 15)}Solo</button>
    </div>`;
  }

  function renderTeamsGrid() {
    const teams = aiTeams();
    if (!teams.length) return `<div class="empty-state"><div><strong>No teams yet</strong>Create a team to start grouping your AIs.</div></div>`;
    const cards = teams.map((team) => {
      const health = team.total ? Math.round((team.active / team.total) * 100) : 0;
      return `<article class="card team-card" data-action="open-team" data-team="${escapeHtml(team.name)}" tabindex="0">
        <div class="ai-card-head">
          <div class="agent-identity"><span class="agent-mark">${icon(teamIcon(team.name), 18)}</span><div class="agent-identity-copy"><div class="agent-name">${escapeHtml(team.name)}</div><div class="agent-role">${escapeHtml(team.routing_strategy || "balanced")} routing</div></div></div>
          <span class="badge ${team.error ? "red" : "green"}">${team.active}/${team.total} active</span>
        </div>
        <p class="team-purpose">${escapeHtml(team.purpose || "No purpose set.")}</p>
        <div class="team-health"><div class="progress-track"><div class="progress-fill" style="width:${health}%"></div></div><span class="form-note">${health}% healthy${team.error ? ` · ${team.error} error` : ""}</span></div>
        <div class="team-card-foot"><span class="muted">${team.total} AI unit${team.total === 1 ? "" : "s"}</span><button class="button-quiet" type="button" data-action="rename-team" data-team="${escapeHtml(team.name)}">Rename</button></div>
      </article>`;
    }).join("");
    return `<div class="section-head"><h2 class="section-title">Teams</h2><button class="button-secondary" type="button" data-action="team-create">${icon("plus", 14)}New team</button></div><div class="team-grid">${cards}</div>`;
  }

  function renderTeamRoster(name) {
    const team = aiTeams().find((item) => item.name === name) || { name, purpose: "", routing_strategy: "balanced" };
    const members = aiUnits().filter((unit) => unit.team === name);
    const roster = members.length ? `<div class="ai-grid">${members.map(renderAiCard).join("")}</div>` : `<div class="empty-state"><div><strong>No AIs in ${escapeHtml(name)}</strong>Add an AI or move one here from the Solo roster.</div></div>`;
    const boundNote = name === "QA Team"
      ? (members.length > 3 ? `Scaled (${members.length})` : "3/3 Standard")
      : (name === "Red Team" || name === "Blue Team") ? "Bounds 3–5" : "";
    return `<div class="team-breadcrumb"><button class="button-quiet" type="button" data-action="team-back">← Back to Teams</button><span class="mono">/ ${escapeHtml(name)}</span></div>
      <div class="team-summary card"><div><h2 class="section-title">${escapeHtml(name)} ${boundNote ? `<span class="badge tier-badge">${escapeHtml(boundNote)}</span>` : ""}</h2><p class="team-purpose">${escapeHtml(team.purpose || "No purpose set.")}</p></div><div class="team-summary-stats"><div class="metric-tile"><div class="value">${members.filter((unit) => unit.status === "active").length}/${members.length}</div><div class="label">Active / total</div></div><div class="metric-tile"><div class="value">${escapeHtml(team.routing_strategy || "balanced")}</div><div class="label">Routing</div></div></div></div>
      ${roster}`;
  }

  function renderSoloRoster() {
    const units = aiUnits();
    const providers = [...new Set(units.map((unit) => unit.provider).filter(Boolean))].sort();
    const teams = [...new Set(units.map((unit) => unit.team).filter(Boolean))].sort();
    const providerOptions = providers.map((provider) => `<option value="${escapeHtml(provider)}">${escapeHtml(provider)}</option>`).join("");
    const teamOptions = teams.map((team) => `<option value="${escapeHtml(team)}">${escapeHtml(team)}</option>`).join("");
    const filters = `<div class="filter-bar">
      <label class="filter-search">${icon("search", 15)}<input class="field-input" id="solo-search" data-solo-search placeholder="Search by AI name, model, or provider" autocomplete="off"></label>
      <select class="field-select" data-solo-filter="provider" aria-label="Filter by provider"><option value="">All providers</option>${providerOptions}</select>
      <select class="field-select" data-solo-filter="team" aria-label="Filter by team"><option value="">All teams</option>${teamOptions}</select>
      <select class="field-select" data-solo-filter="status" aria-label="Filter by status"><option value="">All statuses</option><option value="active">Active</option><option value="paused">Paused</option><option value="error">Error</option><option value="cooldown">Cooldown</option></select>
      <span class="filter-count mono" id="solo-count">${units.length} AIs</span>
    </div>`;
    const roster = units.length ? `<div class="ai-grid" id="solo-roster">${units.map(renderAiCard).join("")}</div>` : "";
    return `${filters}${roster}<div class="empty-state${units.length ? " hidden" : ""}" id="solo-empty"><div><strong>No AI units found</strong>Import keys or add an AI to populate the solo roster.</div></div>`;
  }

  function renderAgents() {
    const solo = state.agentMode === "solo";
    const action = solo
      ? `<button class="button-primary" type="button" data-action="new-agent">${icon("plus", 15)}Add AI</button>`
      : state.selectedTeam
        ? `<button class="button-secondary" type="button" data-action="team-back">← Back to Teams</button><button class="button-primary" type="button" data-action="new-agent">${icon("plus", 15)}Add AI to Team</button>`
        : `<button class="button-primary" type="button" data-action="new-agent">${icon("plus", 15)}Add AI</button>`;
    let body;
    if (solo) body = renderSoloRoster();
    else if (state.selectedTeam) body = renderTeamRoster(state.selectedTeam);
    else body = renderTeamsGrid();
    return `<div class="content-inner">${pageHeader("Agents", action)}${renderModeSwitch()}${body}</div>`;
  }

  function renderTelemetry() {
    const snapshot = state.snapshot;
    const latency = valueFor(snapshot, "latency");
    const errors = valueFor(snapshot, "http_error");
    const requestSamples = snapshot.telemetry || [];
    const providerRows = (snapshot.provider_states || []).map((provider) => `<tr><td class="task-title-cell">${escapeHtml(provider.provider)}</td><td class="mono">${escapeHtml(provider.model)}</td><td>${provider.last_status ? `<span class="badge ${provider.last_status < 400 ? "green" : "red"}">${escapeHtml(provider.last_status)}</span>` : "—"}</td><td class="mono">${provider.requests_remaining ?? "—"} / ${provider.requests_limit ?? "—"}</td><td class="mono">${provider.tokens_remaining ?? "—"} / ${provider.tokens_limit ?? "—"}</td><td class="mono">${provider.cooldown_until > Date.now() / 1000 ? formatDate(new Date(provider.cooldown_until * 1000).toISOString()) : "Ready"}</td></tr>`).join("");
    return `<div class="content-inner">${pageHeader("Telemetry")}
      <div class="metrics-row"><div class="metric-tile"><div class="value">${latency.length}</div><div class="label">Latency samples</div></div><div class="metric-tile"><div class="value">${errors.length}</div><div class="label">HTTP errors</div></div><div class="metric-tile"><div class="value">${requestSamples.length}</div><div class="label">Recorded events</div></div></div>
      <div class="dashboard-grid">${card("Provider latency", `<div class="chart-container">${window.AscensionCharts.lineChart(latency, { label: "Provider response latency", unit: "ms" })}</div>`, "chart-card")}${card("HTTP error activity", `<div class="chart-container">${window.AscensionCharts.lineChart(errors, { label: "HTTP errors", unit: "events" })}</div>`, "chart-card")}</div>
      ${card("Provider quota and cooldowns", providerRows ? `<div class="data-table-wrap"><table class="data-table"><thead><tr><th>Provider</th><th>Model</th><th>HTTP</th><th>Requests</th><th>Tokens</th><th>Cooldown</th></tr></thead><tbody>${providerRows}</tbody></table></div>` : `<div class="empty-state"><div><strong>No provider telemetry</strong>Real requests add latency, status, and quota samples.</div></div>`)}
    </div>`;
  }

  function renderTeam(team) {
    const isRed = team === "red";
    const title = isRed ? "Red Team" : "Blue Team";
    const findings = (state.snapshot.threats || []).filter((threat) => threat.source.toLowerCase().startsWith(isRed ? "red" : "blue"));
    const content = findings.length ? findings.map((threat) => `<article class="finding-card"><span class="badge ${threat.severity === "critical" || threat.severity === "high" ? "red" : threat.severity === "medium" ? "amber" : "blue"}">${escapeHtml(threat.severity.toUpperCase())}</span><div><div class="finding-title">${escapeHtml(threat.title)}</div><div class="finding-desc">${escapeHtml(threat.description)}</div><div class="form-note mono" style="margin-top:6px">${escapeHtml(threat.target)} · ${escapeHtml(threat.source)}</div></div><time class="timestamp">${escapeHtml(formatDate(threat.created_at))}</time></article>`).join("") : `<div class="empty-state"><div><strong>No ${isRed ? "Red" : "Blue"} findings</strong>Verified findings are stored locally after agent runs.</div></div>`;
    return `<div class="content-inner">${pageHeader(title)}${card("Findings", content)}</div>`;
  }

  function renderRuns() {
    const runs = state.snapshot.runs || [];
    const rows = runs.length ? `<div class="data-table-wrap"><table class="data-table"><thead><tr><th>State</th><th>Task</th><th>Agent</th><th>Summary</th><th>Started</th><th>Finished</th></tr></thead><tbody>${runs.map((run) => `<tr><td><span class="badge ${statusClass(run.state)}">${escapeHtml(run.state.toUpperCase())}</span></td><td class="mono">${escapeHtml(run.task_id.slice(0, 8))}</td><td>${escapeHtml(run.agent_id)}</td><td>${escapeHtml(run.summary || run.error || "—")}</td><td class="mono">${escapeHtml(formatDate(run.started_at))}</td><td class="mono">${escapeHtml(formatDate(run.finished_at))}</td></tr>`).join("")}</tbody></table></div>` : `<div class="empty-state"><div><strong>No runs recorded</strong>The activity chart remains ready for the first run.</div></div>`;
    return `<div class="content-inner content-stack">${pageHeader("Runs")}${card("Run activity", `<div class="chart-container">${window.AscensionCharts.lineChart(runActivity(state.snapshot), { label: "Run activity over the last hour", unit: "runs" })}</div>`, "chart-card")}${card("Run history", rows)}</div>`;
  }

  function renderProfile() {
    const snapshot = state.snapshot;
    const user = snapshot.user;
    const prefs = loadProfilePrefs();
    const emblem = profileEmblems.some((item) => item.id === prefs.emblem) ? prefs.emblem : "initials";
    const role = prefs.role || user.title || "Founder";
    const bio = prefs.bio || "";
    const autoLogin = prefs.autoLogin !== false;
    const tasks = snapshot.tasks || [];
    const shipped = tasks.filter((task) => task.stage === "shipped" || task.status === "done").length;
    const runs = (snapshot.runs || []).length;
    const activeAgents = (snapshot.agents || []).length;
    const findings = (snapshot.threats || []).length;
    const emblemOptions = profileEmblems.map((item) => `<button type="button" class="emblem-option${item.id === emblem ? " active" : ""}" data-action="select-emblem" data-emblem="${item.id}" aria-label="${escapeHtml(item.label)}" title="${escapeHtml(item.label)}">${emblemMarkup(item.id, 22, user.username)}</button>`).join("");
    return `<div class="content-inner">
      <div class="page-header"><h1 class="page-title">Profile</h1><div class="page-actions"><span class="badge">Local account</span></div></div>
      <div class="profile-grid">
        <section class="card profile-card">
          <div class="profile-hero">
            <span class="profile-emblem" id="profile-emblem">${avatarMarkup(prefs, 34, user.username)}</span>
            <div class="profile-hero-copy"><div class="profile-name">${escapeHtml(user.username)}</div><div class="profile-role">${escapeHtml(role)}</div><div class="form-note">${escapeHtml(user.title || "Founder")} · Ascension Dreams</div></div>
          </div>
          <form id="profile-form" class="form-stack">
            <div><span class="field-label">Profile photo</span>
              <div class="form-row profile-photo-row">
                <button class="button-secondary" type="button" data-action="upload-photo">${icon("plus", 14)}Upload photo</button>
                ${prefs.photo ? `<button class="button-danger" type="button" data-action="remove-photo">${icon("trash", 14)}Remove photo</button>` : ""}
                <input type="file" id="avatar-upload" accept="image/*" hidden>
              </div>
              <div class="form-note">Photos are center-cropped to 256×256 and stored only on this device.${prefs.photo ? " Your custom photo overrides the emblem until removed." : ""}</div>
            </div>
            <div><span class="field-label">Avatar emblem</span><div class="emblem-picker">${emblemOptions}</div></div>
            <input type="hidden" name="emblem" value="${emblem}">
            <div class="form-grid">
              <label><span class="field-label">Username</span><input class="field-input" name="username" maxlength="80" value="${escapeHtml(user.username)}" required></label>
              <label><span class="field-label">Role</span><input class="field-input" name="role" maxlength="80" value="${escapeHtml(role)}"></label>
            </div>
            <label><span class="field-label">Title</span><input class="field-input" name="title" maxlength="80" value="${escapeHtml(user.title || "Founder")}" required></label>
            <label><span class="field-label">Bio</span><textarea class="field-textarea" name="bio" maxlength="400" placeholder="Short operating note or focus area">${escapeHtml(bio)}</textarea></label>
            <div class="form-row"><button class="button-primary" type="submit">Save profile</button></div>
          </form>
        </section>
        <div class="profile-side">
          <section class="card"><div class="card-title-row"><h2 class="card-title">Activity</h2></div>
            <div class="profile-stats">
              <div class="metric-tile"><div class="value">${shipped}</div><div class="label">Tasks shipped</div></div>
              <div class="metric-tile"><div class="value">${runs}</div><div class="label">Total runs</div></div>
              <div class="metric-tile"><div class="value">${activeAgents}</div><div class="label">Active agents</div></div>
              <div class="metric-tile"><div class="value">${findings}</div><div class="label">Security findings</div></div>
            </div>
          </section>
          <section class="card"><div class="card-title-row"><h2 class="card-title">Access &amp; Security</h2></div>
            <form id="security-form" class="form-stack">
              <label class="priority-toggle"><input type="checkbox" name="auto_login"${autoLogin ? " checked" : ""}> Automatic sign-in on launch</label>
              <label><span class="field-label">${user.has_passcode ? "Change PIN" : "Set PIN"}</span><input class="field-input" type="password" name="pin" minlength="4" maxlength="128" autocomplete="new-password" placeholder="${user.has_passcode ? "Leave blank to keep current PIN" : "Optional 4+ character PIN"}"></label>
              ${user.has_passcode ? `<label class="priority-toggle"><input type="checkbox" name="clear_pin"> Remove the stored PIN</label>` : ""}
              <label><span class="field-label">Default workspace path</span><div class="form-row"><input class="field-input mono grow" value="${escapeHtml(snapshot.project_path || "")}" readonly placeholder="No project selected"><button class="icon-button" type="button" data-action="choose-project" aria-label="Choose project folder">${icon("folder", 15)}</button></div></label>
              <div class="form-row"><button class="button-primary" type="submit">Save security</button><button class="button-danger" type="button" data-action="reset-profile">Reset profile</button></div>
            </form>
          </section>
        </div>
      </div>
    </div>`;
  }

  function renderSettings() {
    const snapshot = state.snapshot;
    return `<div class="content-inner">${pageHeader("Settings")}
      <div class="settings-grid">
        <section class="card setting-section"><div class="card-title-row"><h2 class="card-title">Project workspace</h2></div>
          <form id="project-form" class="form-stack">
            <label><span class="field-label">Project path</span><div class="form-row"><input class="field-input grow" name="path" value="${escapeHtml(snapshot.project_path)}" data-preserve="settings-project-path" required><button class="icon-button" type="button" data-action="choose-project" aria-label="Choose project folder">${icon("folder", 15)}</button></div></label>
            <label><span class="field-label">Local target URL · loopback HEAD only</span><input class="field-input mono" name="target_url" value="${escapeHtml(snapshot.target_url)}" placeholder="http://127.0.0.1:3000"></label>
            <button class="button-secondary" type="submit">Save workspace</button>
          </form>
        </section>
        <section class="card setting-section"><div class="card-title-row"><h2 class="card-title">Local storage</h2></div>
          <div class="form-stack"><div class="form-row"><span class="kpi-icon">${icon("database", 14)}</span><span>SQLite · WAL · synchronous NORMAL</span></div><div class="form-note">API keys are stored locally in SQLite. Keep this device account private.</div><div class="form-note">Profile reset removes only the username and PIN. Tasks, agents, and history remain on disk.</div></div>
        </section>
      </div>
    </div>`;
  }

  function sharedTodoRows(todos, limit = 8) {
    const rows = (todos || []).slice(0, limit);
    if (!rows.length) return `<div class="empty-state"><div><strong>No shared TODOs</strong>Add work to the company board from here or from your Manager.</div></div>`;
    return rows.map((todo) => `<div class="todo-row">
      <div class="todo-row-head"><div class="todo-title">${escapeHtml(todo.title || "Untitled work")}</div><span class="badge">P${escapeHtml(todo.priority ?? 3)}</span></div>
      <div class="todo-meta"><span class="badge tier-badge">${escapeHtml((todo.assigned_team || "Dev").toUpperCase())}</span><span class="badge ${todo.status === "done" ? "green" : todo.status === "failed" || todo.status === "blocked" ? "red" : "blue"}">${escapeHtml((todo.status || "pending").replaceAll("_", " ").toUpperCase())}</span><span class="badge">${escapeHtml((todo.complexity || "medium").replaceAll("_", " ").toUpperCase())}</span>${todo.attempt_count > 0 ? `<span class="form-note">${escapeHtml(todo.attempt_count)} attempt(s)</span>` : ""}</div>
      ${todo.last_error ? `<div class="form-note">${escapeHtml(String(todo.last_error).slice(0, 140))}</div>` : ""}
      <div class="todo-actions">
        <select class="stage-select" data-todo-status="${escapeHtml(todo.id)}" aria-label="Status for ${escapeHtml(todo.title)}">${todoStatuses.map((status) => `<option value="${status}"${todo.status === status ? " selected" : ""}>${status.replaceAll("_", " ")}</option>`).join("")}</select>
        <button class="button-quiet" type="button" data-action="todo-escalate" data-id="${escapeHtml(todo.id)}" title="Escalate to a heavy-reasoning AI">Escalate</button>
        <button class="button-quiet" type="button" data-action="todo-delete" data-id="${escapeHtml(todo.id)}" title="Delete TODO">${icon("trash", 13)}</button>
      </div>
    </div>`).join("");
  }

  function renderManagerMessage(entry) {
    if (entry.role === "tool") {
      const calls = entry.tool_calls || [];
      const results = entry.tool_results || [];
      const pills = calls.length
        ? calls.map((call, index) => {
            const result = results[index]?.result || "";
            const ok = !String(result).includes('"ok\":false');
            return `<details><summary class="tool-pill${ok ? "" : " failed"}">${escapeHtml(call.name || "tool")}</summary><pre class="tool-result">${escapeHtml(result || "no output")}</pre></details>`;
          }).join("")
        : `<span class="tool-pill">${escapeHtml(entry.content || "tool")}</span>`;
      return `<article class="manager-msg tool"><div class="role">Tool execution</div><div class="tool-stack">${pills}</div><div class="time">${escapeHtml(formatDate(entry.created_at))}</div></article>`;
    }
    const role = entry.role === "user" ? "You" : entry.role === "system" ? "System" : "Manager";
    return `<article class="manager-msg ${entry.role === "user" ? "user" : ""}"><div class="role">${role}</div><div class="body">${escapeHtml(entry.content || "")}</div><div class="time">${escapeHtml(formatDate(entry.created_at))}</div></article>`;
  }

  function renderManager() {
    const snapshot = state.snapshot;
    const settings = snapshot.manager_settings || {};
    const units = aiUnits();
    const fleet = snapshot.fleet || {};
    const todos = snapshot.shared_todos || [];
    const hdd = snapshot.manager_hdd || [];
    const degraded = (fleet.cooldown || 0) + (fleet.quota_exhausted || 0);
    const slotOptions = units.length
      ? units.map((unit) => `<option value="${escapeHtml(unit.id)}"${settings.ai_key_id === unit.id ? " selected" : ""}>${escapeHtml(unit.name)} · ${tierLabel(unit.capability_tier)} · ${escapeHtml(unitStatus(unit).label)}</option>`).join("")
      : `<option value="">No AI slots available</option>`;
    const stateLabel = (snapshot.manager_state || "IDLE").toUpperCase();
    const hddRows = hdd.length
      ? hdd.slice(0, 8).map((entry) => `<div class="hdd-row"><div class="hdd-cat">${escapeHtml(entry.category)}</div><div class="hdd-key">${escapeHtml(entry.key)} <span class="muted">· importance ${escapeHtml(entry.importance)}</span></div><div class="hdd-content">${escapeHtml(entry.content)}</div><div class="todo-actions"><button class="button-quiet" type="button" data-action="hdd-delete" data-id="${escapeHtml(entry.id)}">Delete</button></div></div>`).join("")
      : `<div class="form-note">Nothing remembered yet. Your Manager writes durable facts here automatically.</div>`;
    const opsRows = (snapshot.manager_tool_feed || []).slice(-12).reverse().map((entry) => `<details><summary class="tool-pill">${escapeHtml(entry.name || "tool")}</summary><pre class="tool-result">${escapeHtml(JSON.stringify(entry, null, 2))}</pre></details>`).join("") || `<div class="form-note">No tool calls yet.</div>`;
    const headerAction = `<select class="field-select" data-manager-slot aria-label="Manager AI slot" style="max-width:280px"><option value="">${settings.ai_key_id ? "Auto (heavy reasoning)" : "Auto (heavy reasoning)"}</option>${slotOptions}</select><button class="button-quiet" type="button" data-action="manager-clear" title="Clear conversation">${icon("trash", 14)}Clear</button>`;
    return `<div class="content-inner">${pageHeader("Manager", headerAction)}
      <div class="manager-layout">
        <section class="card manager-chat-card">
          <div class="manager-chat-head"><div class="drawer-title">${icon("crown", 16)}${escapeHtml(settings.display_name || "Right-Hand Man")}</div><span class="badge">${stateLabel}</span></div>
          <div class="manager-chat-scroll" id="manager-feed">
            <div class="empty-state"><div><strong>Executive Operations &amp; Context</strong>Live state, context inspector, and tool feed below.</div></div>
            <div class="manager-drawer">
              ${card("Live State Banner", `<div class="pulse-grid"><div class="pulse-tile"><b>${escapeHtml(stateLabel)}</b><span>Manager state</span></div><div class="pulse-tile"><b>${escapeHtml(settings.ai_key_id ? "pinned" : "auto")}</b><span>Model/provider</span></div><div class="pulse-tile"><b>${escapeHtml(snapshot.active_directive || "none")}</b><span>Active directive</span></div></div>`)}
              ${card("Currently Looking At", `<div class="workspace-pill">${icon("folder", 13)}<span>${escapeHtml(snapshot.project_path || "No workspace selected")}</span></div><div class="form-note" style="margin-top:8px">Active files: ${escapeHtml((snapshot.active_files || []).join(", ") || "none")}</div><div class="form-note">Shared TODO in focus: ${escapeHtml((snapshot.focused_todo_id || "none"))}</div><pre class="prompt-block">${escapeHtml(snapshot.active_manifest_summary || "No compiled manifest yet")}</pre>`)}
              ${card("Real-Time Operations &amp; Watchdog Feed", `<div class="tool-stack">${opsRows}</div>`)}
            </div>
          </div>
        </section>
        <aside class="manager-drawer">
          ${card("Live company pulse", `<div class="pulse-grid"><div class="pulse-tile"><b>${escapeHtml(fleet.active ?? 0)}</b><span>Active in teams</span></div><div class="pulse-tile"><b>${escapeHtml(fleet.standby_ready ?? 0)}</b><span>Standby reserve</span></div><div class="pulse-tile"><b>${escapeHtml(degraded)}</b><span>Cooldown / quota</span></div></div><div class="form-note" style="margin-top:8px">${escapeHtml(fleet.total ?? units.length)} total slots · ${escapeHtml(fleet.paused ?? 0)} paused · ${escapeHtml(fleet.error ?? 0)} error${(snapshot.incidents || []).length ? ` · ${(snapshot.incidents || []).length} incident(s) logged` : ""}</div><div class="todo-actions" style="margin-top:10px">${["Dev", "QA", "Plan"].map((team) => `<button class="button-quiet" type="button" data-action="wake-standby" data-team="${team}">${icon("bolt", 13)}Wake into ${team}</button>`).join("")}</div>`)}
          ${card("Active workspace", `<div class="workspace-pill">${icon("folder", 13)}<span>${escapeHtml(snapshot.project_path || "No workspace selected")}</span></div><div class="todo-actions" style="margin-top:9px"><button class="button-secondary" type="button" data-action="choose-project">${icon("folder", 14)}Change</button><button class="button-quiet" type="button" data-view="brain">Open brain</button></div>`)}
          ${card(`Shared TODO queue (${todos.length})`, sharedTodoRows(todos, 6))}
          ${card("Manager HDD", `<div class="form-note" style="margin-bottom:6px">Persistent memory · SQLite + ${escapeHtml("~/.local/share/com.ascension.dreams/manager_hdd")}</div>${hddRows}<form id="hdd-form" class="form-stack" style="margin-top:10px"><div class="form-grid"><label><span class="field-label">Category</span><select class="field-select" name="category"><option value="user_profile">User profile</option><option value="preferences">Preferences</option><option value="project_notes">Project notes</option><option value="decisions">Decisions</option><option value="incident_log">Incident log</option><option value="standing_orders">Standing orders</option></select></label><label><span class="field-label">Key</span><input class="field-input" name="key" maxlength="160" placeholder="e.g. ui_palette" required></label></div><label><span class="field-label">Content</span><textarea class="field-textarea" name="content" maxlength="20000" placeholder="Durable fact your Manager should always know" required></textarea></label><button class="button-secondary" type="submit">${icon("plus", 13)}Save to HDD</button></form>`)}
        </aside>
      </div>
    </div>`;
  }

  function brainTabBar() {
    return `<div class="brain-tabs">${brainTabs.map(([id, label]) => `<button class="brain-tab${state.brainTab === id ? " active" : ""}" type="button" data-action="brain-tab" data-tab="${id}">${escapeHtml(label)}</button>`).join("")}</div>`;
  }

  function renderProjectBrain() {
    const snapshot = state.snapshot;
    const memory = snapshot.workspace_memory || { project_name: "", project_summary: "", hard_guardrails: "" };
    const todos = snapshot.shared_todos || [];
    const memoryCard = `<section class="card"><div class="card-title-row"><h2 class="card-title">Project brain</h2><button class="button-secondary" type="button" data-action="scan-brain">${icon("bolt", 14)}Auto-Scan Repo</button></div>
      <form id="brain-memory-form" class="form-stack">
        <label><span class="field-label">Project name</span><input class="field-input" name="project_name" maxlength="120" value="${escapeHtml(memory.project_name || "")}" placeholder="Ascension Dreams"></label>
        <label><span class="field-label">Project summary · architecture, tech stack, entry points, build/test commands</span><textarea class="field-textarea" name="project_summary" maxlength="24000" placeholder="Run Auto-Scan Repo to draft this">${escapeHtml(memory.project_summary || "")}</textarea></label>
        <label><span class="field-label">Hard guardrails · protected files, palette invariants, forbidden patterns</span><textarea class="field-textarea" name="hard_guardrails" maxlength="16000" placeholder="- Never touch credentials rows
- UI palette is exactly five colors">${escapeHtml(memory.hard_guardrails || "")}</textarea></label>
        <div class="todo-actions"><button class="button-primary" type="submit">Save brain</button><span class="form-note">Updated ${escapeHtml(formatDate(memory.updated_at))}</span></div>
      </form>
    </section>`;
    const todoCard = `<section class="card"><div class="card-title-row"><h2 class="card-title">Shared TODOs (${todos.length})</h2></div>${sharedTodoRows(todos, 12)}
      <form id="todo-form" class="form-stack" style="margin-top:13px;padding-top:13px;border-top:1px solid #2F4A63">
        <label><span class="field-label">Title</span><input class="field-input" name="title" maxlength="180" placeholder="Outcome to achieve" required></label>
        <label><span class="field-label">Acceptance criteria</span><textarea class="field-textarea" name="description" maxlength="20000" placeholder="What must be true when this is done?"></textarea></label>
        <div class="form-grid"><label><span class="field-label">Team</span><select class="field-select" name="assigned_team">${teamOptions.map((team) => `<option value="${team}">${team}</option>`).join("")}</select></label><label><span class="field-label">Priority</span><select class="field-select" name="priority"><option value="1">P1</option><option value="2">P2</option><option value="3" selected>P3</option><option value="4">P4</option><option value="5">P5</option></select></label></div>
        <div class="form-grid"><label><span class="field-label">Complexity</span><select class="field-select" name="complexity"><option value="small">Small</option><option value="medium" selected>Medium</option><option value="hard_bug">Hard bug</option></select></label><label><span class="field-label">Verification command</span><input class="field-input mono" name="verification_cmd" maxlength="400" placeholder="cd src-tauri && cargo test"></label></div>
        <label><span class="field-label">Target files · one per line</span><textarea class="field-textarea mono" name="target_files" placeholder="src-tauri/src/main.rs"></textarea></label>
        <button class="button-secondary" type="submit">${icon("plus", 13)}Add TODO</button>
      </form>
    </section>`;
    return `<div class="brain-grid"><div class="brain-stack">${memoryCard}</div><div class="brain-stack">${todoCard}</div></div>`;
  }

  function renderTeamBrains() {
    const profiles = state.snapshot.team_profiles || [];
    const names = [...new Set([...teamOptions, ...profiles.map((profile) => profile.team_id)])];
    const selected = names.includes(state.brainTeam) ? state.brainTeam : names[0];
    const profile = profiles.find((item) => item.team_id === selected) || { team_id: selected, role_mission: "", system_persona: "", guardrail_rules: "", allowed_capabilities: [], preferred_tier: "balanced" };
    const capabilities = ["read_repo", "write_patch", "run_check", "security_audit", "goose_research"];
    const picker = `<div class="team-pick-list">${names.map((name) => `<button class="team-pick${name === selected ? " active" : ""}" type="button" data-action="brain-team" data-team="${escapeHtml(name)}">${escapeHtml(name)}</button>`).join("")}</div>`;
    return `<section class="card">${picker}
      <form id="team-brain-form" class="form-stack">
        <input type="hidden" name="team_id" value="${escapeHtml(selected)}">
        <label><span class="field-label">Mission · what ${escapeHtml(selected)} owns</span><textarea class="field-textarea" name="role_mission" maxlength="4000" placeholder="What this team is responsible for">${escapeHtml(profile.role_mission || "")}</textarea></label>
        <label><span class="field-label">System persona · how these AIs think, format output, and use tools</span><textarea class="field-textarea" name="system_persona" maxlength="12000" placeholder="Inherited automatically by every AI dropped into this team">${escapeHtml(profile.system_persona || "")}</textarea></label>
        <label><span class="field-label">Team guardrails</span><textarea class="field-textarea" name="guardrail_rules" maxlength="8000" placeholder="Constraints specific to this team">${escapeHtml(profile.guardrail_rules || "")}</textarea></label>
        <div><span class="field-label">Allowed capabilities</span><div class="check-grid">${capabilities.map((capability) => `<label class="check-line"><input type="checkbox" name="capability" value="${capability}"${(profile.allowed_capabilities || []).includes(capability) ? " checked" : ""}>${capability.replaceAll("_", " ")}</label>`).join("")}</div></div>
        <label><span class="field-label">Preferred reasoning tier for standby picks</span><select class="field-select" name="preferred_tier"><option value="fast"${profile.preferred_tier === "fast" ? " selected" : ""}>Fast</option><option value="balanced"${profile.preferred_tier === "balanced" ? " selected" : ""}>Balanced</option><option value="heavy_reasoning"${profile.preferred_tier === "heavy_reasoning" ? " selected" : ""}>Heavy reasoning</option></select></label>
        <div class="todo-actions"><button class="button-primary" type="submit">Save team brain</button><button class="button-quiet" type="button" data-action="wake-standby" data-team="${escapeHtml(selected)}">${icon("bolt", 13)}Wake standby</button></div>
      </form>
    </section>`;
  }

  function renderRulesAndSkills() {
    const injections = state.snapshot.injections || [];
    const skills = state.snapshot.skills || [];
    const rows = injections.length
      ? injections.map((injection) => `<div class="injection-row"><div class="injection-head"><div class="injection-title">${escapeHtml(injection.title)}</div><div class="todo-actions"><span class="badge tier-badge">${escapeHtml(injection.scope.toUpperCase())}${injection.target_id ? ` · ${escapeHtml(injection.target_id)}` : ""}</span><span class="badge">P${escapeHtml(injection.priority)}</span><button class="button-quiet" type="button" data-action="injection-toggle" data-id="${escapeHtml(injection.id)}" data-enabled="${injection.enabled ? "true" : "false"}">${injection.enabled ? "Disable" : "Enable"}</button><button class="button-quiet" type="button" data-action="injection-delete" data-id="${escapeHtml(injection.id)}">${icon("trash", 13)}</button></div></div><div class="injection-body">${escapeHtml(injection.content)}</div></div>`).join("")
      : `<div class="form-note">No standing rules yet. Global rules apply everywhere; workspace and team rules stack on top.</div>`;
    const skillRows = skills.length
      ? skills.map((skill) => `<div class="skill-row"><div><div class="todo-title">${escapeHtml(skill.label)}${skill.pinned ? ' <span class="badge standby-badge">PINNED</span>' : ""}</div><div class="skill-path">${escapeHtml(skill.path)}</div></div><button class="button-quiet" type="button" data-action="skill-pin" data-path="${escapeHtml(skill.path)}" data-pinned="${skill.pinned ? "true" : "false"}">${skill.pinned ? "Unpin" : "Pin"}</button></div>`).join("")
      : `<div class="form-note">No playbooks found. Add Markdown files under .ascension/skills/ or .agents/skills/*/SKILL.md.</div>`;
    return `<div class="brain-grid">
      <section class="card"><div class="card-title-row"><h2 class="card-title">Standing rules &amp; injections</h2></div>${rows}
        <form id="injection-form" class="form-stack" style="margin-top:13px;padding-top:13px;border-top:1px solid #2F4A63">
          <div class="form-grid"><label><span class="field-label">Scope</span><select class="field-select" name="scope"><option value="global">Global</option><option value="workspace">Workspace</option><option value="team">Team</option></select></label><label><span class="field-label">Target · workspace path or team</span><input class="field-input" name="target_id" maxlength="400" placeholder="Dev, or leave blank for global"></label></div>
          <div class="form-grid"><label><span class="field-label">Title</span><input class="field-input" name="title" maxlength="160" required placeholder="e.g. Never rename the vault column"></label><label><span class="field-label">Priority · 1 = highest</span><input class="field-input" name="priority" type="number" min="1" max="100" value="50"></label></div>
          <label><span class="field-label">Rule content</span><textarea class="field-textarea" name="content" maxlength="20000" required></textarea></label>
          <button class="button-secondary" type="submit">${icon("plus", 13)}Add standing rule</button>
        </form>
      </section>
      <section class="card"><div class="card-title-row"><h2 class="card-title">Skill playbooks</h2></div>${skillRows}</section>
    </div>`;
  }

  function renderPromptXray() {
    const manifests = state.snapshot.manifests || [];
    const rows = manifests.length
      ? manifests.map((manifest) => `<div class="xray-row"><div><div class="todo-title">${escapeHtml(manifest.team_id || "agent")} · ${escapeHtml(String(manifest.task_id || "manual run").slice(0, 8))}</div><div class="skill-path">${escapeHtml(manifest.ai_id || "unknown AI")} · ${escapeHtml(manifest.total_chars)} chars · ${escapeHtml(formatDate(manifest.created_at))}</div></div><button class="button-secondary" type="button" data-action="xray-open" data-id="${escapeHtml(manifest.id)}">Inspect</button></div>`).join("")
      : `<div class="empty-state"><div><strong>No compiled prompts yet</strong>Run a task or message your Manager, then inspect the exact four-layer prompt here.</div></div>`;
    return `<section class="card"><div class="card-title-row"><h2 class="card-title">Prompt X-Ray</h2><span class="form-note">${manifests.length} recent run(s)</span></div>${rows}</section>`;
  }

  function renderBrain() {
    const bodies = { project: renderProjectBrain, teams: renderTeamBrains, rules: renderRulesAndSkills, xray: renderPromptXray };
    const body = (bodies[state.brainTab] || renderProjectBrain)();
    const action = `<button class="button-secondary" type="button" data-action="scan-brain">${icon("bolt", 14)}Auto-Scan Repo</button>`;
    return `<div class="content-inner">${pageHeader("Injections & Brain", action)}${brainTabBar()}${body}</div>`;
  }

  function openXray(id) {
    const manifest = (state.snapshot.manifests || []).find((item) => item.id === id);
    if (!manifest) { toast("That manifest is no longer available.", true); return; }
    let layers = [];
    try { layers = JSON.parse(manifest.layers_summary_json || "[]"); } catch (error) { layers = []; }
    const layerRows = layers.map((layer) => `<div class="xray-layer"><b>Layer ${escapeHtml(layer.layer)} · ${escapeHtml(layer.title)}</b><span>${escapeHtml(layer.chars)} chars${layer.truncated ? " · truncated" : ""}</span></div>`).join("");
    const body = `<div class="form-stack">
      <div class="agent-meta"><span class="badge tier-badge">${escapeHtml(manifest.team_id || "agent")}</span><span class="badge">${escapeHtml(manifest.total_chars)} total chars</span><span class="badge">${escapeHtml(formatDate(manifest.created_at))}</span></div>
      <div class="form-stack">${layerRows || '<div class="form-note">No layer summary recorded.</div>'}</div>
      <details open><summary class="field-label">Compiled system prompt</summary><pre class="prompt-block">${escapeHtml(manifest.compiled_system_prompt || "")}</pre></details>
      <details><summary class="field-label">Compiled user context</summary><pre class="prompt-block">${escapeHtml(manifest.compiled_user_context || "")}</pre></details>
    </div>`;
    renderModal(`Prompt X-Ray · ${manifest.team_id || "agent"}`, body, `<button type="button" class="button-secondary" data-action="close-modal">Close</button>`);
  }

  function renderView() {
    const content = $("#content");
    switch (state.view) {
      case "manager":
        content.innerHTML = renderManager();
        { const feed = $("#manager-feed"); if (feed) feed.scrollTop = feed.scrollHeight; }
        break;
      case "brain": content.innerHTML = renderBrain(); break;
      case "tasks": content.innerHTML = renderTasks(); break;
      case "agents": content.innerHTML = renderAgents(); break;
      case "telemetry": content.innerHTML = renderTelemetry(); break;
      case "red": content.innerHTML = renderTeam("red"); break;
      case "blue": content.innerHTML = renderTeam("blue"); break;
      case "runs": content.innerHTML = renderRuns(); break;
      case "profile": content.innerHTML = renderProfile(); break;
      case "settings": content.innerHTML = renderSettings(); break;
      default: content.innerHTML = renderBoard(); break;
    }
  }

  function renderDrawer() {
    const drawer = $("#ops-drawer");
    drawer.classList.toggle("collapsed", !state.opsDrawerOpen);
    if (!state.opsDrawerOpen) {
      drawer.innerHTML = "";
      return;
    }
    const tab = state.drawerTab;
    const body = tab === "chat" ? renderChatFeed() : renderActivityFeed();
    drawer.innerHTML = `<div class="drawer-header"><div class="drawer-title">${icon("chat", 16)}Ops Manager</div><button class="icon-button" type="button" data-action="close-drawer" aria-label="Close Ops Manager">${icon("close", 15)}</button></div>
      <div class="drawer-tabs"><button type="button" data-drawer-tab="chat" class="button-quiet${tab === "chat" ? " active" : ""}">Chat</button><button type="button" data-drawer-tab="activity" class="button-quiet${tab === "activity" ? " active" : ""}">Activity</button></div>
      ${body}`;
  }

  function renderChatFeed() {
    const entries = state.snapshot.chat || [];
    const feed = entries.length ? entries.map((entry) => `<article class="chat-message ${entry.role === "ceo" ? "ceo" : entry.role === "system" ? "system" : ""}"><div class="chat-role">${escapeHtml(entry.role)}${entry.priority_interrupt ? " · PRIORITY" : ""}</div>${escapeHtml(entry.message)}</article>`).join("") : `<div class="empty-state"><div><strong>Ops chat is ready</strong>Send a brief to the configured Ops Manager.</div></div>`;
    return `<div class="drawer-feed" id="drawer-feed">${feed}</div><form id="ops-form" class="chat-compose"><textarea name="message" maxlength="8000" placeholder="Message the Ops Manager…" data-preserve="ops-message"></textarea><div class="chat-compose-row"><label class="priority-toggle"><input type="checkbox" name="priority_interrupt"> Priority interrupt</label><button class="button-primary" type="submit">${icon("send", 14)}Send</button></div></form>`;
  }

  function renderActivityFeed() {
    const entries = (state.snapshot.logs || []).slice(-12).reverse();
    const feed = entries.length ? entries.map((entry) => `<article class="chat-message ${entry.level === "error" || entry.level === "warning" ? "system" : ""}"><div class="chat-role">${escapeHtml(entry.stream)} · ${escapeHtml(formatDate(entry.created_at))}</div><strong>${escapeHtml(entry.actor || entry.agent_id || "System")}</strong><br>${escapeHtml(entry.message)}</article>`).join("") : `<div class="empty-state"><div><strong>Activity feed is clear</strong>Run and agent actions appear here.</div></div>`;
    return `<div class="drawer-feed">${feed}</div>`;
  }

  function openCallRoom(meetingId) {
    const meeting = (state.snapshot.scheduled_meetings || []).find((m) => m.id === meetingId);
    const leads = ["Manager", "Marketing/Product", "Plan", "Dev", "Red"];
    const body = `<div class="form-stack">
      <div class="form-row" style="gap:6px;flex-wrap:wrap">${leads.map((lead) => `<span class="badge standby-badge">${escapeHtml(lead)}</span>`).join("")}</div>
      <div id="call-transcript" class="manager-chat-scroll" style="max-height:260px"></div>
      <label><span class="field-label">Agreed spec</span><textarea id="call-spec" class="field-textarea" placeholder="Spec to hand off to Plan -> Dev -> QA/Red/Blue"></textarea></label>
      <div class="form-row"><button class="button-primary" type="button" data-action="ptt-start">Push to Talk</button><button class="button-secondary" type="button" data-action="ptt-stop">Release</button><button class="button-danger" type="button" data-action="end-call" data-id="${escapeHtml(meetingId)}">End Call &amp; Start Building</button></div>
      <div class="form-note">PTT captures via PipeWire/arecord; TTS falls back to text if piper missing.</div>
    </div>`;
    renderModal(`Live Group Call · ${meeting?.title || "Meeting"}`, body, `<button type="button" class="button-secondary" data-action="close-modal">Close</button>`);
  }

  function renderModal(title, body, footer = "", id = "modal-form") {
    $("#modal-root").innerHTML = `<div class="modal-backdrop" data-action="backdrop-close"><section class="modal" role="dialog" aria-modal="true" aria-labelledby="modal-title"><header class="modal-header"><h2 id="modal-title" class="modal-title">${escapeHtml(title)}</h2><button type="button" class="icon-button" data-action="close-modal" aria-label="Close">${icon("close", 15)}</button></header><div class="modal-body">${body}</div>${footer ? `<footer class="modal-footer">${footer}</footer>` : ""}</section></div>`;
    const first = $("#modal-root input, #modal-root select, #modal-root textarea");
    if (first) window.setTimeout(() => first.focus(), 20);
    return $("#modal-root form");
  }

  function closeModal() {
    $("#modal-root").innerHTML = "";
    state.modelCatalog = null;
    state.keyProviderManuallySelected = false;
  }

  function applySoloFilters() {
    const roster = $("#solo-roster");
    if (!roster) return;
    const search = ($("#solo-search")?.value || "").trim().toLowerCase();
    const provider = $('[data-solo-filter="provider"]')?.value || "";
    const team = $('[data-solo-filter="team"]')?.value || "";
    const status = $('[data-solo-filter="status"]')?.value || "";
    let visible = 0;
    $$("#solo-roster [data-unit-card]").forEach((card) => {
      const match = (!search || card.dataset.name.toLowerCase().includes(search))
        && (!provider || card.dataset.provider === provider)
        && (!team || card.dataset.team === team)
        && (!status || card.dataset.status === status);
      card.classList.toggle("hidden", !match);
      if (match) visible += 1;
    });
    const count = $("#solo-count");
    if (count) count.textContent = `${visible} / ${roster.children.length} AIs`;
    const empty = $("#solo-empty");
    if (empty) empty.classList.toggle("hidden", visible > 0);
    roster.classList.toggle("hidden", visible === 0);
  }

  function openUnitEditor(id) {
    const unit = unitById(id);
    if (!unit) { toast("AI unit no longer exists.", true); return; }
    const names = teamNames();
    if (!names.includes(unit.team)) names.push(unit.team);
    const teamOptions = names.map((name) => `<option value="${escapeHtml(name)}"${name === unit.team ? " selected" : ""}>${escapeHtml(name)}</option>`).join("");
    const body = `<form id="ai-unit-form" class="form-stack">
      <input type="hidden" name="id" value="${escapeHtml(unit.id)}">
      <label><span class="field-label">AI name</span><input class="field-input" name="name" maxlength="80" value="${escapeHtml(unit.name)}" required></label>
      <div class="form-grid">
        <label><span class="field-label">Team</span><select class="field-select" name="team">${teamOptions}</select></label>
        <label><span class="field-label">Provider</span><input class="field-input" value="${escapeHtml(unit.provider)}" disabled></label>
      </div>
      <div class="form-grid">
        <label><span class="field-label">Capability tier</span><select class="field-select" name="capability_tier"><option value="fast"${unit.capability_tier === "fast" ? " selected" : ""}>Fast</option><option value="balanced"${unit.capability_tier === "balanced" ? " selected" : ""}>Balanced</option><option value="heavy_reasoning"${unit.capability_tier === "heavy_reasoning" ? " selected" : ""}>Heavy reasoning</option></select></label>
        <label><span class="field-label">Fleet state</span><input class="field-input" value="${escapeHtml(unitStatus(unit).label)}" disabled></label>
      </div>
      <label><span class="field-label">Primary model</span><input class="field-input mono" name="primary_model" maxlength="200" value="${escapeHtml(unit.primary_model || "")}" placeholder="Primary model id"></label>
      <label><span class="field-label">Fallback model</span><input class="field-input mono" name="fallback_model" maxlength="200" value="${escapeHtml(unit.fallback_model || "")}" placeholder="Fallback model id"></label>
      <label class="priority-toggle"><input type="checkbox" name="enabled"${unit.enabled ? " checked" : ""}> Enabled (available to the failover pool)</label>
      <div class="form-note mono">Masked key: ${escapeHtml(unit.masked || "****")} · plaintext never leaves the encrypted vault.</div>
    </form>`;
    const footer = `<button type="button" class="button-secondary" data-action="close-modal">Cancel</button><button class="button-primary" type="submit" form="ai-unit-form">Save AI</button>`;
    renderModal(`Edit AI · ${unit.name}`, body, footer);
  }

  function openUnitLogs(id) {
    const unit = unitById(id);
    if (!unit) { toast("AI unit no longer exists.", true); return; }
    const states = (state.snapshot.provider_states || []).filter((row) => row.provider === unit.provider && (!unit.primary_model || row.model === unit.primary_model));
    const samples = (state.snapshot.telemetry || []).filter((row) => row.provider === unit.provider && (!unit.primary_model || row.model === unit.primary_model)).slice(0, 20);
    const stateRows = states.length ? states.map((row) => `<tr><td class="mono">${escapeHtml(row.model)}</td><td>${row.last_status ? escapeHtml(row.last_status) : "—"}</td><td class="mono">${row.requests_remaining ?? "—"} / ${row.requests_limit ?? "—"}</td><td class="mono">${row.tokens_remaining ?? "—"} / ${row.tokens_limit ?? "—"}</td></tr>`).join("") : `<tr><td colspan="4">No provider state recorded yet.</td></tr>`;
    const sampleRows = samples.length ? samples.map((row) => `<tr><td class="mono">${escapeHtml(row.metric)}</td><td class="mono">${escapeHtml(row.value ?? "—")}</td><td class="mono">${escapeHtml(formatDate(row.sampled_at))}</td></tr>`).join("") : `<tr><td colspan="3">No telemetry samples yet.</td></tr>`;
    const body = `<div class="form-stack">
      <div class="ai-logs-head"><span class="badge">${escapeHtml(unit.provider)}</span><span class="mono ai-masked">${escapeHtml(unit.masked || "****")}</span><span class="badge ${unitStatus(unit).badge}">${escapeHtml(unitStatus(unit).label)}</span></div>
      <div><h3 class="card-title">Provider state</h3><div class="data-table-wrap"><table class="data-table"><thead><tr><th>Model</th><th>HTTP</th><th>Requests</th><th>Tokens</th></tr></thead><tbody>${stateRows}</tbody></table></div></div>
      <div><h3 class="card-title">Recent telemetry</h3><div class="data-table-wrap"><table class="data-table"><thead><tr><th>Metric</th><th>Value</th><th>Sampled</th></tr></thead><tbody>${sampleRows}</tbody></table></div></div>
    </div>`;
    renderModal(`Logs · ${unit.name}`, body, `<button type="button" class="button-secondary" data-action="close-modal">Close</button>`);
  }

  function openTeamCreate() {
    const body = `<form id="team-form" class="form-stack">
      <label><span class="field-label">Team name</span><input class="field-input" name="name" maxlength="80" placeholder="e.g. Growth Team" required></label>
      <label><span class="field-label">Purpose</span><textarea class="field-textarea" name="purpose" maxlength="240" placeholder="What should this team focus on?"></textarea></label>
    </form>`;
    renderModal("New team", body, `<button type="button" class="button-secondary" data-action="close-modal">Cancel</button><button type="submit" class="button-primary" form="team-form">Create team</button>`);
  }

  function openRenameTeam(name) {
    const team = aiTeams().find((item) => item.name === name);
    const body = `<form id="rename-team-form" class="form-stack">
      <input type="hidden" name="old_name" value="${escapeHtml(name)}">
      <label><span class="field-label">Team name</span><input class="field-input" name="name" maxlength="80" value="${escapeHtml(name)}" required></label>
      <label><span class="field-label">Purpose</span><textarea class="field-textarea" name="purpose" maxlength="240">${escapeHtml(team?.purpose || "")}</textarea></label>
    </form>`;
    renderModal(`Rename team`, body, `<button type="button" class="button-secondary" data-action="close-modal">Cancel</button><button type="submit" class="button-primary" form="rename-team-form">Save team</button>`);
  }

  function openAddAgent() {
    const roleOptions = roles.map((role) => `<option value="${escapeHtml(role)}">${escapeHtml(role)}</option>`).join("");
    const providerOptions = ["Auto", "Groq", "Gemini", "Anthropic", "OpenRouter", "Cerebras", "OpenAI", "DeepSeek"].map((provider) => `<option value="${escapeHtml(provider)}">${escapeHtml(provider)}</option>`).join("");
    const body = `<form id="agent-form" class="form-stack">
      <label><span class="field-label">Role preset</span><select class="field-select" name="role" required>${roleOptions}</select></label>
      <label><span class="field-label">Name</span><input class="field-input" name="name" maxlength="80" placeholder="Suggested from role"></label>
      <label><span class="field-label">API key</span><input class="field-input mono" name="api_key" type="password" autocomplete="off" placeholder="Paste provider key" required></label>
      <div class="detected-line" id="provider-detection">Provider detection runs locally.</div>
      <div id="model-summary" class="model-help">Verified provider defaults are available if model discovery is offline.</div>
      <details id="agent-advanced"><summary class="advanced-toggle"><span>Advanced provider / model override</span>${icon("chevron", 13)}</summary><div class="advanced-panel">
        <label><span class="field-label">Provider</span><select class="field-select" name="provider">${providerOptions}</select></label>
        <label><span class="field-label">Model</span><select class="field-select" name="model" disabled><option value="">Paste a key to load models</option></select></label>
      </div></details>
      <div class="form-note">The role preset supplies the specialized system prompt, team, write permission, and routing alias.</div>
    </form>`;
    const footer = `<button type="button" class="button-secondary" data-action="close-modal">Cancel</button><button class="button-primary" type="submit" form="agent-form">Save agent</button>`;
    renderModal("Add agent", body, footer);
    const form = $("#agent-form");
    const role = $("[name=role]", form);
    const name = $("[name=name]", form);
    state.currentSuggestedName = suggestedNames[role.value];
    name.value = state.currentSuggestedName;
    role.addEventListener("change", () => {
      if (!name.value.trim() || name.value === state.currentSuggestedName) name.value = suggestedNames[role.value] || "Ascension Agent";
      state.currentSuggestedName = suggestedNames[role.value] || "Ascension Agent";
    });
    $("[name=provider]", form).addEventListener("change", (event) => {
      state.keyProviderManuallySelected = event.target.value !== "Auto";
      window.clearTimeout(state.modelRequestTimer);
      const sequence = ++state.modelRequestSequence;
      refreshModelCatalog($("[name=api_key]", form).value, state.keyProviderManuallySelected ? event.target.value : "", sequence);
    });
    $("[name=api_key]", form).addEventListener("input", (event) => {
      state.keyProviderManuallySelected = false;
      state.modelCatalog = null;
      $("[name=provider]", form).value = "Auto";
      window.clearTimeout(state.modelRequestTimer);
      const modelSelect = $("[name=model]", form);
      modelSelect.disabled = true;
      modelSelect.innerHTML = '<option value="">Detecting provider…</option>';
      const key = event.target.value.trim();
      const sequence = ++state.modelRequestSequence;
      if (key.length < 8) {
        $("#provider-detection").textContent = "Provider detection runs locally.";
        $("#model-summary").textContent = "Verified provider defaults are available if model discovery is offline.";
        $("[name=model]", form).disabled = true;
        $("[name=model]", form).innerHTML = '<option value="">Paste a key to load models</option>';
        return;
      }
      state.modelRequestTimer = window.setTimeout(async () => {
        try {
          const detection = await call("detect_provider", { apiKey: key });
          if (sequence !== state.modelRequestSequence) return;
          if (detection) {
            $("#provider-detection").textContent = `Detected provider: ${detection.provider}`;
            $("[name=provider]", form).value = "Auto";
            await refreshModelCatalog(key, detection.provider, sequence);
          } else {
            $("#provider-detection").textContent = "Choose a provider in Advanced.";
            $("[name=model]", form).innerHTML = '<option value="">Select a provider in Advanced</option>';
          }
        } catch (error) {
          if (sequence === state.modelRequestSequence) toast(error.message, true);
        }
      }, 420);
    });
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      const payload = new FormData(form);
      const providerOverride = String(payload.get("provider") || "Auto");
      const modelSelect = $("[name=model]", form);
      const model = modelSelect.value || state.modelCatalog?.selected_model || "";
      try {
        await call("add_agent", { input: {
          name: String(payload.get("name") || ""),
          role: String(payload.get("role") || ""),
          provider: providerOverride === "Auto" ? "" : providerOverride,
          model,
          api_key: String(payload.get("api_key") || ""),
        } });
        closeModal();
        await refreshSnapshot();
        toast("Agent added and ready for routing.");
      } catch (error) { toast(error.message, true); }
    });
  }

  async function refreshModelCatalog(apiKey, provider = "", sequence = state.modelRequestSequence) {
    if (!apiKey || apiKey.trim().length < 8) return;
    const form = $("#agent-form");
    if (!form) return;
    try {
      const catalog = await call("fetch_models", { input: { api_key: apiKey.trim(), provider } });
      if (!$("#agent-form") || sequence !== state.modelRequestSequence) return;
      state.modelCatalog = catalog;
      const select = $("[name=model]", form);
      select.innerHTML = catalog.models.map((model) => `<option value="${escapeHtml(model.id)}">${escapeHtml(model.name || model.id)}</option>`).join("");
      select.disabled = catalog.models.length === 0;
      if (catalog.selected_model) select.value = catalog.selected_model;
      $("#model-summary").textContent = catalog.live ? `${catalog.models.length} live models loaded · ${catalog.selected_model} selected` : `Using verified ${catalog.provider} defaults · ${catalog.selected_model || "no default available"} selected`;
      if (!state.keyProviderManuallySelected) $("[name=provider]", form).value = "Auto";
    } catch (error) {
      if (sequence === state.modelRequestSequence) {
        $("#model-summary").textContent = "Live discovery failed. Verified provider defaults will be used.";
        toast(error.message, true);
      }
    }
  }

  function openNewTask() {
    const assigneeOptions = (state.snapshot.agents || []).map((agent) => `<option value="${escapeHtml(agent.id)}">${escapeHtml(agent.name)} · ${escapeHtml(agent.role)}</option>`).join("");
    const body = `<form id="task-form" class="form-stack">
      <label><span class="field-label">Work item</span><input class="field-input" name="title" maxlength="180" placeholder="Short outcome" required></label>
      <label><span class="field-label">Acceptance criteria and context</span><textarea class="field-textarea" name="description" maxlength="20000" placeholder="What should be true when this is complete?"></textarea></label>
      <div class="form-grid"><label><span class="field-label">Starting stage</span><select class="field-select" name="stage">${stageOptions.filter(([stage]) => stage !== "shipped").map(([stage, label]) => `<option value="${stage}">${label}</option>`).join("")}</select></label>
        <label><span class="field-label">Priority</span><select class="field-select" name="priority"><option>P2</option><option>P1</option><option>P0</option><option>P3</option></select></label></div>
      <label><span class="field-label">Assignee</span><select class="field-select" name="assignee_id"><option value="">Auto assign by stage</option>${assigneeOptions}</select></label>
      <label><span class="field-label">Allowed project-relative files · optional</span><textarea class="field-textarea mono" name="allowed_files" placeholder="Leave blank to infer safe paths from the task and repository tree"></textarea></label>
    </form>`;
    const footer = `<button type="button" class="button-secondary" data-action="close-modal">Cancel</button><button class="button-primary" type="submit" form="task-form">Create task</button>`;
    renderModal("Create task", body, footer);
    $("#task-form").addEventListener("submit", async (event) => {
      event.preventDefault();
      const data = new FormData(event.currentTarget);
      const allowed = String(data.get("allowed_files") || "").split(/\r?\n/).map((path) => path.trim()).filter(Boolean);
      try {
        await call("create_task", { input: {
          title: String(data.get("title") || ""),
          description: String(data.get("description") || ""),
          stage: String(data.get("stage") || "plan"),
          priority: String(data.get("priority") || "P2"),
          assignee_id: String(data.get("assignee_id") || "") || null,
          allowed_files: allowed,
        } });
        closeModal();
        await refreshSnapshot();
        toast("Task queued with safe path and stage routing.");
      } catch (error) { toast(error.message, true); }
    });
  }

  function openResetConfirmation() {
    const body = `<div class="form-stack"><p class="form-note" style="margin:0;color:var(--text-soft)">Reset the local profile and return to first-launch onboarding? Your tasks, agents, keys, and history will stay in SQLite.</p><label class="field-label">Type RESET to confirm<input class="field-input" id="reset-confirm" autocomplete="off"></label></div>`;
    const footer = `<button type="button" class="button-secondary" data-action="close-modal">Cancel</button><button type="button" class="button-danger" data-action="confirm-reset">Reset profile</button>`;
    renderModal("Reset profile", body, footer);
  }

  async function chooseProject() {
    try {
      const path = await call("choose_project_folder");
      if (!path) return;
      const targetUrl = state.snapshot.target_url || "";
      await call("set_project", { input: { path, target_url: targetUrl } });
      await refreshSnapshot();
      toast("Project directory saved.");
    } catch (error) { toast(error.message, true); }
  }

  async function onSubmit(event) {
    const form = event.target;
    if (!(form instanceof HTMLFormElement)) return;
    if (form.id === "gate-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("save_profile", { input: {
          username: String(data.get("username") || ""), title: "Founder",
          pin: String(data.get("pin") || "") || null, clear_pin: false,
        } });
        await refreshSnapshot();
        toast("Profile saved.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "profile-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("save_profile", { input: {
          username: String(data.get("username") || ""),
          title: String(data.get("title") || "Founder"),
          pin: null,
          clear_pin: false,
        } });
        persistProfilePrefs({
          role: String(data.get("role") || "").trim() || "Founder",
          bio: String(data.get("bio") || ""),
          emblem: String(data.get("emblem") || "initials"),
        });
        await refreshSnapshot();
        renderTopbar();
        renderView();
        toast("Profile updated.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "security-form") {
      event.preventDefault();
      const data = new FormData(form);
      const user = state.snapshot.user;
      try {
        await call("save_profile", { input: {
          username: user.username,
          title: user.title || "Founder",
          pin: String(data.get("pin") || "") || null,
          clear_pin: data.get("clear_pin") === "on",
        } });
        persistProfilePrefs({ autoLogin: data.get("auto_login") === "on" });
        await refreshSnapshot();
        toast("Security settings saved.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "ai-unit-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("update_ai_unit", { input: {
          id: String(data.get("id") || ""),
          name: String(data.get("name") || ""),
          team: String(data.get("team") || ""),
          primary_model: String(data.get("primary_model") || ""),
          fallback_model: String(data.get("fallback_model") || ""),
          enabled: data.get("enabled") === "on",
        } });
        await call("set_ai_tier", { id: String(data.get("id") || ""), tier: String(data.get("capability_tier") || "balanced") });
        closeModal();
        await refreshSnapshot();
        toast("AI updated.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "team-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("create_team", { name: String(data.get("name") || ""), purpose: String(data.get("purpose") || "") });
        closeModal();
        await refreshSnapshot();
        toast("Team created.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "rename-team-form") {
      event.preventDefault();
      const data = new FormData(form);
      const oldName = String(data.get("old_name") || "");
      try {
        await call("rename_team", { oldName, newName: String(data.get("name") || "") });
        if (state.selectedTeam === oldName) state.selectedTeam = String(data.get("name") || "");
        closeModal();
        await refreshSnapshot();
        toast("Team updated.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "project-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("set_project", { input: { path: String(data.get("path") || ""), target_url: String(data.get("target_url") || "") } });
        await refreshSnapshot();
        toast("Workspace saved.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "manager-form") {
      event.preventDefault();
      const data = new FormData(form);
      const message = String(data.get("message") || "").trim();
      if (!message || state.managerSending) return;
      state.managerSending = true;
      const textarea = form.querySelector("textarea");
      if (textarea) textarea.value = "";
      try {
        await call("send_manager_message", { message });
        await refreshSnapshot();
      } catch (error) {
        toast(error.message, true);
        await refreshSnapshot().catch(() => {});
      } finally {
        state.managerSending = false;
        renderView();
      }
    } else if (form.id === "hdd-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("save_hdd_entry", { input: {
          category: String(data.get("category") || "project_notes"),
          key: String(data.get("key") || ""),
          content: String(data.get("content") || ""),
          importance: Number(data.get("importance") || 3),
        } });
        form.reset();
        await refreshSnapshot();
        toast("Saved to the Manager HDD.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "brain-memory-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("save_workspace_memory", { input: {
          project_name: String(data.get("project_name") || ""),
          project_summary: String(data.get("project_summary") || ""),
          hard_guardrails: String(data.get("hard_guardrails") || ""),
        } });
        await refreshSnapshot();
        toast("Project brain saved.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "todo-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("save_shared_todo", { input: {
          title: String(data.get("title") || ""),
          description: String(data.get("description") || ""),
          assigned_team: String(data.get("assigned_team") || "Dev"),
          priority: Number(data.get("priority") || 3),
          complexity: String(data.get("complexity") || "medium"),
          verification_cmd: String(data.get("verification_cmd") || ""),
          target_files: String(data.get("target_files") || "").split(/\r?\n/).map((value) => value.trim()).filter(Boolean),
        } });
        form.reset();
        await refreshSnapshot();
        toast("TODO added to the shared board.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "team-brain-form") {
      event.preventDefault();
      const data = new FormData(form);
      const capabilities = Array.from(form.querySelectorAll('input[name="capability"]:checked')).map((input) => input.value);
      try {
        await call("save_team_profile", { input: {
          team_id: String(data.get("team_id") || ""),
          role_mission: String(data.get("role_mission") || ""),
          system_persona: String(data.get("system_persona") || ""),
          guardrail_rules: String(data.get("guardrail_rules") || ""),
          allowed_capabilities: capabilities,
          preferred_tier: String(data.get("preferred_tier") || "balanced"),
        } });
        await refreshSnapshot();
        toast("Team brain saved. Every AI in this team inherits it now.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "injection-form") {
      event.preventDefault();
      const data = new FormData(form);
      try {
        await call("save_injection", { input: {
          scope: String(data.get("scope") || "global"),
          target_id: String(data.get("target_id") || ""),
          title: String(data.get("title") || ""),
          content: String(data.get("content") || ""),
          priority: Number(data.get("priority") || 50),
          enabled: true,
        } });
        form.reset();
        await refreshSnapshot();
        toast("Standing rule added.");
      } catch (error) { toast(error.message, true); }
    } else if (form.id === "ops-form") {
      event.preventDefault();
      const data = new FormData(form);
      const message = String(data.get("message") || "").trim();
      if (!message || state.busy) return;
      state.busy = true;
      try {
        await call("send_ops_message", { message, priorityInterrupt: data.get("priority_interrupt") === "on" });
        await refreshSnapshot();
      } catch (error) { toast(error.message, true); await refreshSnapshot().catch(() => {}); }
      finally { state.busy = false; }
    }
  }

  async function handleClick(event) {
    const nav = event.target.closest("[data-view]");
    if (nav) {
      state.view = nav.getAttribute("data-view");
      renderRail();
      renderView();
      return;
    }
    const tab = event.target.closest("[data-drawer-tab]");
    if (tab) {
      state.drawerTab = tab.getAttribute("data-drawer-tab");
      renderDrawer();
      return;
    }
    const button = event.target.closest("[data-action]");
    if (!button) return;
    const action = button.getAttribute("data-action");
    const win = window.__TAURI__?.window?.getCurrentWindow?.();
    try {
      if (action === "minimize" && win) { win.minimize(); return; }
      if (action === "toggle-maximize" && win) { win.toggleMaximize(); return; }
      if (action === "close" && win) { win.close(); return; }
      if (action === "toggle-drawer") {
        state.opsDrawerOpen = !state.opsDrawerOpen;
        renderRail(); renderDrawer();
      } else if (action === "close-drawer") {
        state.opsDrawerOpen = false;
        renderRail(); renderDrawer();
      } else if (action === "select-emblem") {
        const emblem = button.getAttribute("data-emblem") || "initials";
        const stored = persistProfilePrefs({ emblem });
        if (stored.photo) {
          delete stored.photo;
          try { localStorage.setItem(profileStoreKey, JSON.stringify(stored)); } catch (error) { /* storage unavailable */ }
          renderTopbar();
          renderView();
        } else {
          const input = $('#profile-form [name="emblem"]');
          if (input) input.value = emblem;
          $$(".emblem-option").forEach((option) => option.classList.toggle("active", option.getAttribute("data-emblem") === emblem));
          const preview = $("#profile-emblem");
          if (preview) preview.innerHTML = emblemMarkup(emblem, 34, state.snapshot.user.username);
          const avatar = $(".user-avatar");
          if (avatar) avatar.innerHTML = emblemMarkup(emblem, 14, state.snapshot.user.username);
        }
      } else if (action === "upload-photo") {
        $("#avatar-upload")?.click();
      } else if (action === "remove-photo") {
        const stored = loadProfilePrefs();
        delete stored.photo;
        try { localStorage.setItem(profileStoreKey, JSON.stringify(stored)); } catch (error) { /* storage unavailable */ }
        renderTopbar();
        renderView();
        toast("Profile photo removed.");
      } else if (action === "choose-project") {
        await chooseProject();
      } else if (action === "toggle-run") {
        await call("set_running", { running: !state.snapshot.is_running });
        await refreshSnapshot();
        toast(state.snapshot.is_running ? "Worker running." : "Worker paused.");
      } else if (action === "new-agent") {
        openAddAgent();
      } else if (action === "agent-mode") {
        state.agentMode = button.getAttribute("data-mode") === "solo" ? "solo" : "teams";
        state.selectedTeam = null;
        renderView();
      } else if (action === "open-team") {
        state.agentMode = "teams";
        state.selectedTeam = button.getAttribute("data-team") || null;
        renderView();
      } else if (action === "team-back") {
        state.selectedTeam = null;
        renderView();
      } else if (action === "team-create") {
        openTeamCreate();
      } else if (action === "rename-team") {
        openRenameTeam(button.getAttribute("data-team") || "");
      } else if (action === "unit-test") {
        button.disabled = true;
        const result = await call("test_ai_unit", { id: button.dataset.id });
        await refreshSnapshot();
        toast(`AI test complete · ${result}`);
      } else if (action === "unit-toggle") {
        const nextEnabled = button.dataset.enabled !== "true";
        await call("update_ai_unit", { input: { id: button.dataset.id, enabled: nextEnabled } });
        await refreshSnapshot();
        toast(nextEnabled ? "AI enabled for the failover pool." : "AI paused.");
      } else if (action === "unit-edit") {
        openUnitEditor(button.dataset.id);
      } else if (action === "unit-logs") {
        openUnitLogs(button.dataset.id);
      } else if (action === "new-task") {
        openNewTask();
      } else if (action === "close-modal" || (action === "backdrop-close" && event.target === button)) {
        closeModal();
      } else if (action === "test-agent") {
        button.disabled = true;
        const result = await call("test_agent", { id: button.dataset.id });
        await refreshSnapshot();
        toast(`Test complete · ${result}`);
      } else if (action === "remove-agent") {
        if (!window.confirm("Remove this agent and its private key? Historical runs and findings remain.")) return;
        await call("remove_agent", { id: button.dataset.id });
        await refreshSnapshot();
        toast("Agent removed.");
      } else if (action === "save-prompt") {
        const prompt = $(`[data-agent-prompt="${CSS.escape(button.dataset.id)}"]`)?.value || "";
        await call("save_agent_prompt", { id: button.dataset.id, prompt });
        await refreshSnapshot();
        toast("System prompt saved.");
      } else if (action === "delete-task") {
        if (!window.confirm("Remove this task from the local queue?")) return;
        await call("delete_task", { id: button.dataset.id });
        await refreshSnapshot();
        toast("Task removed.");
      } else if (action === "retry-task") {
        await call("retry_task", { id: button.dataset.id });
        await refreshSnapshot();
        toast("Task queued for retry.");
      } else if (action === "brain-tab") {
        state.brainTab = button.getAttribute("data-tab") || "project";
        renderView();
      } else if (action === "brain-team") {
        state.brainTeam = button.getAttribute("data-team") || "Dev";
        renderView();
      } else if (action === "scan-brain") {
        button.disabled = true;
        const commands = await call("scan_and_store_workspace_brain");
        await refreshSnapshot();
        toast(commands.length ? `Repo scanned · detected: ${commands.join(" | ")}` : "Repo scanned and the project brain was drafted.");
      } else if (action === "wake-standby") {
        const team = button.getAttribute("data-team") || "Dev";
        button.disabled = true;
        const result = await call("fleet_action", { action: "wake_standby", aiId: "", team });
        await refreshSnapshot();
        toast(result);
      } else if (action === "manager-clear") {
        if (!window.confirm("Clear the Manager conversation? Long-term HDD memory is kept.")) return;
        await call("clear_manager_chat");
        await refreshSnapshot();
        toast("Manager conversation cleared. HDD memory retained.");
      } else if (action === "todo-delete") {
        if (!window.confirm("Remove this TODO from the shared board?")) return;
        await call("delete_shared_todo", { id: button.dataset.id });
        await refreshSnapshot();
        toast("TODO removed.");
      } else if (action === "todo-escalate") {
        const result = await call("escalate_shared_todo", { id: button.dataset.id });
        await refreshSnapshot();
        toast(result);
      } else if (action === "injection-toggle") {
        await call("set_injection_enabled", { id: button.dataset.id, enabled: button.dataset.enabled !== "true" });
        await refreshSnapshot();
      } else if (action === "injection-delete") {
        if (!window.confirm("Delete this standing rule?")) return;
        await call("delete_injection", { id: button.dataset.id });
        await refreshSnapshot();
      } else if (action === "skill-pin") {
        await call("set_skill_pinned", { path: button.dataset.path, pinned: button.dataset.pinned !== "true" });
        await refreshSnapshot();
        toast(button.dataset.pinned === "true" ? "Playbook unpinned." : "Playbook pinned for auto-injection.");
      } else if (action === "xray-open") {
        openXray(button.dataset.id);
      } else if (action === "hdd-delete") {
        await call("delete_hdd_entry", { id: button.dataset.id });
        await refreshSnapshot();
      } else if (action === "schedule-meeting") {
        const title = window.prompt("Meeting title", "Strategy sync");
        if (!title) return;
        const topic = window.prompt("Topic", title) || title;
        await call("send_manager_message", { message: `Schedule a meeting titled "${title}" about "${topic}" with Manager, Marketing/Product, Plan, Dev, and Red. Prepare it now.` });
        await refreshSnapshot();
        toast("Meeting scheduled via Manager.");
      } else if (action === "join-call") {
        openCallRoom(button.dataset.id);
      } else if (action === "ptt-start") {
        try { await call("start_ptt_recording"); button.classList.add("is-running"); button.textContent = "Recording…"; } catch (e) { toast(e.message, true); }
      } else if (action === "ptt-stop") {
        try {
          const text = await call("stop_ptt_and_transcribe");
          const transcript = $("#call-transcript");
          if (transcript && text) { const p = document.createElement("div"); p.className = "chat-message ceo"; p.textContent = text; transcript.appendChild(p); transcript.scrollTop = transcript.scrollHeight; }
          button.classList.remove("is-running"); button.textContent = "Push to Talk";
        } catch (e) { toast(e.message, true); }
      } else if (action === "end-call") {
        const meetingId = button.dataset.id;
        try { await call("complete_meeting", { id: meetingId, transcript: [], agreedSpec: $("#call-spec")?.value || "" }); await refreshSnapshot(); closeModal(); toast("Call ended. Handoff saved."); } catch (e) { toast(e.message, true); }
      } else if (action === "reset-profile") {
        openResetConfirmation();
      } else if (action === "confirm-reset") {
        if ($("#reset-confirm")?.value !== "RESET") { toast("Type RESET to confirm profile reset.", true); return; }
        await call("reset_profile");
        state.view = "board";
        closeModal();
        await refreshSnapshot();
        toast("Profile reset. Workspace data is unchanged.");
      }
    } catch (error) {
      toast(error.message, true);
    } finally {
      if (button) button.disabled = false;
    }
  }

  async function handleChange(event) {
    const target = event.target;
    if (target.id === "avatar-upload") {
      const file = target.files?.[0];
      target.value = "";
      if (!file) return;
      try {
        const photo = await fileToAvatar(file);
        persistProfilePrefs({ photo });
        renderTopbar();
        renderView();
        toast("Profile photo updated.");
      } catch (error) { toast(error.message, true); }
    } else if (target.matches("[data-unit-move]")) {
      try {
        await call("update_ai_unit", { input: { id: target.dataset.unitMove, team: target.value } });
        await refreshSnapshot();
        toast("AI reassigned.");
      } catch (error) { toast(error.message, true); await refreshSnapshot().catch(() => {}); }
    } else if (target.matches("[data-manager-slot]")) {
      try {
        await call("set_manager_slot", { aiId: target.value || "", displayName: "" });
        await refreshSnapshot();
        toast(target.value ? "Manager slot pinned." : "Manager will auto-pick the healthiest heavy slot.");
      } catch (error) { toast(error.message, true); await refreshSnapshot().catch(() => {}); }
    } else if (target.matches("[data-todo-status]")) {
      try {
        await call("update_shared_todo", { input: { id: target.dataset.todoStatus, status: target.value } });
        await refreshSnapshot();
      } catch (error) { toast(error.message, true); await refreshSnapshot().catch(() => {}); }
    } else if (target.matches("[data-solo-filter]")) {
      applySoloFilters();
    } else if (target.matches("[data-task-stage]")) {
      try {
        await call("move_task", { id: target.dataset.taskStage, stage: target.value });
        await refreshSnapshot();
      } catch (error) { toast(error.message, true); await refreshSnapshot().catch(() => {}); }
    } else if (target.matches("[data-task-assignee]")) {
      try {
        await call("assign_task", { taskId: target.dataset.taskAssignee, assigneeId: target.value || null });
        await refreshSnapshot();
      } catch (error) { toast(error.message, true); await refreshSnapshot().catch(() => {}); }
    }
  }

  function handleInput(event) {
    if (event.target.id === "solo-search") applySoloFilters();
  }

  async function boot() {
    if (!invoke) {
      $("#gate").classList.remove("hidden");
      $("#gate").innerHTML = `<div class="gate-card"><div class="gate-brand"><span class="brand-mark">${icon("brand", 19)}</span><span>Ascension Dreams</span></div><h1 class="gate-title">Native desktop runtime required</h1><p class="form-note">Launch this bundled UI through Tauri to access local SQLite and native IPC.</p></div>`;
      return;
    }
    if (listen) {
      try {
        await listen("workspace_updated", (event) => {
          const next = JSON.stringify(event.payload);
          if (next === state.lastSnapshotString) return;
          state.lastSnapshotString = next;
          state.snapshot = event.payload;
          scheduleRender();
        });
      } catch (error) { toast(`Workspace event listener: ${error.message || error}`, true); }
    }
    try {
      await refreshSnapshot();
    } catch (error) {
      $("#gate").classList.remove("hidden");
      $("#gate").innerHTML = `<div class="gate-card"><div class="gate-brand"><span class="brand-mark">${icon("brand", 19)}</span><span>Ascension Dreams</span></div><h1 class="gate-title">Workspace unavailable</h1><div class="form-note">${escapeHtml(error.message)}</div></div>`;
    }
  }

  document.addEventListener("click", handleClick);
  document.addEventListener("submit", onSubmit);
  document.addEventListener("change", handleChange);
  document.addEventListener("input", handleInput);
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && $("#modal-root .modal")) closeModal();
  });
  boot();
})();
