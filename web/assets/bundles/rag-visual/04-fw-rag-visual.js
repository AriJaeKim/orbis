    async function runJob(syncing) {
      const run = async method => {
        if (syncing) return requestRag(CFG.syncUrl, method);
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        return method === "POST" ? requestRag(V1_ROUTES.postRagRebuild, "POST") : requestRag(V1_ROUTES.getRagRebuild, "GET");
      };
      const label = syncing ? "Sync" : "Rebuild";
      sync.disabled = rebuild.disabled = true;
      status.textContent = "";
      progress.textContent = syncing ? "Scanning source files..." : "Starting search index rebuild...";
      const started = Date.now();
      try {
        let job = await run("POST");
        const id = job.id;
        while (job.state === "running") {
          const elapsed = Date.now() - started;
          if (elapsed >= CFG.rebuildWaitMs) throw new Error("Timed out waiting for status");
          progress.textContent = syncing ? fmtInt(job.files_scanned || 0) + " files scanned" : "Rebuilding search... " + Math.floor(elapsed / CFG.msPerSecond) + " s";
          await new Promise(resolve => setTimeout(resolve, CFG.rebuildPollMs));
          job = await run("GET");
          if (job.id !== id) throw new Error(label + " status changed");
        }
        if (job.state === "failed") {
          progress.textContent = label + " failed - " + (job.error || "Unknown error");
          return;
        }
        if (job.state !== "complete" || !(syncing ? [job.files_updated, job.files_skipped_unchanged, job.symbols_indexed].every(isNum) : isNum(job.symbols))) throw new Error("Invalid job status");
        if (contents.promise) await contents.promise;
        const latest = await getContents(true);
        if (!loaded) apply(latest);
        progress.textContent = syncing
          ? "Synced " + fmtInt(job.files_updated) + " files, " + fmtInt(job.files_skipped_unchanged) + " unchanged, " + fmtInt(job.symbols_indexed) + " symbols indexed"
          : "Search index rebuilt - " + fmtInt(job.symbols) + " stored symbols" + (job.docs ? ", " + fmtInt(job.docs) + " document chunks" : "");
      } catch (error) {
        progress.textContent = label + " unconfirmed - " + error.message;
      } finally {
        sync.disabled = rebuild.disabled = false;
      }
    }
    rebuild.addEventListener("click", () => runJob(false));
    sync.addEventListener("click", () => runJob(true));
    contents.subs.add((d) => { if (loaded) apply(d); });
    liveRagSubs.add(() => { renderTop(); renderCollections(); });
    renderTop();
    return Object.freeze({
      load(force) {
        void refreshAutoSync();
        return getContents(!!force).then(apply);
      }
    });
  }

  window.FW_RAG_VISUAL = Object.freeze({ mount: mountRagFlowVisual, mountFleet: mountFleetRagContents, getContents, setLiveRag });

  function bootFleet() {
    const system = document.getElementById("systemRagContents");
    const host = system || document.getElementById("fleetRagContents");
    if (!host || host.dataset.frcMounted) return;
    host.dataset.frcMounted = "1";
    const fleet = mountFleetRagContents(host);
    const panel = system ? system.closest(".tab-panel, [data-settings-page-panel]") : document.getElementById("fleet-rag");
    let lastLoad = 0;
    const loadIfVisible = (force) => {
      if (document.hidden || (panel ? !panel.classList.contains("is-active") : !system)) return;
      if (!force && Date.now() - lastLoad < CFG.contentsTtlMs) return;
      lastLoad = Date.now();
      fleet.load(false);
    };
    document.addEventListener("click", (e) => {
      const t = e.target && e.target.closest ? e.target.closest("[data-fleet-sub='rag']") : null;
      if (t) setTimeout(() => loadIfVisible(true), 0);
    });
    const onShow = () => loadIfVisible(false);
    const options = { attributes: true, attributeFilter: ["class"] };
    document.addEventListener("visibilitychange", onShow);
    if (panel && window.FWOperatorPanel?.observe) window.FWOperatorPanel.observe(panel, options, onShow);
    else if (panel && "MutationObserver" in window) new MutationObserver(onShow).observe(panel, options);
    loadIfVisible(true);
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", bootFleet, { once: true });
  else bootFleet();
})();
