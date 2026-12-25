(() => {
  const form = document.getElementById("paceGoal");
  if (!form) return;
  const fields = form.elements;
  const status = form.querySelector("[role=status]");
  const results = form.querySelector("[data-recommendations]");
  const isDemo = () => Boolean(window.fwDemoActive?.() || window.FWX_DEMO === true || window.FW_DEMO === true);
  const storageKey = () => (isDemo() ? "pace_goal_demo" : "pace_goal");
  const MILLION = 1e6, SECONDS_PER_HOUR = 3600, MAX_PROFILES = 32, MAX_NAME_BYTES = 80;
  const tiers = { light: "Light / Routine", standard: "Standard", complex: "Complex / Security" };
  // Initial cost weights are user-editable percentages, not observations.
  const presets = [
    ["balanced", "Balanced", 50], ["quality", "Max Quality", 0],
    ["cost", "Min Cost", 100], ["optimal", "Optimal (Cost-Aware)", 75]
  ];
  const defaults = presets.map(([strategy, name, weight]) =>
    ({ strategy, name, weight, budget_usd: null, monthly_mtokens: null }));
  const validName = name => typeof name === "string" && name.trim() &&
    !/[\x00-\x1f\x7f]/.test(name) && new TextEncoder().encode(name).length <= MAX_NAME_BYTES;
  const finite = Number.isFinite;
  function valid(g) {
    return Array.isArray(g?.profiles) && g.profiles.length <= MAX_PROFILES &&
      Number.isInteger(g.selected) && !!g.profiles[g.selected] && g.profiles.every(p =>
        validName(p?.name) && defaults.some(d => d.strategy === p.strategy) &&
        Number.isInteger(p.weight) && p.weight >= 0 && p.weight <= 100 &&
        (p.budget_usd == null || finite(p.budget_usd) && p.budget_usd >= 0) &&
        (p.monthly_mtokens == null || finite(p.monthly_mtokens) && p.monthly_mtokens > 0));
  }
  let goal = { selected: 0, profiles: defaults };
  let cached;
  try { cached = JSON.parse(localStorage.getItem(storageKey())); } catch {}
  if (valid(cached?.goal)) goal = cached.goal;
  let providers = [], models = [], prices = [], scores = [], revision = 0;
  let queue = Promise.resolve();
  const active = () => goal.profiles[goal.selected];
  const percent = n => finite(n) ? Math.round(n * 100) + "%" : "unknown";
  const dollars = n => finite(n) ? "$" + Number(n.toPrecision(4)) : "unknown";
  const match = (a, b) => a.provider === b.provider && a.model === b.model;

  function recommend(tier, prefs) {
    const choices = [];
    const live = window.liveData || {};
    const add = (row, kind, detail, cost, capacity) => {
      const rate = row.model ? scores.find(s => match(s, row))?.pass_rate : null;
      const quality = finite(rate) && rate >= 0 && rate <= 1 ? rate : null;
      if (quality === 0) return;
      choices.push({ ...row, kind, detail, quality, cost, capacity });
    };
    if (tier === "light") {
      for (const id of ["bonsai", "qwen4", "ollama"]) {
        const p = providers.find(p => p.id === id);
        if (p?.liveOnline === true && p.pace !== "Hold") {
          const row = models.find(m => m.provider === id && m.tier === tier);
          add(row || { provider: id }, "local", "$0 API fees", 0, 1);
        }
      }
    }
    for (const row of models.filter(m => m.tier === tier && m.provider !== "bonsai")) {
      const id = row.provider === "antigravity" ? "gemini" : row.provider;
      const provider = providers.find(p => p.id === id);
      if (provider?.pace === "Hold") continue;
      const q = live.providers?.[id];
      const windows = ["session", "weekly"].map(k => {
        const reset = Date.parse(q?.[k + "_resets_at"]);
        const MS_PER_SECOND = 1000;
        return { used: q?.[k + "_pct"], seconds: finite(reset) ? (reset - Date.now()) / MS_PER_SECOND : q?.[k + "_left_s"] };
      }).filter(w => finite(w.used) && w.used >= 0 && w.used <= 100);
      if (q?.ok === true && !q.stale && windows.length) {
        const remaining = 100 - Math.max(...windows.map(w => w.used));
        const resets = windows.map(w => w.seconds).filter(s => finite(s) && s > 0);
        const hours = resets.length ? Math.min(...resets) / SECONDS_PER_HOUR : null;
        const urgency = hours == null ? 0 : 1 / (1 + hours);
        if (remaining > 0) add(row, "flat plan", remaining + "% left · next reset " +
          (hours == null ? "unknown" : Number(hours.toPrecision(3)) + "h"), 0, remaining / 100 * (1 + urgency));
      }
      const t = prices.find(m => match(m, row))?.totals;
      const isComplete = t?.cost_complete === true;
      const isPartial = t?.cost_complete === false;
      const costUsd = isComplete ? t.total_cost_usd : (isPartial ? t.priced_cost_usd : null);
      const pricedTokens = isComplete
        ? t.processed_tokens
        : (isPartial && finite(t.processed_tokens) && finite(t.unpriced_tokens) && t.unpriced_tokens >= 0
            ? t.processed_tokens - t.unpriced_tokens
            : null);
      if (!finite(costUsd) || costUsd <= 0 || !finite(pricedTokens) || pricedTokens <= 0) continue;
      const unit = costUsd * MILLION / pricedTokens;
      const monthly = prefs.monthly_mtokens == null ? null : unit * prefs.monthly_mtokens;
      if (!finite(unit) || (prefs.budget_usd != null && (!finite(monthly) || monthly > prefs.budget_usd))) continue;
      const suffix = isPartial ? " (priced subset)" : "";
      add(row, "API estimate", dollars(unit) + "/M" + (monthly == null ? "" : " · " + dollars(monthly) + "/month") + suffix, unit, 0);
    }
    // Compare only observed quality. Never turn missing calibration into a pass rate.
    const weight = prefs.weight / 100;
    const maxCost = Math.max(...choices.map(c => c.cost));
    const prioritizeMeasured = prefs.strategy === "optimal" || prefs.strategy === "quality";
    const bestRate = Math.max(...choices.map(c => c.quality ?? -Infinity));
    const score = c => {
      const loss = c.quality == null ? 0 : bestRate - c.quality;
      return (maxCost > 0 ? weight * c.cost / maxCost : 0) + (1 - weight) * loss;
    };
    choices.sort((a, b) => (prioritizeMeasured ? Number(b.quality != null) - Number(a.quality != null) : 0) ||
      score(a) - score(b) ||
      Number(b.quality != null) - Number(a.quality != null) ||
      Number(b.kind === "local") - Number(a.kind === "local") || b.capacity - a.capacity || a.cost - b.cost);
    const pick = choices[0];
    const api = choices.filter(c => c.kind === "API estimate").sort((a,b) => a.cost - b.cost)[0];
    const missingVolumeForBudget = !api && prefs.budget_usd != null && prefs.monthly_mtokens == null && prices.length > 0;
    return tiers[tier] + " — " + (pick ? [pick.provider, pick.model, pick.kind, pick.detail].filter(Boolean).join(" · ") :
      "No eligible route") + " · calibrated pass rate " + percent(pick?.quality) +
      (pick?.kind === "flat plan" ? "" : " · " + (choices.some(c => c.kind === "flat plan") ? "flat plan available" : "quota unknown or unavailable")) +
      (pick === api && pick ? "" : " · " + (api ? "cheapest API alternative: " + api.provider + " " + api.detail :
        (missingVolumeForBudget ? "enter monthly volume to evaluate budget" : "API price unknown or outside budget")));
  }

  function render() {
    fields.percent.value = fields.weight.value + "%";
    const prefs = { ...active(), weight: Number(fields.weight.value),
      budget_usd: fields.budget.valueAsNumber, monthly_mtokens: fields.volume.valueAsNumber };
    if (!finite(prefs.budget_usd)) prefs.budget_usd = null;
    if (!finite(prefs.monthly_mtokens) || prefs.monthly_mtokens <= 0) prefs.monthly_mtokens = null;
    results.replaceChildren(...Object.keys(tiers).map(tier => {
      const line = document.createElement("div");
      line.textContent = recommend(tier, prefs);
      return line;
    }));
    return prefs;
  }
  function load() {
    fields.profile.replaceChildren(...goal.profiles.map((p, i) => new Option(p.name, i)));
    fields.profile.value = goal.selected;
    fields.weight.value = active().weight;
    fields.budget.value = active().budget_usd ?? "";
    fields.volume.value = active().monthly_mtokens ?? "";
    render();
  }
  function save() {
    const current = ++revision;
    const body = JSON.stringify({ pace_goal: goal });
    const cache = pending => {
      try { localStorage.setItem(storageKey(), JSON.stringify({ goal, pending })); return true; } catch { return false; }
    };
    const local = cache(true);
    status.textContent = local ? "Saved in this browser." : "Browser storage unavailable.";
    if (isDemo()) return;
    queue = queue.then(async () => {
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const res = await fetch(V1_ROUTES.postToggles, { method: "POST", headers: { "Content-Type": "application/json" }, body });
        if (!res.ok || !valid((await res.json()).toggles?.pace_goal)) throw Error();
        if (revision === current) { cache(false); status.textContent = "Goal saved."; }
      } catch {
        if (revision === current) status.textContent = local ? "Saved in this browser only." : "Could not save goal.";
      }
    });
  }
  fields.profile.onchange = () => { goal.selected = Number(fields.profile.value); load(); save(); };
  form.oninput = () => { render(); };
  form.onsubmit = e => {
    e.preventDefault();
    if (fields.volume.valueAsNumber === 0) { status.textContent = "Enter positive volume or leave it blank."; return; }
    const prefs = render();
    if (e.submitter?.value === "copy") {
      const name = fields.custom.value.trim();
      if (!validName(name) || goal.profiles.some(p => p.name === name) || goal.profiles.length >= MAX_PROFILES) {
        status.textContent = "Use a unique short name. Up to " + MAX_PROFILES + " goals."; return;
      }
      goal.selected = goal.profiles.push({ ...prefs, name }) - 1;
      fields.custom.value = "";
    } else goal.profiles[goal.selected] = prefs;
    load();
    save();
  };
  window.refreshPaceGoal = rows => { providers = rows; render(); };
  load();
  async function readJson(path) {
    try {
      const r = await fetch(path, { cache: "no-store", credentials: "same-origin" });
      if (r.ok) return await r.json();
    } catch {}
    return null;
  }
  async function loadRemote() {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    readJson(V1_ROUTES.getToggles).then(data => {
      if (Array.isArray(data?.pace_models)) models = data.pace_models;
      if (!revision && !(cached?.pending && valid(cached.goal)) && valid(data?.toggles?.pace_goal)) {
        goal = data.toggles.pace_goal;
        try { localStorage.setItem(storageKey(), JSON.stringify({ goal, pending: false })); } catch {}
        load();
      } else render();
    });
    async function evidence() {
      if (isDemo()) return;
      const [economics, catalog] = await Promise.all([readJson(V1_ROUTES.getTokenEconomics), readJson(V1_ROUTES.getLoopsCatalog)]);
      prices = economics?.available && Array.isArray(economics.by_model) ? economics.by_model : [];
      const cal = catalog?.calibration;
      scores = cal?.fresh && Array.isArray(cal.scores) ? cal.scores : [];
      render();
    }
    window.refreshPaceGoalEvidence = evidence;
    evidence();
    const EVIDENCE_REFRESH_MS = 5 * 60 * 1000;
    fwVisibleInterval(() => { if (!document.hidden) evidence(); }, EVIDENCE_REFRESH_MS);
  }
  if (!isDemo()) loadRemote().catch(() => { status.textContent = "Could not load pace settings."; });
})();
