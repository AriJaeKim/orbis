/* Onboarding cards: "Check this computer" (GET /v1/doctor through V1_ROUTES)
 * and "Pick a project folder & start" (creates a project and opens its thread). */
(function () {
  "use strict";
  const domHelpers = typeof module !== "undefined" && module.exports ? require("./dom_helpers.js") : null;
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
    const fwTextClass = (win && win.fwElTextClass) || domHelpers?.fwElTextClass;
    const el = (tag, text, className) => typeof fwTextClass === "function"
      ? fwTextClass(tag, text, className, doc)
      : Object.assign(doc.createElement(tag), text != null ? { textContent: String(text) } : null, className ? { className } : null);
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
      const repair = doc.getElementById("fwSetupComputerBtn");
      if (repair) repair.disabled = reach !== "connected" || !local();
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
      card.append(button("fwSetupComputerBtn", "Set up this computer", () => openSetup()));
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

    const muteKey = "orbis.peerSetup.skip";
    const pendingKey = "orbis.peerSetup.pending";
    const local = () => !isCrossOriginPaired() && !win.fwDemoActive?.() && !win.fwOssOnboarding?.isActive();
    const notices = items => (items || []).map(n => [n.code, n.subject].filter(Boolean).join(" ")).join(", ");
    let dialog, facts, draft, sync, connection, plan, pending, receipt, status, step, busy, verify, revoking, offered;
    function stored(key, storage = "localStorage") {
      try { return win[storage].getItem(key); } catch { return null; }
    }
    function remember(value) {
      pending = value;
      try {
        if (value) win.sessionStorage.setItem(pendingKey, JSON.stringify(value));
        else win.sessionStorage.removeItem(pendingKey);
      } catch {}
    }
    async function apiJson(route, body) {
      if (!local()) throw Error("Open the dashboard directly on the daemon.");
      const resp = await request(route, "", { credentials: "same-origin", cache: "no-store", redirect: "error",
        method: body ? "POST" : "GET", headers: body ? {"Content-Type": "application/json"} : {},
        body: body ? JSON.stringify(body) : undefined }, env.fetch);
      const data = await resp.json().catch(() => null);
      if (!resp.ok) {
        const hint = {403: "Permission denied. Check sign-in and policy.", 409: "Setup changed. Review a new plan.",
          422: "Resolve blockers and review again."}[resp.status];
        throw Object.assign(Error([hint || "Request failed", data?.error?.code, data?.stage, notices(data?.blockers)]
          .filter(Boolean).join(" · ")), {status: resp.status});
      }
      return data;
    }
    const V1_ROUTES = env.routes;
    async function discover() {
      const [data, peers] = await Promise.all([apiJson(V1_ROUTES.getOnboardingDiscover), apiJson(V1_ROUTES.getPeers).catch(() => null)]);
      if (!data?.host || data.schema_version !== 1 || (facts && facts.host !== data.host)) throw Error("Check the daemon host and reopen setup.");
      facts = data;
      connection = peers?.peers?.map(p => p.node_id + " " + p.status).join(", ") || (peers ? "No peers" : "unknown");
      sync = peers?.config_sync?.status || "unknown";
      draft ||= {role: data.role || "local_only", models: new Set(), projects: new Map(), senders: new Set(),
        portable: false, schedules: false};
      if (!pending) {
        try {
          const saved = JSON.parse(stored(pendingKey, "sessionStorage"));
          if (saved?.host === facts.host) pending = saved;
        } catch {}
      }
    }
    async function run(fn) {
      if (busy) return;
      busy = true;
      dialog.inert = true;
      status.textContent = "Checking…";
      try { await fn(); }
      catch (err) {
        if ([403, 409, 422].includes(err.status) && plan) {
          remember(null);
          plan = null;
          show(4);
        } else if (pending && plan) {
          plan = revoking = null;
          show(draft ? 1 : 5);
        }
        status.textContent = err.message;
      } finally { busy = false; dialog.inert = false; }
    }
    function action(label, handler) {
      const btn = button("", label, () => run(handler));
      btn.style.margin = "8px 6px 8px 0";
      dialog.append(btn);
      return btn;
    }
    function line(text) {
      const row = el("p", text, "setting-desc");
      dialog.append(row);
      return row;
    }
    function check(label, checked, change) {
      const input = el("input");
      input.type = "checkbox";
      input.checked = checked;
      input.onchange = () => change(input.checked);
      const row = el("label", "", "setting-row");
      row.append(input, " " + label);
      dialog.append(row);
      return input;
    }
    function field(label, value, change) {
      const input = el("input", "", "pro-env-input");
      input.value = value || "";
      input.setAttribute("aria-label", label);
      input.oninput = () => change(input.value.trim());
      const row = el("label", label, "setting-row");
      row.append(input);
      dialog.append(row);
      return input;
    }
    async function recheck(probe) {
      if (probe) await apiJson(V1_ROUTES.postModelsProbe, {});
      await discover();
      draft.projects.clear();
      draft.senders.clear();
      show(step);
    }
    function quick() {
      const settings = doc.getElementById("settingsBackdrop");
      if (!settings || typeof win.fwOpenSettings !== "function") throw Error("Open provider settings manually.");
      dialog.close();
      win.fwOpenSettings("providers");
      doc.getElementById("fwxTabQuick")?.click();
      const observer = new win.MutationObserver(() => {
        if (settings.classList.contains("is-open")) return;
        observer.disconnect();
        if (!dialog.open && local()) { dialog.showModal(); show(2); }
      });
      observer.observe(settings, {attributes: true, attributeFilter: ["class"]});
    }
    async function review(desired) {
      const result = await apiJson(V1_ROUTES.postOnboardingPlan, desired);
      if (!result?.plan_hash || result.host !== facts.host) throw Error("Plan host mismatch. Reopen setup.");
      plan = result;
      show(4);
    }
    async function apply() {
      const {desired, plan_hash} = plan;
      if (pending?.plan.plan_hash !== plan_hash) remember({host: facts.host, plan, revoking, client_request_id: win.crypto.randomUUID()});
      const result = await apiJson(V1_ROUTES.postOnboardingApply, {desired, plan_hash, client_request_id: pending.client_request_id});
      if (result?.state !== "active" || result.plan_hash !== plan_hash || result.host !== facts.host)
        throw Error("Apply incomplete. Resume this request.");
      remember(null);
      plan = revoking = receipt = draft = null;
      if (result.drift?.some(n => n.code === "policy_superseded")) {
        try { await discover(); }
        catch { facts = null; }
        show(1);
        status.textContent = "Policy changed since this request. Recheck current settings and review again.";
        return;
      }
      win.dispatchEvent(new win.CustomEvent("fw:peer-setup-applied"));
      receipt = result;
      facts = {...facts, state: result.state, role: result.role, incoming: desired.incoming};
      show(5);
    }
    function renderReview() {
      const {desired, audience, changes, confirmations, blockers, projects} = plan;
      line("Role · " + desired.role);
      line("Trusted senders · " + (desired.incoming.senders?.join(", ") || "None"));
      line("Affected computers · " + (audience.join(", ") || "None"));
      for (const r of desired.runners) line(r.provider + " · " + r.instance + " · " + r.models.join(", "));
      for (const p of projects) line([p.action, p.id, p.root, p.repo].join(" · "));
      const i = desired.incoming;
      line("Shared roots · " + (i.roots?.join(", ") || "none") + " · Portable " + !!i.portable + " · Schedules " + !!i.schedules);
      for (const c of changes) line([c.action, c.section, c.value].join(" · "));
      line("Confirmations · " + (notices(confirmations) || "none"));
      line("Blockers · " + (notices(blockers) || "none"));
      if (blockers.length) return;
      const required = [];
      const update = () => { submit.disabled = required.some(box => !box.checked); };
      for (const [needed, label] of [[i.allow, "Allow incoming read-only work"], [i.portable, "Allow portable tasks"],
        [i.schedules, "Allow schedules and failover leases"], [confirmations.length, "Accept the listed confirmations"]]) {
        if (needed) required.push(check(label, false, update));
      }
      const submit = action("Apply reviewed changes", apply);
      update();
    }
    function verification() {
      if (receipt) line("Setup " + receipt.status + " · Drift · " + (notices(receipt.drift) || "none"));
      if (receipt?.sender_verification_pending ?? facts.incoming?.allow) line("Waiting for Main verification");
      line("Run this check on Main against the receiving computer. No work is launched.");
      verify ||= {parent_thread_id: win.__fwActiveChatThreadId || ""};
      for (const [key, label] of Object.entries({target_node: "Receiver", repo: "GitHub repository",
        parent_thread_id: "Parent thread", provider: "Provider", model: "Exact model ID"})) {
        field(label, verify[key], value => { verify[key] = value; });
      }
      const retry = action("Verify (dry-run)", async () => {
        retry.textContent = "Retry verification";
        const out = await apiJson(V1_ROUTES.postOnboardingVerify, {...verify, dry_run: true, task_kind: "research", permission_mode: "read_only"});
        status.textContent = out.eligible === true && out.receiver_checked === true && out.launched === false && !out.blockers.length
          ? "Receiver verified · " + out.target_node : [out.stage || "Unverified", ...out.blockers].join(" · ");
      });
      action("Revoke", () => {
        revoking = {schema_version: 1, role: "local_only", incoming: {allow: false}};
        return review(revoking);
      });
    }
    function show(page) {
      step = page;
      status = el("div", "", "setting-desc");
      status.setAttribute("role", "status");
      dialog.replaceChildren(el("h2", "Set up this computer"), el("strong", facts?.host || base() || win.location.host), status);
      if (facts) {
        line(step + " / 5 · " + ["Role & health", "Providers & models", "Workspaces & projects", "Share & review", "Verify & revoke"][step - 1]);
        if (step === 1 || pending && step === 5) {
          if (pending || ["denied", "corrupt"].includes(facts.state)) {
            line("Incomplete setup. Resume the saved review or rebuild your choices.");
            action("Resume", () => { revoking = pending?.revoking; plan = pending?.plan; show(plan ? 4 : 2); });
          }
          if (step === 1) action("Verify & revoke", () => show(5));
        }
        if (step === 5) verification();
        else if (plan) renderReview();
        else if (step === 4 && revoking) line("Revoke incoming access and switch to local only.");
        else win.fwOssOnboarding.setupChoices({line, action, field, check, sync, connection, quick, recheck}, facts, draft, step);
        if (step > 1) action("Back", async () => {
          if (step === 4 && revoking && plan) { plan = null; return show(4); }
          const next = step === 5 ? 1 : revoking ? 5 : plan ? 4 : step - 1;
          revoking = null;
          if (!draft) await discover();
          plan = null;
          show(next);
        });
        if (step < 4) action("Next", () => show(step + 1));
        if (step === 4 && !plan) action("Review changes", () => review(revoking || win.fwOssOnboarding.setupDesired(facts, draft)));
      } else action("Recheck", async () => { await discover(); show(1); });
      check("Don't ask on every launch", stored(muteKey) === "1", on => {
        try { win.localStorage.setItem(muteKey, on ? "1" : "0"); } catch { status.textContent = "Browser storage unavailable."; }
      });
      action(step === 5 ? "Done" : "Skip", () => dialog.close());
      dialog.scrollTop = 0;
    }

    async function openSetup(automatic = false) {
      const blocked = () => !local() || stored(muteKey) === "1" ||
        doc.querySelector("#onboardingBackdrop.is-open, #settingsBackdrop.is-open");
      if (busy || dialog?.open || (automatic && (offered || blocked()))) return;
      if (automatic) offered = true;
      if (!dialog) {
        dialog = el("dialog");
        dialog.setAttribute("aria-label", "Set up this computer");
        dialog.style.cssText = "width:min(540px,92vw);max-height:85vh;overflow:auto;overflow-wrap:anywhere;padding:24px;color:inherit;background:var(--panel,#17202d)";
        doc.body.append(dialog);
      }
      facts = draft = plan = receipt = pending = verify = revoking = null;
      show(1);
      await run(async () => {
        try { await discover(); }
        catch (err) { if (!automatic) dialog.showModal(); throw err; }
        if (automatic && (blocked() || (facts.state === "active" && !pending))) return;
        show(1);
        dialog.showModal();
      });
    }
    return { openSetup, checkComputer, loadFolders, startProject, mountIntoDom };
  }

  const exported = { UNKNOWN, gib, readinessRows, folderName, createController };
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
  if (typeof window !== "undefined" && typeof document !== "undefined") {
    import("./generated/v1-routes.js").then(({ V1_ROUTES }) => {
      const controller = createController({ window, document, routes: V1_ROUTES, api: api(V1_ROUTES) });
      window.fwOnboardingCards = controller;
      const begin = async () => {
        if (window.fwPairingReady) {
          try { await window.fwPairingReady; } catch {}
        }
        if (window.fwPairing?.needsLogin?.()) return;
        controller.mountIntoDom();
        const offer = () => {
          if (window.fwPairing?.state?.status !== "connected" || window.location.hash === "#login") return;
          try {
            if (window.localStorage.getItem("fw_live_onboarded_v13") === "1") controller.openSetup(true);
          } catch {}
        };
        document.addEventListener("close", event => {
          if (event.target.id === "fwTourDialog") offer();
        }, true);
        const backdrop = document.getElementById("onboardingBackdrop");
        if (backdrop) new MutationObserver(() => {
          if (!backdrop.classList.contains("is-open")) offer();
        }).observe(backdrop, {attributes: true, attributeFilter: ["class"]});
        offer();
        window.addEventListener("fw:pairing-connected", () => {
          offer();
          controller.checkComputer();
          controller.loadFolders();
        });
      };
      if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", begin, { once: true });
      else begin();
    });
  }
})();
