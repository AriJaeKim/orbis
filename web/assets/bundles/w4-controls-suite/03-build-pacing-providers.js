  function buildPacingProviders(savedMap, registeredIds) {
    var list = PACING_PROVIDERS.map(function (p) { return [p[0], p[1]]; });
    var seen = new Set(list.map(function (p) { return p[0]; }));
    function addId(raw) {
      var id = typeof raw === "string" ? raw.trim() : "";
      if (!id || seen.has(id)) return;
      seen.add(id);
      list.push([id, id]);
    }
    if (Array.isArray(registeredIds)) registeredIds.forEach(addId);
    if (isObj(savedMap)) Object.keys(savedMap).forEach(addId);
    return list;
  }

  function mountProviderPacing(container, initialPacing, onSave, resetBurn, registeredIds) {
    ensureStyle();
    var base = isObj(initialPacing) ? Object.assign({}, initialPacing) : {};
    if (isDemo()) {
      var stored = lsGet("provider_pacing", null);
      if (isObj(stored)) base = Object.assign({}, base, stored);
    }
    var providers = buildPacingProviders(base, registeredIds);
    var state = {};
    providers.forEach(function (p) { state[p[0]] = coercePacing(base[p[0]]); });
    var timers = {};
    var cards = {};

    function updateResetBurn(report) {
      resetBurn = report;
      providers.forEach(function (p) {
        var card = cards[p[0]];
        if (!card || !card.resetBurnState) return;
        var row = report && report.providers?.[p[0] === "gemini" ? "antigravity" : p[0]];
        card.resetBurnState.textContent = !row || row.pre_reset_burn_active == null
          ? "Reset window status unknown"
          : row.pre_reset_burn_active
            ? "Using remaining quota before reset"
            : row.pre_reset_burn_window_mins === RESET_BURN_DISABLED_MINS ? "Off" : "Reset window inactive";
      });
    }

    function buildResetBurn(id, uid, c) {
      var reportId = id === "gemini" ? "antigravity" : id;
      var row = resetBurn && resetBurn.providers?.[reportId];
      if (!row && !(isDemo() && ["claude", "codex", "gemini"].includes(id))) return null;
      var low = resetBurn ? resetBurn.min_window_mins : RESET_BURN_DISABLED_MINS;
      var high = resetBurn ? resetBurn.max_window_mins : DEMO_RESET_BURN_MAX_MINS;
      var saved = base[id] && base[id].pre_reset_burn_window_mins;
      var field = h("input", {
        type: "number", class: "fw4-input fw4-num", id: uid + "-reset",
        min: String(low), max: String(high), step: "1", required: "",
        props: { value: String(saved ?? (row ? row.pre_reset_burn_window_mins : low)) }
      });
      var save = h("button", { type: "button", class: "fw4-btn fw4-sm", text: "Save window" });
      var feedback = h("div", { class: "fw4-status fw4-label", role: "status" });
      c.resetBurnState = h("div", { class: "fw4-status fw4-label" });
      save.addEventListener("click", async function () {
        if (!field.reportValidity()) return;
        var minutes = field.valueAsNumber;
        save.disabled = true;
        try {
          var patch = { pre_reset_burn_window_mins: minutes };
          var full = Object.assign({}, base, { [id]: Object.assign({}, base[id], state[id], patch) });
          var result = await persist("provider_pacing", { provider_pacing: { [id]: patch } }, full);
          if (result.ok) base = full;
          feedback.textContent = describeResult(result);
        } finally {
          save.disabled = false;
        }
      });
      return h("div", { class: "fw4-stack" }, [
        h("label", { for: uid + "-reset", class: "fw4-label", text: "Use remaining quota before reset (minutes)" }),
        h("div", { class: "fw4-row" }, [field, save]),
        h("div", { class: "fw4-label", text: low + " turns this off." }),
        c.resetBurnState, feedback
      ]);
    }

    function readInputs(id) {
      var c = cards[id];
      var reserve = c.reserve.value.trim() === "" ? NaN : Number(c.reserve.value);
      var cap = c.cap.value.trim() === "" ? NaN : Number(c.cap.value);
      var streams = c.unlimited.checked ? null : (c.streams.value.trim() === "" ? NaN : Number(c.streams.value));
      return { mode: state[id].mode, reserve_5h_pct: reserve, hard_cap_pct: cap, max_streams: streams };
    }
    function schedule(id, field) {
      var c = cards[id];
      clearTimeout(timers[id]);
      const revision = ++c.revision;
      c.edits.set(field, revision);
      c.streams.disabled = c.unlimited.checked;
      var draft = readInputs(id);
      var savedPacing = coercePacing(base[id]);
      if (field === "max_streams" && Object.is(draft.max_streams, savedPacing.max_streams)) {
        c.edits.delete("max_streams");
      }
      var errs = validatePacing(draft, savedPacing);
      clear(c.errors);
      if (errs.length) {
        errs.forEach(function (e) { c.errors.appendChild(h("div", { text: "✗ " + e })); });
        c.status.textContent = "Not saved — fix the highlighted values.";
        c.status.className = "fw4-status fw4-bad";
        return;
      }
      state[id] = draft;
      if (c.edits.size === 0) {
        c.status.className = "fw4-status fw4-label";
        c.status.textContent = "";
        return;
      }
      c.status.className = "fw4-status fw4-label";
      c.status.textContent = "Saving…";
      timers[id] = setTimeout(() => {
        c.pending = c.pending.then(async () => {
          if (revision !== c.revision) return;
          const fields = Object.fromEntries([...c.edits.keys()].map(k => [k, draft[k]]));
          const full = { ...base, [id]: { ...base[id], ...fields } };
          const payload = { provider_pacing: { [id]: fields } };
          const r = isDemo() ? await persist("provider_pacing", payload, full) : await postToggles(payload);
          const saved = isDemo() ? full[id] : r.toggles?.provider_pacing?.[id];
          if (r.ok && (!saved || Object.keys(fields).some(k => (saved[k] ?? null) !== fields[k]))) {
            r.ok = false;
            r.error = "Server did not confirm these values";
          }
          if (r.ok) {
            base[id] = { ...base[id], ...saved };
            for (const k of Object.keys(fields)) if (c.edits.get(k) <= revision) c.edits.delete(k);
          }
          if (revision !== c.revision) return;
          c.status.className = "fw4-status " + (r.ok ? "fw4-ok" : "fw4-warn");
          c.status.textContent = r.ok ? describeResult({ ...r, mode: isDemo() ? "local" : "live" }) : "Not saved — " + (r.error?.code || r.error);
          if (typeof onSave === "function") onSave(id, fields, r);
        }).catch(() => { if (revision === c.revision) c.status.textContent = "Save failed"; });
      }, 350);
    }
    function paintMode(id) {
      var c = cards[id];
      PACING_MODES.forEach(function (m) { c.modeBtns[m[0]].setAttribute("aria-pressed", state[id].mode === m[0] ? "true" : "false"); });
      c.modeLabel.textContent = "Pace Mode" +
        (c.modeBtns[state[id].mode] ? "" : ": " + state[id].mode + " (not supported here)");
    }
    function paintReserveHint(c) {
      var free = parseFloat(c.reserve.value);
      c.reserveHint.textContent = free > RESERVE_WARN_PCT && free <= 100
        ? "Keeps " + free + "% of the 5h window free. Workers stop at " + (100 - free) + "% used." : "";
    }
    function buildCard(id, label) {
      var st = state[id];
      var uid = "fw4-pc-" + id + "-" + hashBase36(String(Math.random()));
      var c = { modeBtns: {}, revision: 0, edits: new Map(), pending: Promise.resolve() };
      var seg = h("div", { class: "fw4-seg", role: "group", "aria-label": label + " pace mode" });
      PACING_MODES.forEach(function (m) {
        c.modeBtns[m[0]] = h("button", { type: "button", class: "fw4-btn fw4-sm", text: m[1], "aria-pressed": "false",
          on: { click: function () { state[id].mode = m[0]; paintMode(id); schedule(id, "mode"); } } });
        seg.appendChild(c.modeBtns[m[0]]);
      });
      function percentage(suffix, field) {
        return h("input", { type: "number", class: "fw4-input fw4-num", min: "0", max: "100", step: "any", id: uid + suffix,
          props: { value: String(st[field]) }, on: { input: function () { schedule(id, field); } } });
      }
      c.reserve = percentage("-r", "reserve_5h_pct");
      c.reserveHint = h("div", { class: "fw4-status fw4-bad", id: uid + "-rh", role: "status" });
      c.reserve.setAttribute("aria-describedby", uid + "-rh");
      c.reserve.addEventListener("input", function () { paintReserveHint(c); });
      paintReserveHint(c);
      c.cap = percentage("-c", "hard_cap_pct");
      c.unlimited = h("input", { type: "checkbox", id: uid + "-u", props: { checked: st.max_streams === null }, on: { change: function () {
        if (!c.unlimited.checked && c.streams.value.trim() === "") c.streams.value = String(STREAMS_DEFAULT);
        schedule(id, "max_streams");
      } } });
      c.streams = h("input", { type: "number", class: "fw4-input fw4-num", min: "1", max: String(STREAMS_MAX), step: "1",
        id: uid + "-s", "aria-label": label + " max parallel streams", placeholder: "∞",
        props: { value: st.max_streams === null ? "" : String(st.max_streams), disabled: st.max_streams === null },
        on: { input: function () { schedule(id, "max_streams"); } } });
      c.errors = h("div", { class: "fw4-status fw4-bad", role: "alert" });
      c.status = h("div", { class: "fw4-status fw4-label", "aria-live": "polite" });
      c.modeLabel = h("div", { class: "fw4-label" });
      cards[id] = c;
      paintMode(id);
      c.el = h("div", { class: "fw4-card fw4-stack", data: { provider: id } }, [
        h("strong", { text: label }),
        c.modeLabel, seg,
        h("div", { class: "fw4-row" }, [
          h("label", { for: uid + "-r", class: "fw4-label", text: "Keep free (5h) %" }), c.reserve,
          h("label", { for: uid + "-c", class: "fw4-label", text: "Weekly Hard Cap %" }), c.cap
        ]),
        c.reserveHint,
        h("div", { class: "fw4-row" }, [
          h("span", { class: "fw4-label", text: "Max Parallel Streams" }),
          h("label", { class: "fw4-row", for: uid + "-u" }, [c.unlimited, "∞ Unlimited"]),
          c.streams
        ]),
        buildResetBurn(id, uid, c), c.errors, c.status
      ]);
      return c.el;
    }

    var grid = h("div", { class: "fw4 fw4-grid" }, providers.map(function (p) { return buildCard(p[0], p[1]); }));
    clear(container);
    container.appendChild(grid);
    updateResetBurn(resetBurn);

    return {
      el: grid,
      updateResetBurn: updateResetBurn,
      getValue: function () { var o = {}; providers.forEach(function (p) { o[p[0]] = Object.assign({}, state[p[0]]); }); return o; },
      setValue: function (next) {
        next = isObj(next) ? next : {};
        Object.keys(next).forEach(function (key) {
          var id = typeof key === "string" ? key.trim() : "";
          if (!id || cards[id]) return;
          providers.push([id, id]);
          state[id] = coercePacing(next[id]);
          grid.appendChild(buildCard(id, id));
        });
        providers.forEach(function (p) {
          var id = p[0]; var st = coercePacing(next[id]); state[id] = st; base[id] = Object.assign({}, next[id]); var c = cards[id];
          c.reserve.value = String(st.reserve_5h_pct); paintReserveHint(c); c.cap.value = String(st.hard_cap_pct);
          c.unlimited.checked = st.max_streams === null; c.streams.disabled = st.max_streams === null;
          c.streams.value = st.max_streams === null ? "" : String(st.max_streams);
          clear(c.errors); paintMode(id);
        });
      }
    };
  }

  /* ═════════════════════════ 4. Update or install CLI / harness + "Run as Script" ═════════════════════════ */

  // Official update-or-install commands. Each is idempotent: it updates the CLI when it is already
  // installed and installs it when missing. Each script line is built only from these constants (never user input).
  var INSTALL = {
    orbis: { name: "Orbis CLI & Daemon", ps: "irm https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.ps1 | iex", sh:
      "curl -fsSL https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.sh | sh", needs: null, verify: "fleet-watch --version" },
    claude: { name: "Claude Code", ps: "if (Get-Command claude -ErrorAction SilentlyContinue) { claude update } else { irm https://claude.ai/install.ps1 | iex }", sh:
      "if command -v claude >/dev/null 2>&1; then claude update; else curl -fsSL https://claude.ai/install.sh | bash; fi", needs: null, verify: "claude --version" },
    codex: { name: "Codex", ps: "npm.cmd install -g @openai/codex@latest", sh: "npm install -g @openai/codex@latest",
      needsPs: "npm.cmd", needs: "npm", verifyPs: "codex.cmd --version", verify: "codex --version" },
    gemini: { name: "Gemini CLI", ps: "npm.cmd install -g @google/gemini-cli@latest", sh: "npm install -g @google/gemini-cli@latest",
      needsPs: "npm.cmd", needs: "npm", verifyPs: "gemini.cmd --version", verify: "gemini --version" },
    bonsai: { name: "Bonsai (local model)", ps: "ollama pull bonsai", sh: "ollama pull bonsai", needs: "ollama", verify: "ollama list", note:
      "Requires Ollama first; confirm the model tag with your Bonsai source before running." },
    ollama: { name: "Ollama", ps: "irm https://ollama.com/install.ps1 | iex", sh: "curl -fsSL https://ollama.com/install.sh | sh", needs: null, verify: "ollama --version" }
  };

  function scriptFilename(providerId, platform) {
    return "update-or-install-" + providerId + (platform === "ps" ? ".ps1" : ".sh");
  }

  function powershellRunHint(providerId) {
    return "After review, run from the download folder: powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\\" + scriptFilename(providerId, "ps");
  }

  function buildScript(providerId, platform) {
    var def = INSTALL[providerId];
    if (!def) return [];
    var lines;
    if (platform === "ps") {
      lines = [
        "# Fleet Watch — update or install " + def.name + " (PowerShell)",
        "# Updates " + def.name + " if it is already installed, otherwise installs it.",
        "# Generated for review. Nothing runs until you execute this file yourself.",
        "# " + powershellRunHint(providerId),
        "$ErrorActionPreference = 'Stop'",
        "Write-Host 'Updating or installing " + def.name + "...'"
      ];
      var needs = def.needsPs || def.needs;
      if (needs) {
        lines.push("if (-not (Get-Command " + needs + " -ErrorAction SilentlyContinue)) { throw '" + needs + " is required first.' }");
      }
      // A PowerShell wrapper may leave a stale native code or mask a failure in $?.
      lines.push(
        "$global:LASTEXITCODE = 0",
        def.ps,
        'if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { throw "Install failed (exit $LASTEXITCODE)." }',
        "Write-Host 'Verifying " + def.name + "...'",
        "$global:LASTEXITCODE = 0",
        def.verifyPs || def.verify,
        'if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { throw "Verification failed (exit $LASTEXITCODE)." }',
        "Write-Host 'Done.'"
      );
    } else {
      lines = [
        "#!/usr/bin/env bash",
        "# Fleet Watch — update or install " + def.name + " (bash)",
        "# Updates " + def.name + " if it is already installed, otherwise installs it.",
        "# Generated for review. Nothing runs until you execute this file yourself.",
        "set -euo pipefail",
        "echo 'Updating or installing " + def.name + "...'"
      ];
      if (def.needs) {
        lines.push("command -v " + def.needs + " >/dev/null 2>&1 || { echo '" + def.needs + " is required first.' >&2; exit 1; }");
      }
      lines.push(def.sh, "echo 'Verifying " + def.name + "...'", def.verify, "echo 'Done.'");
    }
    return lines;
  }

  function downloadScript(filename, text) {
    var blob = new root.Blob([text], { type: "text/plain;charset=utf-8" });
    var url = root.URL.createObjectURL(blob);
    var a = h("a", { href: url, download: filename });
    a.style.display = "none";
    root.document.body.appendChild(a);
    a.click();
    root.document.body.removeChild(a);
    root.setTimeout(function () { root.URL.revokeObjectURL(url); }, 4000);
  }

  function openScriptModal(providerId, platform, opener) {
    var def = INSTALL[providerId];
    var overlay = h("div", { class: "fw4 fw4-overlay" });
    var modal = h("div", { class: "fw4-modal", role: "dialog", "aria-modal": "true", "aria-label": "Update / install script preview for " + def.name });
    var plat = platform;
    var listEl = h("div", { class: "fw4-script fw4-code", role: "region", "aria-label": "Script lines" });
    var statusEl = h("div", { class: "fw4-status", "aria-live": "polite" });
    var segEl = h("div", { class: "fw4-seg", role: "group", "aria-label": "Script type" });
    var dlBtn = h("button", { type: "button", class: "fw4-btn fw4-primary" });
    var aiInstallBtn = h("button", { type: "button", class: "fw4-btn", text: "Ask AI to Install / Update" });
    var copyBtn = h("button", { type: "button", class: "fw4-btn", text: "Copy Script" });
    var closeBtn = h("button", { type: "button", class: "fw4-btn", text: "Close" });

    function filename() { return scriptFilename(providerId, plat); }
    function render() {
      var lines = buildScript(providerId, plat);
      statusEl.textContent = "";
      clear(listEl);
      lines.forEach(function (ln, i) {
        listEl.appendChild(h("div", { class: "fw4-line" }, [h("span", { class: "fw4-ln", text: String(i + 1) }), h("span", { class: "fw4-lt", text: ln })]));
      });
      dlBtn.textContent = "Download Script (" + filename() + ")";
      clear(segEl);
      [["ps", "PowerShell (.ps1)"], ["sh", "Bash (.sh)"]].forEach(function (p) {
        segEl.appendChild(h("button", { type: "button", class: "fw4-btn fw4-sm", text: p[1], "aria-pressed": plat === p[0] ? "true" : "false", on: { click: function () { plat = p[
          0]; render(); } } }));
      });
    }
    function close() {
      root.document.removeEventListener("keydown", onKey, true);
      if (overlay.parentNode) overlay.parentNode.removeChild(overlay);
      if (opener && opener.focus) { try { opener.focus(); } catch (_) { /* ignore */ } }
    }
    function onKey(e) {
      if (root.__fwLayerOccluded?.(overlay)) return;
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); close(); return; }
      if (e.key === "Tab") {
        var f = modal.querySelectorAll("button:not(:disabled)");
        if (!f.length) return;
        var first = f[0]; var last = f[f.length - 1];
        if (e.shiftKey && root.document.activeElement === first) { e.preventDefault(); last.focus(); }
        else if (!e.shiftKey && root.document.activeElement === last) { e.preventDefault(); first.focus(); }
      }
    }
    dlBtn.addEventListener("click", function () {
      downloadScript(filename(), buildScript(providerId, plat).join("\n") + "\n");
      statusEl.className = "fw4-status fw4-ok";
      statusEl.textContent = "Downloaded " + filename() + ". Nothing was run. " +
        (plat === "ps" ? powershellRunHint(providerId) : "Review it, then run it yourself.");
    });
    aiInstallBtn.addEventListener("click", async function () {
      var cmd = plat === "ps" ? def.ps : def.sh;
      var verify = plat === "ps" && def.verifyPs ? def.verifyPs : def.verify;
      var osLabel = plat === "ps" ? "Windows PowerShell" : "macOS/Linux";
      var aiPrompt = "Update or install " + def.name + " for " + osLabel + " using the official command (" + cmd + "), verify with `" + verify +
        "`, and report the installed version. Ask before changing shell profiles or persistent services.";
      var draftEl = root.document.getElementById("orchDraft");
      if (draftEl && !draftEl.value && !root.__fwHasComposerAttachments?.()) {
        draftEl.value = aiPrompt;
        draftEl.dispatchEvent(new root.Event("input", { bubbles: true }));
        close();
        if (typeof root.switchTab === "function") root.switchTab("chats");
        draftEl.focus();
        return;
      }
      const copied = await Promise.resolve(copyText(aiPrompt)).catch(() => false);
      statusEl.className = "fw4-status " + (copied ? "fw4-ok" : "fw4-bad");
      statusEl.textContent = copied ? "Copied AI install prompt. Your draft is unchanged." : "Copy failed. Your draft is unchanged.";
    });
    copyBtn.addEventListener("click", function () {
      Promise.resolve(copyText(buildScript(providerId, plat).join("\n") + "\n")).then(function (ok) {
        statusEl.className = "fw4-status " + (ok ? "fw4-ok" : "fw4-bad");
        statusEl.textContent = ok ? "Script copied." : "Copy failed — select the lines manually.";
      });
    });
    closeBtn.addEventListener("click", close);
    overlay.addEventListener("mousedown", function (e) { if (e.target === overlay) close(); });

    modal.appendChild(h("strong", { text: "Update / Install script — " + def.name }));
    modal.appendChild(h("div", { class: "fw4-label", text: "Every line below is exactly what the file contains. Nothing is executed by Orbis until you run it or send it to an AI." }));
    modal.appendChild(segEl);
    modal.appendChild(listEl);
    modal.appendChild(statusEl);
    modal.appendChild(h("div", { class: "fw4-row" }, [dlBtn, aiInstallBtn, copyBtn, closeBtn]));
    overlay.appendChild(modal);
    render();
    root.document.body.appendChild(overlay);
    root.document.addEventListener("keydown", onKey, true);
    closeBtn.focus();
  }

  /* "Run as Script": runs the server's fixed, read-only provider check and shows the output in place.
     Off switch (per browser): localStorage fw_run_script_disabled_v1 = "1" -> the button opens the preview instead. */
  var RUN = {
    url: "/v1/providers/script",
    disabledKey: "fw_run_script_disabled_v1",
    statusEvent: "fw4:provider-status",
    label: "Run as Script",
    busyLabel: "Running…",
    title: "Runs the safe, read-only check here: finds the CLI, prints its version and reads sign-in state. Never installs anything or sends a prompt.",
    statusText: { connected: "Connected", auth_required: "Sign-in needed", offline: "Not running", not_installed: "Not installed" },
    errors: {
      provider_script_disabled: "Run as Script is switched off on this server (FW_PROVIDER_SCRIPT=0).",
      already_running: "A check for this provider is already running.",
      invalid_provider: "This provider has no script check.",
      loopback_only: "Run as Script only works from this computer or your tailnet.",
      origin_not_allowed: "This page's origin is not allowed to run scripts."
    }
  };

  function runEnabled() {
    try { return root.localStorage.getItem(RUN.disabledKey) !== "1"; } catch (_) { return true; }
  }

  function defaultPlatform() {
    var ua = String((root.navigator && (root.navigator.userAgent || root.navigator.platform)) || "");
    return /win/i.test(ua) ? "ps" : "sh";
  }

  function providerErrorText(value) {
    const detail = value?.error ?? value;
    for (const text of [detail?.message, detail?.code, value?.message, detail]) {
      if (typeof text === "string" && text.trim()) return text;
    }
    return JSON.stringify(detail) || "Unknown error";
  }
  root.fwProviderErrorText = providerErrorText;

  function runFailure(providerId, error) {
    return { ok: false, provider: providerId, status: null, steps: [], next: null, error: error };
  }

  function runProviderScript(providerId) {
    if (isDemo()) return Promise.resolve(runFailure(providerId, "Demo mode: Run as Script needs the local Fleet Watch server."));
    return root.fetch(RUN.url, {
      method: "POST",
      cache: "no-store",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ provider: providerId })
    }).then(function (res) {
      return res.json().catch(function () { return null; }).then(function (body) {
        if (res.ok && body && Array.isArray(body.steps)) return body;
        var code = body?.error?.code || body?.error;
        var hint = res.status === 404 ? " · restart the Fleet Watch server to load Run as Script" : "";
        return runFailure(providerId, (Object.hasOwn(RUN.errors, code) && RUN.errors[code]) || (body ? providerErrorText(body) : "HTTP " + res.status) + hint);
      });
    }, function (err) {
      return runFailure(providerId, "Server unreachable: " + (err && err.message ? err.message : String(err)));
    });
  }

