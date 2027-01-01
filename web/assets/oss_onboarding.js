(() => {
  "use strict";
  const domHelpers = typeof module !== "undefined" && module.exports ? require("./dom_helpers.js") : null;

  const DEMO_BANNER_TEXT = "DEMO MODE \u2014 Synthetic Data";
  const DEMO_BADGE_TEXT = "DEMO MODE";
  const DEMO_NOTICE_TEXT =
    "Synthetic sample telemetry only \u2014 zero API keys required, nothing saved to your real stores.";
  const READ_OPTIONS = Object.freeze({
    method: "GET",
    credentials: "same-origin",
    redirect: "error",
    cache: "no-store",
  });

  const PRIVACY_DISCLOSURE = Object.freeze({
    title: "What leaves your computer",
    localOnly: Object.freeze([
      "Loopback daemon (127.0.0.1), config.json, and status snapshots",
      "Local SQLite RAG index, threads, logs, and optional heartbeat traces",
      "Guard hooks (fw-hook-shim) and Demo Mode synthetic data",
    ]),
    optInExternal: Object.freeze([
      "Configured providers (Claude, Codex, Gemini, OpenRouter, Groq, DeepSeek, Vertex, " +
        "OpenAI-compatible endpoints, Colab and others) can receive prompts, conversation history, " +
        "workspace context and retrieved RAG excerpts. The daemon checks configured provider meters on its polling interval.",
      "Optional Slack and Discord webhooks receive notifications. Tailscale can provide remote access and dispatch tasks to peers.",
      "GitHub actions and optional PR monitoring can contact GitHub.",
      "fleet-watch update verifies the manifest and signature offline. Optional daemon update checks contact GitHub Releases when repo_updater is enabled or you manually check for updates.",
    ]),
    neverSent:
      "Zero hidden telemetry: no analytics, no crash-report phone-home, and no tracking SDKs.",
  });

  const DRY_RUN_PREVIEW = Object.freeze({
    command: "fleet-watch doctor --dry-run",
    directories: Object.freeze(["<skill-dir>", "<skill-dir>/daemon"]),
    files: Object.freeze([
      "<skill-dir>/config.json (read or optional create; env-var names only)",
      "<skill-dir>/daemon/status.json (written by daemon; skipped in --demo)",
      "<skill-dir>/daemon/local-api.json (loopback port + session token)",
      "<skill-dir>/daemon/daemon.lock (single-instance lock)",
    ]),
    port: "HTTP API disabled by default. When enabled, 127.0.0.1:0 selects an ephemeral port " +
      "recorded in local-api.json unless daemon_http.port specifies a port.",
    hooks: "Opt-in only (preview with fleet-watch hooks install --dry-run)",
    summary: "Dry-run only: 0 files created, 0 files modified, 0 hooks installed.",
  });

  const OFFLINE_DEMO_SAMPLE = Object.freeze({
    demo_mode: true,
    synthetic: true,
    demo_banner: DEMO_BANNER_TEXT,
    level: "OK",
    weekly_pct: 38,
    session_pct: 24,
    meters: Object.freeze({
      claude: Object.freeze({ demo: true, synthetic: true, pct: 38 }),
      codex: Object.freeze({ demo: true, synthetic: true, pct: 21 }),
      gemini: Object.freeze({ demo: true, synthetic: true, pct: 14 }),
      local_llm: Object.freeze({ demo: true, synthetic: true, pct: 0 }),
    }),
  });

  function isDemoUrlParam(search) {
    if (typeof search !== "string" || !search) return false;
    const params = new URLSearchParams(search);
    return params.getAll("demo").some(value => /^(1|true)$/i.test(value));
  }

  function isDemoPayload(payload) {
    if (!payload || typeof payload !== "object") return false;
    return payload.demo_mode === true || payload.status?.demo_mode === true;
  }

  function createController(env) {
    const doc = env.document;
    const win = env.window;
    const livePath = win.fwLivePath;
    const fetchImpl = env.fetch || (win && win.fetch ? win.fetch.bind(win) : null);
    const daemonDemo = doc.documentElement?.dataset?.fwDemoDaemon === "true";
    let active = false;
    let generation = 0;
    let lastDemoPayload = null;
    let savedBadgeText = null;
    let savedBadgeLabel = null;

    const fwTextClass = (win && win.fwElTextClass) || domHelpers?.fwElTextClass;
    const el = (tag, text, className) => typeof fwTextClass === "function"
      ? fwTextClass(tag, text, className, doc)
      : Object.assign(doc.createElement(tag), text ? { textContent: String(text) } : null, className ? { className } : null);

    function ensureBanner() {
      let banner = doc.getElementById("ossDemoBanner");
      if (banner) return banner;
      banner = el("div", "", "oss-demo-banner");
      banner.id = "ossDemoBanner";
      banner.setAttribute("role", "status");
      banner.setAttribute("aria-live", "polite");
      banner.hidden = true;
      banner.style.cssText =
        "display:none;align-items:center;justify-content:space-between;gap:12px;" +
        "padding:8px 14px;background:#3b2606;color:#fde68a;border-bottom:1px solid #d97706;" +
        "font-size:12px;font-weight:600;z-index:9999;";

      const left = el("div", "", "oss-demo-banner-copy");
      const badge = el("span", DEMO_BANNER_TEXT, "oss-demo-pill");
      badge.id = "ossDemoBannerLabel";
      badge.style.cssText =
        "display:inline-block;padding:2px 8px;margin-right:8px;border-radius:4px;" +
        "background:#d97706;color:#111827;font-weight:700;letter-spacing:0.04em;";
      const note = el("span", DEMO_NOTICE_TEXT, "oss-demo-notice");
      note.id = "ossDemoBannerNotice";
      left.append(badge, note);

      const exitBtn = el("button", "Exit Demo Mode", "keycap-btn");
      exitBtn.id = "ossExitDemoBtn";
      exitBtn.type = "button";
      exitBtn.onclick = () => exitDemoMode();

      const preview = el("section");
      preview.id = "ossDemoPreview";
      preview.style.cssText = "width:min(560px,90vw);margin:24px auto;color:#f1f5f9;font-size:16px;";
      banner.style.cssText += "position:fixed;inset:0;flex-direction:column;justify-content:center;overflow:auto;background:#101827;text-align:center;";
      banner.append(left, preview, exitBtn);
      if (doc.body && doc.body.firstChild) {
        doc.body.insertBefore(banner, doc.body.firstChild);
      } else if (doc.body) {
        doc.body.appendChild(banner);
      }
      return banner;
    }

    function updateBrandBadge(isDemo) {
      const badge = doc.getElementById("demoBrandBadge");
      if (!badge) return;
      if (isDemo) {
        if (savedBadgeText === null) {
          savedBadgeText = badge.textContent;
          savedBadgeLabel = badge.getAttribute("aria-label");
        }
        badge.textContent = DEMO_BADGE_TEXT;
        badge.setAttribute("aria-label", DEMO_BANNER_TEXT);
        badge.dataset.fwDemoActive = "true";
      } else if (savedBadgeText !== null) {
        badge.textContent = savedBadgeText;
        if (savedBadgeLabel !== null) badge.setAttribute("aria-label", savedBadgeLabel);
        else badge.removeAttribute("aria-label");
        delete badge.dataset.fwDemoActive;
        savedBadgeText = null;
        savedBadgeLabel = null;
      }
    }

    function renderPreview(payload) {
      const panel = doc.getElementById("ossDemoPreview");
      const status = payload.status || payload;
      panel.replaceChildren(el("h2", "Orbis usage preview"));
      panel.appendChild(el("p", "Weekly usage " + status.weekly_pct + "% · Session usage " + status.session_pct + "%"));
      for (const [id, label] of [["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"], ["local_llm", "Local LLM"]]) {
        const meter = status.meters?.[id];
        const pct = meter?.primary?.pct ?? meter?.pct;
        if (!Number.isFinite(pct)) continue;
        const row = el("label", label + " · " + pct + "%");
        const bar = el("progress");
        bar.max = 100;
        bar.value = pct;
        bar.style.cssText = "display:block;width:100%;margin:6px 0 18px;accent-color:#5eead4;";
        row.appendChild(bar);
        panel.appendChild(row);
      }
    }

    async function enterDemoMode(sourcePayload) {
      const request = ++generation;
      win?.fwPanelReadsInvalidate?.(livePath);
      active = true;
      if (doc.documentElement) doc.documentElement.dataset.fwDemoMode = "true";
      try { win?.__fwDelegateEventStream?.close?.(); } catch (_) {}
      if (win) win.__fwDelegateEventStream = null;
      const banner = ensureBanner();
      banner.hidden = false;
      banner.style.display = "flex";
      updateBrandBadge(true);

      // A daemon launched with --demo has no live dashboard to return to.
      const locked = daemonDemo || isDemoPayload(sourcePayload);
      doc.getElementById("ossExitDemoBtn").hidden = locked;
      renderPreview(OFFLINE_DEMO_SAMPLE);
      let payload = isDemoPayload(sourcePayload) ? sourcePayload : null;
      if (!payload && fetchImpl) {
        try {
          const res = await fetchImpl(livePath + "?demo=1", READ_OPTIONS);
          if (res && res.ok) {
            const parsed = await res.json();
            if (isDemoPayload(parsed)) payload = parsed;
          }
        } catch (_) {
          // Offline preview fallback only after explicit user opt-in.
        }
      }
      if (!active || request !== generation) return { active, payload: null };
      const notice = doc.getElementById("ossDemoBannerNotice");
      if (!payload) {
        payload = OFFLINE_DEMO_SAMPLE;
        if (notice) {
          notice.textContent = DEMO_NOTICE_TEXT + " (Offline synthetic preview)";
        }
      } else if (notice) {
        notice.textContent = locked
          ? DEMO_NOTICE_TEXT + " Start the daemon without --demo to use live data."
          : DEMO_NOTICE_TEXT;
      }
      // Demo data stays strictly in memory; never persisted to localStorage live caches.
      renderPreview(payload);
      lastDemoPayload = payload;
      return { active: true, payload };
    }

    function exitDemoMode() {
      ++generation;
      win?.fwPanelReadsInvalidate?.(livePath);
      active = false;
      lastDemoPayload = null;
      if (win?.history && win.location?.href) {
        const url = new URL(win.location.href);
        if (url.searchParams.has("demo")) {
          url.searchParams.delete("demo");
          win.history.replaceState(win.history.state, "", url.href);
        }
      }
      if (doc.documentElement) delete doc.documentElement.dataset.fwDemoMode;
      const banner = doc.getElementById("ossDemoBanner");
      if (banner) {
        banner.hidden = true;
        banner.style.display = "none";
      }
      updateBrandBadge(false);
      win?.__fwConnectDelegateEventStream?.();
      return { active: false };
    }

    function buildDisclosureCard() {
      const details = el("details", "", "oss-privacy-card");
      details.id = "ossPrivacyDisclosure";
      details.style.cssText =
        "margin-top:12px;padding:10px 12px;border:1px solid rgba(148,163,184,0.28);" +
        "border-radius:8px;font-size:12px;line-height:1.45;";
      const summary = el("summary", PRIVACY_DISCLOSURE.title + " (Plain-English Privacy)");
      summary.style.cssText = "cursor:pointer;font-weight:700;";
      const localHead = el("div", "Stored locally by default (loopback 127.0.0.1)");
      localHead.style.cssText = "margin-top:8px;font-weight:600;";
      const localList = el("ul");
      for (const item of PRIVACY_DISCLOSURE.localOnly) {
        localList.appendChild(el("li", item));
      }
      const extHead = el("div", "Configured connections");
      extHead.style.cssText = "margin-top:8px;font-weight:600;";
      const extList = el("ul");
      for (const item of PRIVACY_DISCLOSURE.optInExternal) {
        extList.appendChild(el("li", item));
      }
      const never = el("p", PRIVACY_DISCLOSURE.neverSent);
      never.style.cssText = "margin-top:8px;font-weight:600;";
      details.append(summary, localHead, localList, extHead, extList, never);
      return details;
    }

    function buildDryRunCard() {
      const details = el("details", "", "oss-dry-run-card");
      details.id = "ossDryRunPreview";
      details.style.cssText =
        "margin-top:10px;padding:10px 12px;border:1px solid rgba(148,163,184,0.28);" +
        "border-radius:8px;font-size:12px;line-height:1.45;";
      const summary = el("summary", "Dry-Run Setup Preview (key paths, read-only)");
      summary.style.cssText = "cursor:pointer;font-weight:700;";
      const list = el("ul");
      list.appendChild(el("li", "Directories: " + DRY_RUN_PREVIEW.directories.join(", ")));
      list.appendChild(el("li", "Port: " + DRY_RUN_PREVIEW.port));
      list.appendChild(el("li", "Hooks: " + DRY_RUN_PREVIEW.hooks));
      for (const file of DRY_RUN_PREVIEW.files) {
        list.appendChild(el("li", "File: " + file));
      }
      const note = el("p", DRY_RUN_PREVIEW.summary + " CLI: " + DRY_RUN_PREVIEW.command);
      note.style.cssText = "margin-top:6px;font-weight:600;";
      details.append(summary, list, note);
      return details;
    }

    function mountIntoDom() {
      ensureBanner();
      const obBody = doc.querySelector(".onboarding-body");
      if (obBody) {
        if (!doc.getElementById("ossPrivacyDisclosure")) {
          obBody.appendChild(buildDisclosureCard());
        }
        if (!doc.getElementById("ossDryRunPreview")) {
          obBody.appendChild(buildDryRunCard());
        }
      }
      const obFoot = doc.querySelector(".onboarding-foot");
      if (obFoot && !doc.getElementById("ossTryDemoBtn")) {
        const tryBtn = el("button", "Try Demo Mode", "keycap-btn");
        tryBtn.id = "ossTryDemoBtn";
        tryBtn.type = "button";
        tryBtn.title = "Explore with synthetic sample telemetry (zero API keys)";
        tryBtn.onclick = () => {
          enterDemoMode();
          const backdrop = doc.getElementById("onboardingBackdrop");
          if (backdrop) backdrop.classList.remove("is-open");
        };
        obFoot.insertBefore(tryBtn, obFoot.firstChild);
      }
      const modeMenu = doc.getElementById("headerModeMenu");
      if (modeMenu && !doc.getElementById("ossMenuDemoBtn")) {
        const menuDemo = el("button", "Try Demo Mode (Synthetic)", "mode-menu-onboard-btn");
        menuDemo.id = "ossMenuDemoBtn";
        menuDemo.type = "button";
        menuDemo.onclick = () => {
          modeMenu.classList.remove("is-open");
          doc.getElementById("headerModeBtn")?.setAttribute("aria-expanded", "false");
          return enterDemoMode();
        };
        modeMenu.appendChild(menuDemo);
      }
      if (daemonDemo || isDemoUrlParam(win?.location?.search)) {
        enterDemoMode();
      }
    }

    // Use only the daemon's inventory. Selections are draft intent, never proof of consent.
    function setupChoices(ui, facts, draft, step) {
      const { line, action, check, field, recheck, quick, sync } = ui;
      const yes = value => value == null ? "unknown" : value ? "yes" : "no";
      const list = values => values.join(", ") || "none";
      if (step === 1) {
        line("Connection · " + ui.connection);
        line("Linked identities · " + (facts.identities.map(i => i.node_id).join(", ") || "none"));
        line("Config sync · " + sync);
        line("Incoming consent · " + (facts.state === "active" ? yes(facts.incoming?.allow) : facts.state));
        if (facts.incoming) {
          const i = facts.incoming;
          line("Saved senders · " + list(i.senders) + " · Providers · " + list(i.providers) + " · Roots · " + list(i.roots));
          line("Portable · " + yes(i.portable) + " · Schedules · " + yes(i.schedules));
        }
        line("Runnable capacity · " + list(facts.providers.filter(p => p.local_eligible && p.admitted).map(p => p.provider)));
        facts.reasons.forEach(reason => line(reason));
        line("Saved role · " + (facts.role || "none") + " · Policy · " + facts.state);
        line("Choose a role. Existing settings stay in effect until you apply a reviewed plan.");
        const roles = { local_only: "Local only", peer_only: "Peer only (sync settings)",
          send_only: "Send only", receive_read_only: "Receive read-only", send_and_receive: "Both" };
        for (const [value, label] of Object.entries(roles)) {
          const input = check(label, value === draft.role, () => { draft.role = value; });
          input.type = "radio";
          input.name = "peer-setup-role";
        }
      } else if (step === 2) {
        action("Quick Connect", quick);
        action("Recheck", () => recheck(false));
        action("Refresh", () => recheck(true));
        line("Refresh probes pending models and may contact providers. Choose exact models to offer.");
        for (const p of facts.providers) {
          const runner = facts.runners.find(r => r.id === p.provider);
          const age = Date.now() - Date.parse(p.catalog_fetched_at);
          line(p.provider + " · " + p.instance + " · installed " + yes(p.installed) +
            " · enabled " + yes(runner?.enabled) + " · authenticated " + yes(p.authenticated) +
            " · held " + yes(p.admitted == null ? null : !p.admitted));
          line("Local " + yes(p.local_eligible) + " · Remote " + yes(p.remote_eligible) + " · " + list(p.reasons));
          line("Catalog cache · " + p.catalog_id + " · " + (Number.isFinite(age)
            ? Math.max(0, Math.floor(age / 60000)) + " min old" : "age unknown"));
          for (const m of p.models) {
            const key = JSON.stringify([p.provider, p.instance, m.id]);
            check(m.id + (m.retired ? " (retired)" : ""), draft.models.has(key),
              on => on ? draft.models.add(key) : draft.models.delete(key)).disabled = m.retired;
          }
        }
        for (const r of facts.runners.filter(r => r.kind !== "builtin")) {
          line(r.name + " · installed " + yes(r.installed) + " · enabled " + yes(r.enabled) + " · " + list(r.reasons));
        }
      } else if (step === 3) {
        line("Registered projects");
        for (const p of facts.projects) {
          line([p.name, p.id, p.root, p.repo_tag, p.archived && "archived", p.shared && "shared"].filter(Boolean).join(" · "));
        }
        line("Approved roots · select projects to register and share when receiving");
        for (const root of facts.roots) {
          line([root.name, root.repo, ...root.reasons].filter(Boolean).join(" · "));
          if (!root.repo) continue;
          const p = facts.projects.find(p => p.id === root.project_id);
          const project = draft.projects.get(root.name) || { root: root.name, repo: root.repo, preferred_id: p?.id || root.name, name: p?.name || root.name };
          check("Use " + root.name, draft.projects.has(root.name),
            on => on ? draft.projects.set(root.name, project) : draft.projects.delete(root.name));
          if (!p) field("Project ID for " + root.name, project.preferred_id, value => {
            project.preferred_id = value;
            if (draft.projects.has(root.name)) draft.projects.set(root.name, project);
          });
        }
        line("Missing a root? Preview a manual addition to the workspace_roots object in config.json. Keep existing entries. No paths are sent or saved.");
        const update = () => {
          const absolute = /^(?:[a-z]:[\\/]|\/|\\\\)/i.test(path.value);
          diff.textContent = name.value.trim() && absolute && !facts.roots.some(r => r.name === name.value)
            ? "+ " + JSON.stringify(name.value) + ": " + JSON.stringify(path.value) : "Enter a new name and absolute path.";
        };
        const name = field("New root name", "", update);
        const path = field("Local path", "", update);
        const diff = line("");
        action("Recheck", () => recheck(false));
      } else if (["receive_read_only", "send_and_receive"].includes(draft.role)) {
        line("Trusted senders · select only linked computers you trust");
        line("They can send read-only prompts to the chosen models and receive results. Select at least one sender, model and project or task scope.");
        for (const i of facts.identities) {
          check(i.node_id + " · pinned " + yes(i.pinned) + " · " + list(i.reasons), draft.senders.has(i.node_id),
            on => on ? draft.senders.add(i.node_id) : draft.senders.delete(i.node_id)).disabled = !i.eligible;
        }
        check("Include portable tasks without a project", draft.portable, value => { draft.portable = value; });
        check("Include schedules and failover leases", draft.schedules, value => { draft.schedules = value; });
      } else line("Incoming work will be disabled.");
    }

    function setupDesired(facts, draft) {
      const runners = [];
      for (const {provider, instance, models} of facts.providers) {
        const ids = models.filter(m => !m.retired && draft.models.has(JSON.stringify([provider, instance, m.id]))).map(m => m.id);
        if (ids.length) runners.push({provider, instance, models: ids});
      }
      const projects = [...draft.projects.values()];
      const allow = ["receive_read_only", "send_and_receive"].includes(draft.role);
      const incoming = allow ? {
        allow, senders: [...draft.senders], providers: runners.map(r => r.provider),
        roots: projects.map(p => p.root), portable: draft.portable, schedules: draft.schedules,
      } : {allow: false};
      return {schema_version: 1, role: draft.role, runners, projects, incoming};
    }

    return {
      setupChoices, setupDesired, DEMO_BANNER_TEXT,
      DEMO_BADGE_TEXT,
      DEMO_NOTICE_TEXT,
      PRIVACY_DISCLOSURE,
      DRY_RUN_PREVIEW,
      isDemoUrlParam,
      isDemoPayload,
      get generation() { return generation; },
      isActive: () => active,
      getLastDemoPayload: () => lastDemoPayload,
      enterDemoMode,
      exitDemoMode,
      mountIntoDom,
    };
  }

  if (typeof module !== "undefined" && module.exports) {
    module.exports = {
      DEMO_BANNER_TEXT,
      DEMO_BADGE_TEXT,
      DEMO_NOTICE_TEXT,
      PRIVACY_DISCLOSURE,
      DRY_RUN_PREVIEW,
      isDemoUrlParam,
      isDemoPayload,
      createController,
    };
  }

  if (typeof window !== "undefined" && typeof document !== "undefined") {
    const controller = createController({ window, document });
    window.fwOssOnboarding = controller;
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", () => controller.mountIntoDom(), { once: true });
    } else {
      controller.mountIntoDom();
    }
  }
})();
