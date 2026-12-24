  function renderWorkersTab() {
    const showRows = sbWorkersList && !sbWorkersList.closest?.("#fwSidebarWorkersPane[hidden]");
    const allItems = collectWorkersAndSubagents(showRows);
    const runningCount = allItems.filter(isOpenWorker).length;
    if (sbWorkersBadge) {
      const count = String(runningCount || allItems.length);
      if (sbWorkersBadge.textContent !== count) sbWorkersBadge.textContent = count;
      sbWorkersBadge.classList.toggle("is-live", runningCount > 0);
    }
    if (!showRows || (typeof activeSidebarTab !== "undefined" && activeSidebarTab !== "workers")) return;
    // Worker load error text is shown via textContent (no innerHTML interpolation).
    const errNote = adhocLoadError ? document.createElement("div") : null;
    if (errNote) {
      errNote.className = "live-empty-note";
      errNote.setAttribute("role", "alert");
      errNote.style.padding = "12px";
      errNote.textContent = adhocLoadError;
    }
    let filtered = allItems;
    if (activeWorkerFilter === "running") {
      filtered = allItems.filter(isOpenWorker);
    } else if (activeWorkerFilter === "recent") {
      filtered = allItems.filter((it) => classifySubStatus(it).bucket === "done");
    }

    const selectedItem = filtered.length && selectedWorkerKey ? allItems.find(it => it.key === selectedWorkerKey) : null;
    renderWorkerDetailPanel(selectedItem);
    const version = JSON.stringify([activeWorkerFilter, selectedWorkerKey, adhocLoadError,
      filtered.map(it => [it.key, it.title, it.kind, it.snippet, it.provider, it.model, it.status, it.host, classifySubStatus(it).tone])]);
    if (version === workerListVersion && sbWorkersList.firstChild) return;
    workerListVersion = version;
    if (!filtered.length) {
      const msg = activeWorkerFilter === "running"
        ? "No running workers or subagents right now."
        : (activeWorkerFilter === "recent" ? "No recent completed workers yet." : "No ephemeral workers or subagents recorded yet.");
      sbWorkersList.innerHTML = errNote ? "" : ('<div class="live-empty-note" style="padding:12px;">' + msg + '</div>');
      if (errNote) sbWorkersList.appendChild(errNote);
      return;
    }

    sbWorkersList.innerHTML = filtered.map((it) => {
      const led = classifySubStatus(it).tone;
      const prov = [it.provider, it.model].filter(Boolean).join(" · ");
      const isSel = it.key === selectedWorkerKey;
      return (
        '<button class="fw-chats-thread-item fw-sb-worker-item' + (isSel ? ' is-active' : '') + '" type="button" data-worker-key="' + esc(it.key) + '">' +
          '<div class="fw-chats-thread-row1">' +
            '<span class="led ' + led + '"></span>' +
            '<span class="fw-chats-thread-title">' + esc(it.title) + '</span>' +
            '<span class="fw-sb-worker-kind mono">' + esc(it.kind) + '</span>' + (it.host || '') +
          '</div>' +
          (it.snippet ? '<div class="fw-chats-thread-snippet">' + esc(it.snippet) + '</div>' : '') +
          '<div class="fw-chats-thread-meta"><span>' + esc(prov || it.kind) + '</span><span>·</span><span>' + esc(it.status) + '</span></div>' +
        '</button>'
      );
    }).join("");
    if (errNote) sbWorkersList.prepend(errNote);

    sbWorkersList.querySelectorAll("[data-worker-key]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const key = btn.getAttribute("data-worker-key");
        selectedWorkerKey = (selectedWorkerKey === key) ? null : key;
        renderWorkersTab();
      });
    });

  }

  async function fetchAdhocWorkers() {
    const epoch = (window.__fwAdhocFetchEpoch = (Number(window.__fwAdhocFetchEpoch) || 0) + 1);
    try {
      const resp = await fetch("/v1/adhoc", { credentials: "same-origin", cache: "no-store" });
      const data = await resp.json().catch(() => null);
      if (window.__fwAdhocFetchEpoch !== epoch) return;
      if (!resp.ok || !data || !Array.isArray(data.threads)) throw new Error(adhocErrText(data, resp.status));
      adhocLoadError = "";
      syncAdhocThreads(data.threads);
    } catch (err) {
      if (window.__fwAdhocFetchEpoch !== epoch) return;
      adhocLoadError = "Ad-Hoc threads unavailable: " + ((err && err.message) || "network_error");
      renderWorkersTab();
    }
    if (typeof window.__fwRefreshOrchPipeline === "function") {
      try { window.__fwRefreshOrchPipeline(); } catch (_) {}
    }
  }

  if (sbMainTabs) {
    sbMainTabs.querySelectorAll("[data-sb-tab]").forEach((btn) => {
      btn.addEventListener("click", () => setSidebarTab(btn.getAttribute("data-sb-tab")));
    });
  }
  if (sbWorkersFilters) {
    sbWorkersFilters.querySelectorAll("[data-worker-filter]").forEach((btn) => {
      btn.addEventListener("click", () => {
        activeWorkerFilter = btn.getAttribute("data-worker-filter") || "all";
        sbWorkersFilters.querySelectorAll("[data-worker-filter]").forEach((b) => b.classList.toggle("is-active", b === btn));
        renderWorkersTab();
      });
    });
  }
  if (sbWorkersRefreshBtn) {
    sbWorkersRefreshBtn.addEventListener("click", () => {
      if (window.__fwFetchSubs) window.__fwFetchSubs();
      else fetchAdhocWorkers();
      fetchThreads(true);
    });
  }
  if (sbWorkersInspectorBtn) {
    sbWorkersInspectorBtn.addEventListener("click", () => {
      setDrawerOpen(false);
      openInspector();
    });
  }

  let workersFrame;
  window.__fwRefreshSidebarWorkers = () => {
    if (!workersFrame) workersFrame = requestAnimationFrame(() => { workersFrame = 0; renderWorkersTab(); });
  };
  window.__fwOpenSidebarWorkersTab = () => {
    setDrawerOpen(true);
    setSidebarTab("workers");
  };

  // The sidebar, active stage and composer consume the same accepted snapshot.
  window.__fwRefreshAdhoc = fetchAdhocWorkers;
  async function pollAdhoc() {
    const epoch = (window.__fwAdhocFetchEpoch ??= 0);
    try {
      const data = await fwReadAdhoc();
      if (epoch === window.__fwAdhocFetchEpoch && adhocSnapshot?.data === data && data.threads !== window.__fwAllAdhocThreads) syncAdhocThreads(data.threads);
    } catch (err) {
      if (epoch !== window.__fwAdhocFetchEpoch) return;
      adhocLoadError = "Ad-Hoc threads unavailable: " + err.message;
      renderWorkersTab();
    }
  }
  pollAdhoc();
  fwVisibleInterval(pollAdhoc, 3000, 60000);
  fetchThreads();
  fwVisibleInterval(() => {
    fetchThreads();
    if (activeSidebarTab === "workers") window.__fwFetchSubs?.(true);
  }, CHATS_THREADS_POLL_MS, 60000);
})();
