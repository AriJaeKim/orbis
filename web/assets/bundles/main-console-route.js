
(() => {
  const select = document.getElementById("mainConsoleRoute");
  const key = "fw.mainConsoleRoute";
  const modes = ["new_thread", "auto_thread", "auto_side_chat"];
  let mode = "new_thread";
  try {
    const stored = localStorage.getItem(key);
    if (modes.includes(stored)) mode = stored;
  } catch {}
  function set(value) {
    if (!modes.includes(value)) return false;
    mode = value;
    if (select) select.value = mode;
    try { localStorage.setItem(key, mode); } catch {}
    return true;
  }
  if (select) {
    select.value = mode;
    select.onchange = () => set(select.value);
  }

  const ignored = new Set("the and for with from this that please can you how fix update new thread chat continue work".split(" "));
  function tokens(text) {
    const words = String(text || "").normalize("NFKC").toLowerCase().match(/[\p{L}\p{N}]{2,}/gu) || [];
    return new Set(words.filter(word => !ignored.has(word)));
  }
  function matchThread(promptText, threads, opts = {}) {
    const words = tokens(promptText);
    const now = Date.now();
    const active = [];
    let best = null;
    for (const t of threads) {
      const id = String(t?.thread_id || t?.id || "");
      if (!id || /^(main|main-console|subs-console)$|^schedule:/.test(id) ||
          t.is_main || t.role === "main" || t.archived || t.status === "archived" ||
          (opts.project_id && t.project_id !== opts.project_id)) continue;
      const updated = Date.parse(t.updated_at || t.created_at) || 0;
      const running = t.status === "running" || t.running === true;
      if (opts.project_id && (running || updated >= now - 86400000)) active.push(t);
      const title = tokens(t.title);
      const project = tokens(t.project_id);
      const recent = tokens(t.last_message?.content || t.last_message || t.preview);
      let hits = 0, score = 0;
      for (const word of words) {
        const weight = title.has(word) ? 3 : project.has(word) ? 2 : recent.has(word) ? 1 : 0;
        if (weight) hits++;
        score += weight;
      }
      // Require distinct keywords, or an exact single-keyword title.
      const exactTitle = title.size === 1 && words.size === 1 && title.has([...words][0]);
      if (hits < 2 && !exactTitle) continue;
      if (!best || score > best.score || (score === best.score &&
          (running > best.running || (running === best.running && updated > best.updated)))) {
        best = { thread: t, score, running, updated };
      }
    }
    return best?.thread || (active.length === 1 ? active[0] : null);
  }
  // "Stay in the console": keep Main Console on screen after a send; the prompt still goes to its thread.
  const stayKey = "fw.stayInConsole";
  const stayToggle = document.getElementById("stayInConsoleToggle");
  let stay = false;
  try { stay = localStorage.getItem(stayKey) === "1"; } catch {}
  function setStayInConsole(value) {
    stay = value === true;
    if (stayToggle) stayToggle.setAttribute("aria-checked", String(stay));
    try { localStorage.setItem(stayKey, stay ? "1" : "0"); } catch {}
    return stay;
  }
  if (stayToggle) {
    stayToggle.setAttribute("aria-checked", String(stay));
    stayToggle.onclick = () => setStayInConsole(!stay);
  }
  window.__fwMainConsoleRoute = { get: () => mode, set, matchThread, stayInConsole: () => stay, setStayInConsole };
})();
