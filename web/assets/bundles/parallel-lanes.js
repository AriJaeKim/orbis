
import("/assets/generated/v1-routes.js").then(({ V1_ROUTES }) => {

  const panel = document.getElementById("overviewParallelLanesPanel");
  const listEl = document.getElementById("parallelLanesList");
  const summaryEl = document.getElementById("parallelLanesSummary");
  const wtTag = document.getElementById("parallelLanesWtTag");
  const headroomEl = document.getElementById("parallelLanesHeadroom");
  const refreshBtn = document.getElementById("parallelLanesRefreshBtn");
  const led = document.getElementById("parallelLanesLed");
  if (!panel || !listEl) return;

  const el = (tag, className, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, className, text)
    : Object.assign(document.createElement(tag), className ? { className } : null, text != null ? { textContent: String(text) } : null);

  async function readJson(path) {
    try {
      const r = await fetch(path, { cache: "no-store", credentials: "same-origin" });
      if (!r.ok) return { _error: r.status };
      return await r.json();
    } catch (_) {
      return { _error: "offline" };
    }
  }

  function isActiveState(st) {
    const s = String(st || "").toLowerCase();
    return s === "running" || s === "working" || s === "queued" || s === "starting" || s === "pending";
  }
  async function cancelLane(id, btn) {
    if (!id) return;
    btn.disabled = true;
    btn.textContent = "Cancelling…";
    try {
      const r = await fetch(V1_ROUTES.getDelegates + "/" + encodeURIComponent(id) + "/cancel", {
        method: "POST",
        credentials: "same-origin"
      });
      if (!r.ok) throw new Error();
      await loadLanes();
    } catch (_) {
      btn.disabled = false;
      btn.textContent = "Cancel";
    }
  }

  let laneRequest = 0;
  function invalidateLanes() {
    ++laneRequest;
    if (refreshBtn) refreshBtn.disabled = false;
  }
  async function loadLanes() {
    const request = ++laneRequest;
    if (refreshBtn) refreshBtn.disabled = true;
    const [delRes, wtRes, balRes] = await Promise.all([
      readJson(V1_ROUTES.getDelegates + "?limit=200"),
      readJson("/v1/worktrees"),
      readJson("/v1/delegation/balance")
    ]);
    if (request !== laneRequest) return;
    if (refreshBtn) refreshBtn.disabled = false;

    const delegates = (Array.isArray(delRes?.delegates) ? delRes.delegates : []).filter(d =>
      !(d.state === "failed" && /^refill-BL-\d+(?:-|$)/.test(d.id) && !String(d.worktree || "").trim()));
    const active = delegates.filter(d => isActiveState(d.state));
    const recent = delegates.filter(d => !isActiveState(d.state)).slice(0, 6);
    const ordered = active.concat(recent);

    if (summaryEl) {
      summaryEl.textContent = delRes?._error
        ? "Daemon unavailable"
        : (active.length + " active · " + delegates.length + " recent");
    }
    if (led) {
      led.className = "led " + (delRes?._error ? "amber" : (active.length > 0 ? "ok" : "accent"));
    }
    if (wtTag) {
      const regCount = wtRes?._error ? (wtRes._error === 503 ? "off" : "?") : (Array.isArray(wtRes?.worktrees) ? wtRes.worktrees.length : "?");
      const liveWt = typeof window.fwNormalizeWorktrees === "function" && window.liveData ? window.fwNormalizeWorktrees(window.liveData.worktrees) : null;
      if (liveWt && !liveWt.unavailable && liveWt.total != null) {
        const actLabel = liveWt.total + (liveWt.partial ? "+" : "") + " active";
        wtTag.textContent = typeof regCount === "number" ? ("Worktrees: " + regCount + " reg · " + actLabel)
          : (regCount === "off" ? ("Worktrees: " + actLabel + " · mgr off") : ("Worktrees: ? reg · " + actLabel));
      } else {
        wtTag.textContent = "Worktrees: " + regCount + (liveWt?.unavailable && typeof regCount === "number" ? " reg · ? active" : "");
      }
    }
    if (headroomEl) {
      headroomEl.replaceChildren();
      const pol = balRes?.policy;
      const nodes = Array.isArray(balRes?.nodes) ? balRes.nodes : [];
      if (pol) {
        const localNode = nodes.find(n => n.node_id === "local") || nodes[0];
        const effHeavy = Number.isFinite(balRes?.effective_max_heavy_jobs)
          ? balRes.effective_max_heavy_jobs
          : (Number.isFinite(localNode?.effective_max_heavy_jobs) ? localNode.effective_max_heavy_jobs : null);
        const heavyLabel = effHeavy !== null
          ? ("Heavy jobs ≤" + effHeavy + " (base " + pol.max_heavy_jobs + ")")
          : ("Heavy jobs ≤" + pol.max_heavy_jobs);
        headroomEl.append(
          el("span", "tag", "RAM cap " + pol.max_ram_pct + "%"),
          el("span", "tag", "CPU cap " + pol.max_cpu_pct + "%"),
          el("span", "tag", heavyLabel),
          el("span", "tag ok", nodes.filter(n => n.reachable).length + "/" + nodes.length + " nodes")
        );
      }
    }
    listEl.replaceChildren();
    if (delRes?._error) {
      listEl.append(el("div", "lanes-empty", "Cannot reach /v1/delegates (status: " + delRes._error + ")."));
      return;
    }
    if (!ordered.length) {
      listEl.append(el("div", "lanes-empty", "No active parallel work lanes right now."));
      return;
    }
    for (const d of ordered) {
      const card = el("div", "lane-card");
      const meta = el("div", "lane-meta");
      const title = (d.id || "lane") + " · " + (d.provider || "unknown") + (d.model ? " / " + d.model : "");
      const wtLabel = d.worktree ? String(d.worktree).split(/[\\/]/).slice(-2).join("/") : "no worktree";
      meta.append(el("div", "lane-title mono", title), el("div", "lane-sub mono", wtLabel));
      const actions = el("div", "lane-actions");
      const activeLane = isActiveState(d.state);
      actions.append(el("span", "tag mono" + (activeLane ? " ok" : ""), String(d.state || "unknown")));
      if (activeLane && d.id && !d.target_node) {
        const cancelBtn = el("button", "mini-btn", "Cancel");
        cancelBtn.type = "button";
        cancelBtn.addEventListener("click", () => cancelLane(d.id, cancelBtn));
        actions.append(cancelBtn);
      }
      card.append(meta, actions);
      listEl.append(card);
    }
  }

  if (refreshBtn) refreshBtn.addEventListener("click", loadLanes);
  window.refreshParallelWorkLanes = loadLanes;
  let laneTimer;
  function watchLanes(visible) {
    if (visible && !laneTimer) {
      if (!document.hidden) loadLanes();
      laneTimer = fwVisibleInterval(loadLanes, 15000);
    } else if (!visible) {
      invalidateLanes();
      if (laneTimer) fwStopInterval(laneTimer);
      laneTimer = null;
    }
  }
  document.addEventListener?.("visibilitychange", () => {
    if (document.hidden) invalidateLanes();
  });
  if (typeof IntersectionObserver === "function") {
    new IntersectionObserver(entries => watchLanes(entries.at(-1).isIntersecting),
      { rootMargin: "200px" }).observe(panel);
  } else watchLanes(true);
}).catch(error => console.error("Parallel work lanes unavailable", error));
