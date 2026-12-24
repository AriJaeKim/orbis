  function fieldWrap(label, control) {
    const w = el("label", "fws-field");
    w.append(el("span", "fws-label", label), control);
    return w;
  }
  function openExportConfigs() {
    const d = makeDialog("fwIeCfgDlg", "Export Configs (MD)");
    d.body.appendChild(el("p", "ie-dlg-text",
      "Downloads a Markdown file of your configs. Secrets are masked as [redacted]. Fleet Watch's own code and internals are never included. Board " +
        "Settings are this browser's layout, theme and panels, plus the server tile layout."));
    const boxes = IE.configSections.map(([key, label]) => check(label, key, true));
    boxes.forEach((b) => d.body.appendChild(b.lab));
    const go = btn("Export .md", "is-accent", async () => {
      const sections = boxes.filter((b) => b.cb.checked).map((b) => b.cb.value);
      d.err.textContent = "";
      if (!sections.length) { d.err.textContent = ERR.invalid_sections; return; }
      go.disabled = true;
      setMsg(d.msg, "Building export…");
      try {
        const body = { sections };
        let dropped = [];
        if (sections.includes("board_settings")) { const g = gatherBoard(); body.board = { browser: g.browser }; dropped = g.dropped; }
        const res = await postJson(IE.api.configs, body);
        download(res.filename, res.mime || "text/markdown", res.content);
        setMsg(d.msg, exportSummary(res) + (dropped.length ? " · " + dropped.length + " board setting" + (dropped.length === 1 ? "" : "s") + " too large to export" : ""), "ok");
        setStatus("Exported configs: " + res.filename, "ok");
      } catch (e) { d.err.textContent = "Export failed: " + e.message; setMsg(d.msg, ""); }
      finally { go.disabled = false; }
    });
    d.foot.append(btn("Cancel", "", () => d.close()), go);
    d.open();
  }
  function exportSummary(res) {
    const sk = Array.isArray(res.skipped) ? res.skipped.length : 0;
    return "Downloaded " + res.filename + " (" + kb(Number(res.bytes) || 0) + ") · " + (Number(res.redactions) || 0) + " secret" + (res.redactions === 1 ? "" : "s") + " masked" + (
      sk ? " · " + sk + " item" + (sk === 1 ? "" : "s") + " skipped" : "");
  }
  function openExportInfo() {
    const d = makeDialog("fwIeInfoDlg", "Export Info");
    d.body.appendChild(el("p", "ie-dlg-text", "Downloads a JSON file of workspace and operational data. Secrets, tailnet addresses and credential files are left out or masked."));
    const top = IE.infoSections.map(([key, label]) => check(label, key, key !== "pipeline"));
    const pipe = top.find((b) => b.cb.value === "pipeline");
    const sub = el("div", "ie-sub");
    const parts = IE.pipelineParts.map(([key, label]) => check(label, key, false));
    const globWrap = el("div", "ie-glob");
    const glob = el("input", "fws-input mono");
    glob.type = "text"; glob.maxLength = IE.otherGlobMax; glob.autocomplete = "off";
    glob.placeholder = "e.g. logs/*.log  or  daemon/*.json";
    glob.setAttribute("aria-label", "Other path or glob");
    globWrap.append(glob, el("span", "fws-hint", "Matched inside ~/.fleet-watch and the active workspace folder. Text files only (.md .json .jsonl .txt .csv .log .yml .yaml .toml)."));
    const other = parts.find((p) => p.cb.value === "other");
    const sync = () => {
      const n = parts.filter((p) => p.cb.checked).length;
      pipe.cb.checked = n > 0;
      pipe.cb.indeterminate = n > 0 && n < parts.length;
      globWrap.hidden = !other.cb.checked;
    };
    parts.forEach((p) => { p.cb.addEventListener("change", sync); sub.appendChild(p.lab); if (p === other) sub.appendChild(globWrap); });
    // Ticking the parent ticks every built-in part; "Other" needs a path, so it stays a separate choice.
    pipe.cb.addEventListener("change", () => { parts.forEach((p) => { p.cb.checked = pipe.cb.checked && p !== other; }); sync(); });
    top.forEach((b) => { d.body.appendChild(b.lab); if (b === pipe) d.body.appendChild(sub); });
    sync();
    const go = btn("Export .json", "is-accent", async () => {
      d.err.textContent = "";
      const sections = top.filter((b) => b.cb.checked).map((b) => b.cb.value);
      const pipeline = parts.filter((p) => p.cb.checked).map((p) => p.cb.value);
      if (!sections.length) { d.err.textContent = ERR.invalid_sections; return; }
      const body = { sections };
      if (sections.includes("pipeline")) {
        if (!pipeline.length) { d.err.textContent = ERR.invalid_pipeline_parts; return; }
        body.pipeline = pipeline;
        if (pipeline.includes("other")) {
          const g = glob.value.trim();
          if (!g || g.split(/[\\/]/).includes("..")) { d.err.textContent = ERR.invalid_other_glob; glob.focus(); return; }
          body.other_glob = g;
        }
      }
      go.disabled = true;
      setMsg(d.msg, "Building export…");
      try {
        const res = await postJson(IE.api.info, body);
        download(res.filename, res.mime || "application/json", res.content);
        setMsg(d.msg, exportSummary(res), "ok");
        setStatus("Exported info: " + res.filename, "ok");
      } catch (e) {
        const msg = String((e && e.message) || e || "");
        if (/method_not_allowed|HTTP 405|HTTP 404/i.test(msg)) {
          const ld = window.liveData || {};
          const fallbackPayload = {
            format: "fw-info-export/1-client-fallback",
            exported_at: new Date().toISOString(),
            sections,
            agent_files: sections.includes("agent_files") ? {
              skills_count: Array.isArray(ld.skills) ? ld.skills.length : 0,
              hooks: ld.hooks ? {
                enabled: ld.hooks.enabled,
                selected_count: ld.hooks.selected_count,
                total_count: ld.hooks.total_count
              } : null
            } : undefined,
            machines: sections.includes("machines") ? ((ld.fleet && ld.fleet.nodes) || ld.machines || []) : undefined,
            pipeline: sections.includes("pipeline") ? { parts: pipeline, gate_queue: ld.gate_queue || null, open_prs: ld.open_prs || ld.prs || [] } : undefined
          };
          const fname = "fleet-watch-info-" + new Date().toISOString().slice(0, 10) + ".json";
          const content = JSON.stringify(fallbackPayload, null, 2);
          download(fname, "application/json", content);
          setMsg(d.msg, "Downloaded client snapshot " + fname + " (" + kb(content.length) + ") — server POST /v1/export/info unavailable", "ok");
          setStatus("Exported info snapshot: " + fname, "ok");
        } else {
          d.err.textContent = "Export failed: " + msg;
          setMsg(d.msg, "");
        }
      }
      finally { go.disabled = false; }
    });
    d.foot.append(btn("Cancel", "", () => d.close()), go);
    d.open();
  }

  /* ---------- Settings card ---------- */
  function setStatus(text, tone) {
    const n = $("fwIeStatus");
    if (n) setMsg(n, text, tone);
  }
  function row(label, buttons) {
    const r = el("div", "ie-row");
    const acts = el("div", "ie-row-acts");
    buttons.forEach((b) => acts.appendChild(b));
    r.append(el("div", "ie-row-label", label), acts);
    return r;
  }
  function mount() {
    const anchor = $("settingsDelegationGroup");
    if (!anchor || $("fwImportExportGroup")) return;
    const grp = el("div", "setting-group ie-group");
    grp.id = "fwImportExportGroup";
    grp.append(
      el("div", "setting-group-label", "Import & Export"),
      el("div", "setting-desc",
        "Bring schedules in from a connected service or a file, and download your configs or workspace info. Imported schedules are added paused. " +
          "Exports mask secrets and never include Fleet Watch's own code."),
      row("Import from Service", [btn("Import from Service", "is-accent", openServiceImport, "Import from T3 Code, Claude Code, Codex or Gemini / AGY")]),
      row("Import Settings", [
        btn("Import Using Fully AI", "", () => openTextImport("ai"), "Any text; the low-tier AI model converts it"),
        btn("Import Using MD (AI Assisted)", "", () => openTextImport("md"), "Markdown file; parsed, AI helps when needed")
      ]),
      row("Export Settings", [
        btn("Export Configs (MD)", "", openExportConfigs, "Scheduled Tasks, Skills, Coach Lessons, Stores, Hooks, Board Settings"),
        btn("Export Info", "", openExportInfo, "Agent Files, Machines, Pipeline Files")
      ])
    );
    const status = el("div", "ie-msg");
    status.id = "fwIeStatus";
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");
    grp.appendChild(status);
    anchor.after(grp);
  }
  function boot() { IE.mountRetriesMs.forEach((ms) => setTimeout(() => { try { mount(); } catch (e) { console.warn("[import-export] mount", e); } }, ms)); }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot); else boot();
  window.fwImportExport = Object.freeze({ parseExportMd, parseBoardMd, normalizeSchedule, openServiceImport, openExportConfigs, openExportInfo, openTextImport });
})();
