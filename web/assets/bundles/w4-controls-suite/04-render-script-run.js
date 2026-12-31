  // Draws one result into `container` (textContent only). `platform` picks the update-or-install command
  // shown for the CLI ("ps" or "sh"; defaults to this browser's platform). It is offered when the CLI is
  // connected (to update it) and when it is missing or needs attention (to install it).
  function renderScriptRun(container, r, platform) {
    ensureStyle();
    container.classList.add("fw4", "fw4-runout");
    clear(container);
    r = r || runFailure(null, "No response");
    (Array.isArray(r.steps) ? r.steps : []).forEach(function (step) {
      var ok = step && step.ok === true;
      container.appendChild(h("div", { class: "fw4-runstep" }, [
        h("div", { class: "fw4-runhead" }, [
          h("span", { class: ok ? "fw4-ok" : "fw4-bad", role: "img", "aria-label": ok ? "passed" : "failed", text: ok ? "✓" : "✕" }),
          h("strong", { text: String(step && step.step || "Step") }),
          h("code", { class: "fw4-code fw4-runcmd", text: "$ " + String(step && step.command || "") }),
          step && typeof step.ms === "number" ? h("span", { class: "fw4-label", text: step.ms + " ms" }) : null
        ]),
        step && step.output ? h("pre", { class: "fw4-code fw4-runtext", text: String(step.output) }) : null
      ]));
    });
    var tone = r.error ? "fw4-bad" : r.ok ? "fw4-ok" : "fw4-warn";
    var parts = [];
    if (r.error) parts.push(providerErrorText(r));
    else {
      parts.push(RUN.statusText[r.status] || String(r.status || "Unknown"));
      if (r.next) parts.push(r.next);
      if (typeof r.duration_ms === "number") parts.push(r.duration_ms + " ms");
    }
    container.appendChild(h("div", { class: "fw4-runsum " + tone, text: parts.join(" · ") }));
    var def = INSTALL[r.provider];
    var nextText = String(r.next || "");
    var offerUpdateOrInstall = !r.error && def && (
      r.ok ||
      r.status === "not_installed" ||
      r.status === "offline" ||
      r.status === "auth_required" ||
      r.status === "disconnected" ||
      r.status === "not_configured" ||
      /install|sign in|start /i.test(nextText)
    );
    if (offerUpdateOrInstall) {
      var plat = platform || defaultPlatform();
      var cmd = plat === "sh" ? def.sh : def.ps;
      var installStatus = h("span", { class: "fw4-status fw4-label", "aria-live": "polite" });
      var installOut = h("pre", { class: "fw4-code fw4-runtext", hidden: true });
      var installBtn = h("button", {
        type: "button",
        class: "fw4-btn fw4-sm fw4-primary fw4-run-btn",
        text: "Update or install " + def.name,
        title: "Opens the update / install script for " + def.name + " to review and run yourself (the daemon has no install route)"
      });
      var copyCmdBtn = h("button", {
        type: "button",
        class: "fw4-btn fw4-sm fw4-run-btn",
        text: "Copy Update / Install Command"
      });
      var viewScriptBtn = h("button", {
        type: "button",
        class: "fw4-btn fw4-sm fw4-run-btn",
        text: "View Update / Install Script"
      });
      installBtn.addEventListener("click", function () { openScriptModal(r.provider, plat, installBtn); });
      copyCmdBtn.addEventListener("click", function () {
        Promise.resolve(copyText(cmd)).then(function (ok) {
          installStatus.className = "fw4-status " + (ok ? "fw4-ok" : "fw4-bad");
          installStatus.textContent = ok ? "Copied ✓" : "Copy failed";
          root.setTimeout(function () { if (installStatus.textContent === "Copied ✓" || installStatus.textContent === "Copy failed") installStatus.textContent = ""; }, 2000);
        });
      });
      viewScriptBtn.addEventListener("click", function () { openScriptModal(r.provider, plat, viewScriptBtn); });
      container.appendChild(h("div", { class: "fw4-row", style: "margin-top:6px;gap:6px;flex-wrap:wrap" }, [installBtn, copyCmdBtn, viewScriptBtn, installStatus]));
      container.appendChild(h("code", { class: "fw4-code fw4-runcmd", text: cmd }));
      container.appendChild(installOut);
    }
    return container;
  }

  function createInstallScriptControl(providerId) {
    ensureStyle();
    var def = INSTALL[providerId];
    if (!def) return h("div", { class: "fw4 fw4-label", text: "No update / install command for this provider." });
    var plat = defaultPlatform();
    var cmdEl = h("code", { class: "fw4-code", style: "word-break:break-all" });
    var seg = h("div", { class: "fw4-seg", role: "group", "aria-label": def.name + " update / install platform" });
    var copyBtn = h("button", { type: "button", class: "fw4-btn fw4-sm fw4-run-btn", text: "Copy" });
    var runBtn = h("button", { type: "button", class: "fw4-btn fw4-sm fw4-primary fw4-run-btn", text: RUN.label, title: RUN.title });
    var viewBtn = h("button", { type: "button", class: "fw4-btn fw4-sm fw4-run-btn", text: "View Update / Install Script", title:
      "Preview the full update-or-install script (updates the CLI if it is installed, installs it if missing) before downloading — nothing runs automatically" });
    var runOut = h("div", { class: "fw4-runout", role: "log", "aria-live": "polite", "aria-label": def.name + " script output", hidden: true });
    var status = h("span", { class: "fw4-status fw4-label", "aria-live": "polite" });
    function paint() {
      cmdEl.textContent = plat === "ps" ? def.ps : def.sh;
      clear(seg);
      [["ps", "Windows"], ["sh", "macOS / Linux"]].forEach(function (p) {
        seg.appendChild(h("button", { type: "button", class: "fw4-btn fw4-sm", text: p[1], "aria-pressed": plat === p[0] ? "true" : "false", on: { click: function () { plat = p[0]; paint(); } } }));
      });
    }
    copyBtn.addEventListener("click", function () {
      Promise.resolve(copyText(plat === "ps" ? def.ps : def.sh)).then(function (ok) {
        status.className = "fw4-status " + (ok ? "fw4-ok" : "fw4-bad");
        status.textContent = ok ? "Copied" : "Copy failed";
        root.setTimeout(function () { status.textContent = ""; }, 2000);
      });
    });
    runBtn.addEventListener("click", function () {
      if (!runEnabled()) { openScriptModal(providerId, plat, runBtn); return; }
      runBtn.disabled = true;
      runBtn.textContent = RUN.busyLabel;
      runOut.hidden = false;
      clear(runOut);
      runOut.appendChild(h("div", { class: "fw4-label", text: "Running the " + def.name + " check…" }));
      runProviderScript(providerId).then(function (r) {
        renderScriptRun(runOut, r, plat);
        if (r.status && typeof root.CustomEvent === "function") {
          runOut.dispatchEvent(new root.CustomEvent(RUN.statusEvent, { bubbles: true, detail: { provider: providerId, status: r.status } }));
        }
      }).then(function () {
        runBtn.disabled = false;
        runBtn.textContent = RUN.label;
      });
    });
    viewBtn.addEventListener("click", function () { openScriptModal(providerId, plat, viewBtn); });
    paint();
    return h("div", { class: "fw4 fw4-stack", data: { provider: providerId } }, [
      h("div", { class: "fw4-row" }, [h("strong", { text: def.name }), seg]),
      h("div", { class: "fw4-row" }, [cmdEl]),
      h("div", { class: "fw4-row" }, [runBtn, copyBtn, viewBtn, status]),
      runOut,
      def.note ? h("div", { class: "fw4-label", text: def.note }) : null
    ]);
  }

  /* ───────────────────────── public API ───────────────────────── */

  var api = {
    version: VERSION,
    configure: configure,
    mountRuleBuilder: mountRuleBuilder,
    createModelCheckboxDropdown: createModelCheckboxDropdown,
    mountProviderPacing: mountProviderPacing,
    mountBurnTimeGoals: mountBurnTimeGoals,
    createInstallScriptControl: createInstallScriptControl,
    runProviderScript: runProviderScript,
    renderScriptRun: renderScriptRun,
    RUN_SCRIPT: { url: RUN.url, statusEvent: RUN.statusEvent, disabledKey: RUN.disabledKey },
    // pure helpers (useful for tests and for the host page)
    normalizeRule: normalizeRule,
    draftFromIntent: draftFromIntent,
    containsSecret: function (v) { return containsSecret(v); },
    buildInstallScript: function (providerId, platform) { return buildScript(providerId, platform === "sh" ? "sh" : "ps").slice(); },
    MODEL_CATALOG: MODEL_CATALOG.slice(),
    TEMPLATES: JSON.parse(JSON.stringify(TEMPLATES)),
    INSTALL_COMMANDS: JSON.parse(JSON.stringify(INSTALL))
  };

  root.FW_WAVE4_CONTROLS = api;
  if (typeof module === "object" && module && module.exports) module.exports = api;
})(typeof window !== "undefined" ? window : (typeof globalThis !== "undefined" ? globalThis : this));
