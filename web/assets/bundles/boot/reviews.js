  const STALE_PR_WINDOW_MS = 24 * 60 * 60 * 1000;
  function openPrView(snapshot) {
    const items = Array.isArray(snapshot) ? snapshot : snapshot?.items;
    const cutoff = Date.now() - STALE_PR_WINDOW_MS;
    const recent = [], conflicts = [], clean = [];
    for (const pr of Array.isArray(items) ? items : []) {
      if (!pr) continue;
      const updated = Date.parse(pr.updatedAt ?? pr.updated_at);
      const active = !Number.isFinite(updated) || updated >= cutoff;
      if (active) recent.push(pr);
      if (String(pr.mergeable).toUpperCase() === "CONFLICTING") conflicts.push(pr);
      else if (active) clean.push(pr);
    }
    const label = recent.length + " recent (24h)";
    const conflictLabel = conflicts.length + (conflicts.length === 1 ? " conflict" : " conflicts");
    const summary = label + (conflicts.length ? " · " + conflictLabel : "");
    return { recent, conflicts, visible: conflicts.concat(clean), label, conflictLabel, summary };
  }
