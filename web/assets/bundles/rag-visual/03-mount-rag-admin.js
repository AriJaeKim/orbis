  /* ═════════ Fleet: Rag Server ═════════ */
  function mountRagAdmin(host, request) {
    function form(label, placeholder, action, maxChars) {
      const row = el("form", "frc-tools");
      const input = el("input", "frc-input");
      input.type = "text";
      input.maxLength = maxChars;
      input.placeholder = placeholder;
      input.setAttribute("aria-label", label);
      const button = el("button", "frc-btn", action);
      button.type = "submit";
      row.append(input, button);
      return { row, input, button };
    }
    function liveStatus() {
      const node = el("div", "frc-status");
      node.setAttribute("role", "status");
      return node;
    }

    const playground = el("section", "frc-admin");
    const query = form("Search the local index", "Search the local index", "Run Query", CFG.playgroundQueryChars);
    const queryStatus = liveStatus();
    const hits = el("div", "frc-cols");
    playground.append(el("h4", "frc-h", "Live Query Playground"), query.row, queryStatus, hits);
    query.row.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (query.button.disabled) return;
      const text = query.input.value.trim();
      hits.replaceChildren();
      if (!text) {
        queryStatus.textContent = "Enter a search query.";
        return;
      }
      query.button.disabled = true;
      queryStatus.textContent = "Searching...";
      try {
        const result = await request("/v1/rag/query", "POST", { query: text });
        if (!Array.isArray(result.hits) || !isNum(result.total_ms)) throw new Error("invalid_response");
        queryStatus.textContent = result.hits.length
          ? result.hits.length + (result.hits.length === 1 ? " match" : " matches")
          : "No matches found.";
        hits.append(el("div", "frc-pill", result.total_ms + " ms"));
        result.hits.forEach((hit) => {
          const row = el("article", "frc-col frc-query-hit");
          const badges = el("div", "frc-tools");
          [hit.source, hit.kind, isNum(hit.score) ? "Score " + hit.score : null].filter(Boolean)
            .forEach((text) => badges.append(el("span", "frc-pill", text)));
          row.append(el("b", "", hit.path), badges);
          if (hit.symbol) row.append(el("code", "", hit.symbol));
          if (hit.snippet) row.append(el("div", "frc-query-snippet", hit.snippet));
          hits.append(row);
        });
      } catch (error) {
        hits.replaceChildren();
        queryStatus.textContent = error.message === "rag_query_unavailable"
          ? "The local index is unavailable."
          : "The search failed. Try again.";
      } finally {
        query.button.disabled = false;
      }
    });

    const manager = el("details", "frc-admin");
    manager.append(el("summary", "frc-h", "Editable Source Manager"));
    const sourceStatus = liveStatus();
    const reload = el("button", "frc-btn", "Reload paths");
    reload.type = "button";
    const groups = [
      { key: "pc_roots", title: "Folders to search", label: "Folder to search" },
      { key: "excluded_paths", title: "Paths to exclude", label: "Path to exclude" }
    ].map(({ key, title, label }) => ({
      key, title, list: el("ul", "frc-paths"),
      ...form(label, "Enter an absolute path", "+ Add", CFG.sourcePathChars)
    }));
    const policyUrl = "/v1/rag/policy";
    let policy = null;
    let busy = false;
    function setBusy(value) {
      busy = value;
      reload.disabled = busy;
      groups.forEach(({ input, button, removeButtons }) => {
        input.disabled = button.disabled = busy || !policy;
        (removeButtons || []).forEach((remove) => { remove.disabled = busy || !policy; });
      });
    }
    function applyPolicy(result) {
      const next = result.policy;
      if (!next || !groups.every(({ key }) => Array.isArray(next[key]) &&
          next[key].every((path) => typeof path === "string"))) throw new Error("invalid_response");
      policy = next;
      groups.forEach((group) => {
        const { key, list } = group;
        list.replaceChildren();
        group.removeButtons = policy[key].map((path, index) => {
          const item = el("li", "frc-col");
          const remove = el("button", "frc-btn", "Remove");
          remove.type = "button";
          remove.setAttribute("aria-label", "Remove " + path);
          remove.addEventListener("click", () => save(key, policy[key].filter((_, i) => i !== index)));
          item.append(el("bdi", "", path), remove);
          list.append(item);
          return remove;
        });
        if (!policy[key].length) list.append(el("li", "frc-empty", "No paths configured."));
      });
    }
    async function load() {
      if (busy) return;
      setBusy(true);
      sourceStatus.textContent = "Loading paths...";
      try {
        applyPolicy(await request(policyUrl, "GET"));
        sourceStatus.textContent = "";
      } catch (_) {
        sourceStatus.textContent = "Could not load saved paths. Try reloading.";
      } finally {
        setBusy(false);
      }
    }
    async function save(key, paths) {
      if (busy || !policy) return false;
      setBusy(true);
      sourceStatus.textContent = "Saving paths...";
      try {
        const next = { pc_roots: policy.pc_roots, excluded_paths: policy.excluded_paths, [key]: paths };
        applyPolicy(await request(policyUrl, "POST", next));
        sourceStatus.textContent = "Paths saved.";
        return true;
      } catch (error) {
        const reasons = {
          invalid_pc_path: "Use an absolute path without drive roots, parent steps, or links.",
          blocked_pc_root: "A search folder cannot be inside a private, system, or excluded path.",
          pc_path_too_long: "Use a path of 512 characters or fewer.",
          too_many_pc_roots: "You can add up to 32 search folders.",
          too_many_excluded_paths: "You can add up to 64 excluded paths.",
          policy_too_large: "Shorten the path lists before saving."
        };
        sourceStatus.textContent = Object.hasOwn(reasons, error.message) ? reasons[error.message]
          : "Could not confirm the save. Reload to check the saved paths.";
        return false;
      } finally {
        setBusy(false);
      }
    }
    groups.forEach(({ key, title, list, row, input }) => {
      manager.append(el("h5", "frc-h", title), list, row);
      row.addEventListener("submit", async (event) => {
        event.preventDefault();
        if (busy || !policy) return;
        const path = input.value.trim();
        if (!path || policy[key].includes(path)) {
          sourceStatus.textContent = path ? "This path is already listed." : "Enter a path to add.";
          return;
        }
        if (await save(key, [...policy[key], path])) input.value = "";
      });
    });
    manager.append(sourceStatus, reload);
    reload.addEventListener("click", load);
    manager.addEventListener("toggle", () => { if (manager.open && !policy) return load(); });
    setBusy(false);
    host.append(playground, manager);
  }

  function mountFleetRagContents(host) {
    ensureStyles();
    let data = null;
    let loaded = false;
    let srcFilter = "";
    let shown = CFG.fleetPageSize;

    const root = el("div", "frc");
    const head = el("div", "frc-head");
    const badge = el("span", "frc-badge", "Loading");
    const refresh = el("button", "frc-btn", "Refresh");
    refresh.type = "button";
    const rebuild = el("button", "frc-btn", "Rebuild Index");
    rebuild.type = "button";
    rebuild.title = "Rebuild search and scan sources if the symbol inventory is empty";
    const sync = el("button", "frc-btn", "Sync Files");
    sync.type = "button";
    sync.title = "Index changed source files in registered repositories";
    const autoSync = el("span", "frc-pill");
    autoSync.hidden = true;
    const cadencePick = el("select", "frc-select frc-autosync");
    cadencePick.setAttribute("aria-label", "Auto-sync cadence");
    cadencePick.hidden = true;
    head.append(badge, refresh, sync, autoSync, cadencePick, rebuild);

    let statusRequest = 0;
    let shownSeconds = 0;
    let cadenceLocked = false;
    function cadenceLabel(seconds) {
      return seconds % 60 === 0 ? seconds / 60 + "m" : seconds + "s";
    }
    function renderCadencePick(info) {
      const seconds = info.auto_sync_enabled && Number.isSafeInteger(info.auto_sync_interval_secs) && info.auto_sync_interval_secs > 0 ? info.auto_sync_interval_secs : 0;
      const choices = CFG.autoSyncChoices.some(([value]) => value === seconds) ? CFG.autoSyncChoices : [...CFG.autoSyncChoices, [seconds, "Every " + cadenceLabel(seconds)]];
      cadencePick.replaceChildren(...choices.map(([value, label]) => {
        const option = el("option", "", label);
        option.value = String(value);
        return option;
      }));
      cadencePick.value = String(seconds);
      shownSeconds = seconds;
      cadenceLocked = info.auto_sync_env_override === true;
      cadencePick.disabled = cadenceLocked;
      cadencePick.title = cadenceLocked ? "Auto-sync is set by the daemon's environment and cannot be changed here" : "How often changed source files are indexed in the background";
      cadencePick.hidden = false;
    }
    function renderAutoSync(info) {
      autoSync.hidden = typeof info?.auto_sync_enabled !== "boolean";
      cadencePick.hidden = autoSync.hidden;
      if (autoSync.hidden) {
        autoSync.textContent = "";
        return;
      }
      renderCadencePick(info);
      if (!info.auto_sync_enabled) {
        autoSync.textContent = "Auto-sync: off (manual Sync Files)";
        return;
      }
      const seconds = info.auto_sync_interval_secs;
      let cadence = "on";
      if (Number.isSafeInteger(seconds) && seconds > 0) {
        cadence = "every " + cadenceLabel(seconds);
      }
      let reason = "";
      switch (info.last_auto_sync_skipped_reason) {
        case "ram_ceiling": reason = "RAM > 85%"; break;
        case "sync_running": reason = "sync already running"; break;
        case "worker_unavailable": reason = "worker unavailable"; break;
      }
      autoSync.textContent = "Auto-sync: " + cadence + (reason ? " · Last run skipped — " + reason : "");
    }
    async function refreshAutoSync() {
      const request = ++statusRequest;
      const info = await requestRag("/v1/rag/sync", "GET").catch(() => null);
      if (request === statusRequest) renderAutoSync(info);
    }
    cadencePick.addEventListener("change", async () => {
      const seconds = Number(cadencePick.value);
      ++statusRequest;
      cadencePick.disabled = true;
      progress.textContent = "Saving auto-sync...";
      try {
        renderAutoSync(await requestRag("/v1/rag/sync/config", "POST", seconds > 0 ? { enabled: true, interval_secs: seconds } : { enabled: false }));
        progress.textContent = seconds > 0 ? "Auto-sync set to every " + cadenceLabel(seconds) : "Auto-sync turned off";
      } catch (error) {
        cadencePick.value = String(shownSeconds);
        progress.textContent = "Auto-sync not changed - " + error.message;
      } finally { cadencePick.disabled = cadenceLocked; }
    });

    const progress = el("div", "frc-status");
    progress.setAttribute("role", "status");
    const status = el("div", "frc-status");
    status.setAttribute("role", "status");
    const sub = el("p", "frc-sub", "Reading the local index…");
    const kpis = el("div", "frc-kpis");
    const srcH = el("h4", "frc-h", "Sources");
    const srcs = el("div", "frc-srcs");
    srcs.setAttribute("role", "group");
    srcs.setAttribute("aria-label", "Indexed sources; tap to filter the file list");
    const colH = el("h4", "frc-h", "Vector collections");
    const cols = el("div", "frc-cols");
    const filesH = el("h4", "frc-h", "Indexed files");
    const tools = el("div", "frc-tools");
    const search = el("input", "frc-input");
    search.type = "search";
    search.placeholder = "Filter indexed files…";
    search.setAttribute("aria-label", "Filter indexed files");
    const select = el("select", "frc-select");
    select.setAttribute("aria-label", "Filter by source");
    tools.append(search, select);
    const count = el("div", "frc-count");
    const list = el("div", "frc-list");
    list.setAttribute("role", "list");
    const more = el("button", "frc-btn", "Show more");
    more.type = "button";
    more.hidden = true;
    root.append(head, status, progress, sub, kpis);
    mountRagAdmin(root, requestRag);
    root.append(srcH, srcs, colH, cols, filesH, tools, count, list, more);
    host.replaceChildren(root);

    function kpi(k, v, s) {
      const box = el("div", "frc-kpi");
      box.append(el("span", "frc-kpi-k", k), el("span", "frc-kpi-v", v));
      if (s) box.append(el("span", "frc-kpi-s", s));
      return box;
    }
    function renderTop() {
      const lr = liveRag && typeof liveRag === "object" ? liveRag : null;
      if (!data && !lr) {
        badge.dataset.tone = loaded ? "bad" : "";
        badge.textContent = loaded ? "Unknown" : "Loading";
        sub.textContent = loaded ? "Could not reach /v1/rag/contents. Values are Unknown, not 0." : "Reading the local index…";
        kpis.replaceChildren(kpi("Index", "Unknown"), kpi("Files", "Unknown"), kpi("Chunks", "Unknown"));
        return;
      }
      const src = data || {};
      const updatedAt = src.updated_at || (lr && (lr.updated_at || lr.corpus_updated_at)) || "";
      const ageH = (Date.now() - Date.parse(updatedAt)) / 3600000;
      const isAvail = data ? !!src.available : (lr && (lr.status === "online" || lr.status === "idle"));
      if (contents.error && data) { badge.dataset.tone = "amb"; badge.textContent = "Cached"; }
      else if (!isAvail) { badge.dataset.tone = "bad"; badge.textContent = "Unavailable"; }
      else if (isFinite(ageH) && ageH <= CFG.staleHours) { badge.dataset.tone = "ok"; badge.textContent = "Healthy"; }
      else { badge.dataset.tone = "amb"; badge.textContent = "Stale"; }
      sub.textContent = [
        src.index_path || (lr && lr.directory) || "index",
        src.backend || (lr && lr.backend) || null,
        "updated " + fmtAge(updatedAt),
        isNum(src.db_bytes) && src.db_bytes >= 0 && "DB " + fmtBytes(src.db_bytes),
        isNum(src.wal_bytes) && src.wal_bytes >= 0 && "WAL " + fmtBytes(src.wal_bytes)
      ].filter(Boolean).join(" · ");
      const colsArr = resolveCollections(src, lr);
      const vecSum = colsArr.length ? colsArr.reduce((a, c) => (a == null || !isNum(c.vectors) ? null : a + c.vectors), 0) : null;
      const vecTotal = isNum(src.vectors) ? src.vectors : (lr && isNum(lr.vectors) ? lr.vectors : vecSum);
      const vecModel = colsArr.find((c) => c && c.model);
      const rawLangs = src.languages != null ? src.languages : (lr ? lr.languages : null);
      const langs = normalizeLanguages(rawLangs);
      const langSummary = langs.length ? langs.map((l) => l.name + (isNum(l.count) ? " " + fmtInt(l.count) : "")).join(", ") : null;
      const totalFiles = isNum(src.total_files) ? src.total_files : (lr && isNum(lr.indexed_docs) ? lr.indexed_docs : null);
      const totalChunks = isNum(src.total_chunks) ? src.total_chunks : (lr && isNum(lr.indexed_chunks) ? lr.indexed_chunks : null);
      const sizeBytes = isNum(src.size_bytes) ? src.size_bytes : (lr && isNum(lr.on_disk_bytes) ? lr.on_disk_bytes : null);
      kpis.replaceChildren(
        kpi("On disk", fmtBytes(sizeBytes), isNum(src.index_size_bytes) ? "index " + fmtBytes(src.index_size_bytes) : null),
        kpi("Files indexed", fmtInt(totalFiles), isNum(src.hidden_files) && src.hidden_files ? src.hidden_files + " hidden (secret-like names)" : null),
        kpi("Chunks", fmtInt(totalChunks), "symbols in FTS5"),
        kpi("Vectors", fmtInt(vecTotal), vecModel ? baseName(vecModel.model) + (isNum(vecModel.dimensions) ? " · " + vecModel.dimensions + "-d" : "") : (colsArr.length ?
          colsArr.length + " collection" + (colsArr.length === 1 ? "" : "s") : null)),
        kpi("Sources", fmtInt(isNum(src.sources_total) ? src.sources_total : (Array.isArray(src.sources) ? src.sources.length : null)), Array.isArray(src.repos) ? src.repos.map((
          r) => r.name).join(", ") : null),
        kpi("Languages", langs.length ? String(langs.length) : "Unknown", langSummary)
      );
    }
    function renderSources() {
      srcs.replaceChildren();
      const arr = data && Array.isArray(data.sources) ? data.sources.slice(0, CFG.sourceBarsMax) : [];
      if (!arr.length) { srcs.append(el("div", "frc-empty", data ? "No sources in the index." : "Unknown")); return; }
      const max = Math.max(1, ...arr.map((s) => s.chunks || 0));
      arr.forEach((s) => {
        const b = el("button", "frc-src");
        b.type = "button";
        b.setAttribute("aria-pressed", String(srcFilter === s.name));
        b.title = s.name;
        const track = el("span", "frc-src-track");
        const fill = el("span", "frc-src-fill");
        fill.style.display = "block";
        fill.style.width = Math.max(1.5, ((s.chunks || 0) / max) * 100).toFixed(1) + "%";
        track.append(fill);
        b.append(el("span", "frc-src-name", shortSrc(s.name)), track, el("span", "frc-src-meta", fmtInt(s.files) + " files · " + fmtInt(s.chunks) + " chunks"));
        b.addEventListener("click", () => { srcFilter = srcFilter === s.name ? "" : s.name; select.value = srcFilter; shown = CFG.fleetPageSize; renderSources(); renderFiles(); });
        srcs.append(b);
      });
    }
    function renderCollections() {
      cols.replaceChildren();
      const arr = resolveCollections(data, liveRag);
      if (!arr.length) { cols.append(el("div", "frc-empty", (data || liveRag) ? "No vector collections found." : "Unknown")); return; }
      arr.forEach((c) => {
        const row = el("div", "frc-col");
        const bytes = isNum(c.size_bytes) ? c.size_bytes : (isNum(c.on_disk_bytes) ? c.on_disk_bytes : null);
        row.append(el("b", "", c.name || "?"), el("span", "", fmtInt(c.vectors) + " vectors"), el("span", "", c.model || "model Unknown"), el("span", "", isNum(c.dimensions) ?
          c.dimensions + "-d" : "dims Unknown"), el("span", "", fmtBytes(bytes)), el("span", "", "updated " + fmtAge(c.updated_at)));
        cols.append(row);
      });
    }
    function renderSelect() {
      const prev = srcFilter;
      select.replaceChildren();
      const all = el("option", "", "All sources");
      all.value = "";
      select.append(all);
      (data && Array.isArray(data.sources) ? data.sources : []).forEach((s) => { const o = el("option", "", shortSrc(s.name) + " (" + fmtInt(s.files) + ")"); o.value = s.name; select.append(o); });
      select.value = prev;
      if (select.value !== prev) srcFilter = "";
    }
    function renderFiles() {
      list.replaceChildren();
      const files = data && Array.isArray(data.files) ? data.files : [];
      const needle = search.value.trim().toLowerCase();
      const matched = files.filter((f) => f && typeof f.path === "string" && (!srcFilter || f.source === srcFilter) && (!needle || f.path.toLowerCase().includes(needle)));
      const slice = matched.slice(0, shown);
      slice.forEach((f) => {
        const row = el("div", "frc-file");
        row.setAttribute("role", "listitem");
        const p = el("span", "frc-file-path");
        const bdi = el("bdi", "", f.path);
        p.append(bdi);
        p.title = f.path;
        row.append(p, el("span", "frc-pill", f.language || "?"), el("span", "frc-pill ck", fmtInt(f.chunks) + (f.chunks === 1 ? " chunk" : " chunks")));
        list.append(row);
      });
      if (!slice.length) list.append(el("div", "frc-empty", data ? (files.length ? "No indexed files match." : "No file list available.") : "Unknown"));
      const total = data && isNum(data.total_files) ? data.total_files : null;
      count.textContent = data ? ("Showing " + fmtInt(slice.length) + " of " + fmtInt(matched.length) + (needle || srcFilter ? " matching" : "") + " · " + fmtInt(total) +
        " files in index" + (data.files_truncated ? " (list capped)" : "")) : "";
      more.hidden = matched.length <= shown;
    }
    function apply(d) {
      loaded = true;
      data = d || null;
      const result = contents.error
        ? contents.error + (data ? " · Showing cached data" : " · Try again")
        : (data && data.available ? "Status refreshed" : "Index unavailable");
      status.textContent = result + " · Last checked " + new Date(contents.checkedAt).toLocaleTimeString();
      renderTop(); renderSelect(); renderSources(); renderCollections(); renderFiles();
    }
    search.addEventListener("input", () => { shown = CFG.fleetPageSize; renderFiles(); });
    select.addEventListener("change", () => { srcFilter = select.value; shown = CFG.fleetPageSize; renderSources(); renderFiles(); });
    more.addEventListener("click", () => { shown += CFG.fleetPageSize; renderFiles(); });
    refresh.addEventListener("click", async () => {
      refresh.disabled = true;
      refresh.textContent = "Refreshing…";
      status.textContent = "Checking index status…";
      try {
        const result = await getContents(true);
        if (!loaded) apply(result);
      } finally {
        refresh.disabled = false;
        refresh.textContent = "Refresh";
      }
    });
    async function requestRag(url, method, body = {}) {
      const controller = new AbortController();
      const timeout = setTimeout(() => controller.abort(), CFG.contentsTimeoutMs);
      try {
        const options = { method, cache: "no-store", signal: controller.signal };
        if (method === "POST") {
          options.headers = { "Content-Type": "application/json" };
          options.body = JSON.stringify(body);
        }
        const response = await fetch(url, options), payload = await response.json();
        if (!response.ok) throw new Error(payload.error?.code || payload.error || "HTTP " + response.status);
        return payload;
      } finally { clearTimeout(timeout); }
    }
