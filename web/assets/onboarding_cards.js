/* Onboarding cards: "Check this computer" (GET /v1/doctor through V1_ROUTES)
 * and "Pick a project folder & start" (creates a project and opens its thread). */
(function () {
  "use strict";

  const UNKNOWN = "unknown";
  const BYTES_PER_GIB = 1024 ** 3;
  const CHECK_ID = "fwCheckComputerCard";
  const START_ID = "fwFirstProjectCard";
  const STATUS_TEXT = {
    connected: "connected", ready: "ready", not_ready: "starting up", ok: "ok", low: "low",
    found: "installed", missing: "not installed",
  };

  function gib(bytes) {
    return Number.isFinite(bytes) && bytes >= 0 ? (bytes / BYTES_PER_GIB).toFixed(1) + " GB" : UNKNOWN;
  }

  function word(status) {
    return STATUS_TEXT[status] || UNKNOWN;
  }

  function resourceText(part, noun) {
    if (!part || !STATUS_TEXT[part.status]) return UNKNOWN;
    return word(part.status) + " · " + gib(part.available_bytes) + " " + noun + " of " + gib(part.total_bytes);
  }

  /* reach: "connected" (doctor answered), "locked" (daemon answered but wants sign-in),
   * "unreachable" (no answer). Anything the daemon did not report stays "unknown". */
  function readinessRows(doctor, reach) {
    const d = reach === "connected" && doctor ? doctor : {};
    const daemon = reach === "connected" ? word(d.daemon?.status)
      : reach === "locked" ? "connected · sign in to see details" : "not reachable";
    const rows = [{ id: "daemon", label: "Orbis on this computer", value: daemon }];
    if (d.daemon?.version) rows[0].value += " · v" + d.daemon.version;
    const clis = Array.isArray(d.provider_clis) && d.provider_clis.length ? d.provider_clis : [
      { id: "claude", label: "Claude Code" }, { id: "codex", label: "Codex" }, { id: "gemini", label: "Gemini" },
    ];
    for (const cli of clis) {
      rows.push({ id: "cli-" + cli.id, label: cli.label || cli.id, value: word(cli.status) });
    }
    rows.push({ id: "memory", label: "Memory", value: resourceText(d.memory, "free") });
    rows.push({ id: "disk", label: "Disk", value: resourceText(d.disk, "free") });
    return rows;
  }

  function folderName(path) {
    const parts = String(path || "").split(/[\\/]+/).filter(Boolean);
    return parts[parts.length - 1] || "";
  }

  // The generated route stays the first argument so tools/feature_reality can follow each call.
  function request(route, base, init, fetchImpl) {
    const url = base ? base + route : route;
    if (fetchImpl) return fetchImpl(url, init);
    return fetch(url, init);
  }

  function api(V1_ROUTES, fetchImpl) {
    return {
      doctor: (base, init) => request(V1_ROUTES.getDoctor, base, init, fetchImpl),
      projects: (base, init) => request(V1_ROUTES.getProjects, base, init, fetchImpl),
    };
  }

  function createController(env) {
    const win = env.window;
    const doc = env.document;
    const calls = env.api || api(env.routes, env.fetch);
    const authHeaders = () => (win.fwPairing?.authHeaders ? win.fwPairing.authHeaders() : {});

    function el(tag, text, className) {
      const node = doc.createElement(tag);
      if (text != null) node.textContent = text;
      if (className) node.className = className;
      return node;
    }

    function button(id, label, onClick, className) {
      const btn = el("button", label, className || "mini-btn");
      btn.id = id;
      btn.type = "button";
      btn.onclick = onClick;
      return btn;
    }

    const base = () => (win.fwPairing?.crossOrigin?.() ? win.fwPairing.base() : "");
    const isCrossOriginPaired = () => Boolean(win.fwPairing?.crossOrigin?.());
    const pairedStartNote = () =>
      "Paired browser sessions are read-only. Open Orbis directly at "
      + (base() || "http://127.0.0.1:39180")
      + " to create a project.";

    async function getJson(send) {
      const resp = await send(base(), {
        credentials: "same-origin", cache: "no-store", headers: authHeaders(),
      });
      return { ok: resp.ok, status: resp.status, data: resp.ok ? await resp.json() : null };
    }

    async function checkComputer() {
      let reach = "unreachable";
      let doctor = null;
      try {
        const out = await getJson(calls.doctor);
        reach = out.ok ? "connected" : "locked";
        doctor = out.data;
      } catch (_) {}
      const rows = readinessRows(doctor, reach);
      const list = doc.getElementById("fwCheckComputerRows");
      if (list) {
        list.replaceChildren(...rows.map(row => {
          const line = el("div", null, "setting-row");
          line.dataset.check = row.id;
          line.append(el("span", row.label), el("span", row.value, "tag mono"));
          return line;
        }));
      }
      return rows;
    }

    function buildCheckCard() {
      const card = el("div", null, "setting-group");
      card.id = CHECK_ID;
      const head = el("div", null, "setting-row");
      const label = el("div", "Check this computer", "setting-group-label");
      label.style.margin = "0";
      head.append(label, button("fwCheckComputerBtn", "Check again", checkComputer));
      const rows = el("div");
      rows.id = "fwCheckComputerRows";
      rows.setAttribute("aria-live", "polite");
      card.append(head, el("div", "What Orbis found here. Nothing is sent anywhere.", "setting-desc"), rows);
      return card;
    }

    async function loadFolders() {
      const select = doc.getElementById("fwFirstProjectFolder");
      const note = doc.getElementById("fwFirstProjectNote");
      const start = doc.getElementById("fwFirstProjectStartBtn");
      const readOnly = isCrossOriginPaired();
      if (start) start.disabled = readOnly;
      if (!select) return [];
      let roots = null;
      try {
        const out = await getJson(calls.projects);
        if (out.ok && Array.isArray(out.data.roots)) roots = out.data.roots;
      } catch (_) {}
      select.replaceChildren(...(roots || []).map(root => {
        const option = el("option", root);
        option.value = root;
        return option;
      }));
      if (roots && roots.length) select.value = roots[0];
      if (note) {
        note.textContent = readOnly ? pairedStartNote()
          : roots === null ? "Project folders: unknown. Orbis did not answer."
            : roots.length ? "Orbis works inside the folder you pick."
              : "No project folders are set up yet. You can start without one and add a folder later.";
      }
      return roots || [];
    }

    async function startProject() {
      const select = doc.getElementById("fwFirstProjectFolder");
      const note = doc.getElementById("fwFirstProjectNote");
      if (isCrossOriginPaired()) {
        if (note) note.textContent = pairedStartNote();
        return null;
      }
      const projects = win.FW_PROJECTS_API;
      const workspace = String(select?.value || "");
      if (!projects?.addProject) {
        if (note) note.textContent = "Projects are still loading. Try again in a moment.";
        return null;
      }
      let project;
      try {
        project = await projects.addProject({
          name: folderName(workspace) || "My first project", workspace, priority: 3, status: "active", goal: "",
        });
      } catch (err) {
        if (note) note.textContent = "Could not start the project: " + String(err?.message || err);
        return null;
      }
      doc.getElementById("onboardingBackdrop")?.classList.remove("is-open");
      if (project.mainThreadId && typeof win.__fwLoadChatThread === "function") {
        win.__fwLoadChatThread(project.mainThreadId);
      } else {
        projects.open?.(project.id);
      }
      return project;
    }

    function buildStartCard() {
      const card = el("div", null, "setting-group");
      card.id = START_ID;
      const label = el("div", "Pick a project folder & start", "setting-group-label");
      const row = el("div", null, "setting-row");
      const select = el("select", null, "pro-env-input");
      select.id = "fwFirstProjectFolder";
      select.setAttribute("aria-label", "Project folder");
      const readOnly = isCrossOriginPaired();
      const start = button("fwFirstProjectStartBtn", "Start", async () => {
        start.disabled = true;
        try { await startProject(); } finally { start.disabled = isCrossOriginPaired(); }
      }, "keycap-btn is-accent");
      start.disabled = readOnly;
      row.append(select, start);
      const note = el("div", readOnly ? pairedStartNote() : "Looking for project folders…", "setting-desc");
      note.id = "fwFirstProjectNote";
      note.setAttribute("role", "status");
      card.append(label, row, note);
      return card;
    }

    // The onboarding sheet is usually closed. Its cards load when it opens.
    const whenShown = win.fwWhenShown || ((_, run) => run());

    function mountIntoDom() {
      const body = doc.querySelector(".onboarding-body");
      if (!body) return false;
      if (!doc.getElementById(CHECK_ID)) {
        const card = buildCheckCard();
        body.appendChild(card);
        whenShown(card, checkComputer);
      }
      if (!doc.getElementById(START_ID)) {
        const card = buildStartCard();
        body.appendChild(card);
        whenShown(card, loadFolders);
      }
      return true;
    }

    return { checkComputer, loadFolders, startProject, mountIntoDom };
  }

  const exported = { UNKNOWN, gib, readinessRows, folderName, createController };
  if (typeof module !== "undefined" && module.exports) module.exports = exported;

  if (typeof window !== "undefined" && typeof document !== "undefined") {
    import("./generated/v1-routes.js").then(({ V1_ROUTES }) => {
      const controller = createController({ window, document, api: api(V1_ROUTES) });
      window.fwOnboardingCards = controller;
      const begin = async () => {
        if (window.fwPairingReady) {
          try { await window.fwPairingReady; } catch {}
        }
        if (window.fwPairing?.needsLogin?.()) return;
        controller.mountIntoDom();
        window.addEventListener("fw:pairing-connected", () => {
          controller.checkComputer();
          controller.loadFolders();
        });
      };
      if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", begin, { once: true });
      else begin();
    });
  }
})();
