
const { fwVisibleInterval, fwStopInterval, fwOnResume } = (() => {
  const RESUME_DEBOUNCE_MS = 100;
  const RESUME_SPACING_MS = 35;
  const INTERACTION_ACTIVE_MS = 15000;
  const tasks = new Set();
  let lastInputMs = 0;

  // Busy: the user touched the page recently, or agent work is in flight.
  function fwBusy() {
    if (Date.now() - lastInputMs < INTERACTION_ACTIVE_MS) return true;
    const running = row => /^(running|working|active|streaming|queued|starting|pending|in_progress)$/i.test(row?.status || row?.state);
    const prompts = globalThis.__fwLiveSnapshot?.active_prompts, anyRunning = rows => Array.isArray(rows) && rows.some(running);
    return !!(globalThis.__fwOrchIsRunning?.() || anyRunning(globalThis.__fwAllDelegates)
      || anyRunning(globalThis.__fwAllAdhocThreads) || (Array.isArray(prompts) ? prompts.length : Number.isInteger(prompts) && prompts > 0));
  }
  function noteInput() {
    if (document.hidden) return;
    const wasIdle = Date.now() - lastInputMs >= INTERACTION_ACTIVE_MS;
    lastInputMs = Date.now();
    if (wasIdle) document.dispatchEvent(new Event("fw-wake"));
  }
  for (const type of ["pointerdown", "keydown", "wheel", "touchstart"]) {
    document.addEventListener(type, noteInput, { capture: true, passive: true });
  }
  globalThis.addEventListener?.("focus", noteInput);
  globalThis.addEventListener?.("online", noteInput);

  function pause(task) {
    clearTimeout(task.resume);
    clearInterval(task.interval);
  }
  function start(task) {
    if (task.period != null) {
      task.interval = setInterval(() => {
        if (!document.hidden) task.run();
      }, task.period);
    }
  }
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) lastInputMs = Date.now();
    let delay = RESUME_DEBOUNCE_MS;
    for (const task of tasks) {
      pause(task);
      if (document.hidden) continue;
      task.resume = setTimeout(() => {
        if (document.hidden || !tasks.has(task)) return;
        start(task);
        task.run();
      }, delay);
      delay += RESUME_SPACING_MS;
    }
  });

  // With idlePeriod, ticks are skipped down to that cadence while the page is idle.
  function fwVisibleInterval(run, period, idlePeriod) {
    let last = Date.now();
    const paced = () => {
      if (!fwBusy() && Date.now() - last < idlePeriod - period / 2) return;
      last = Date.now();
      run();
    };
    const task = { run: idlePeriod ? paced : run, period };
    tasks.add(task);
    if (!document.hidden) start(task);
    return task;
  }
  function fwStopInterval(task) {
    if (tasks.delete(task)) pause(task);
  }
  // Adaptive pollers schedule their own next tick after the request completes.
  function fwOnResume(run) {
    tasks.add({ run });
  }
  globalThis.fwBusy = fwBusy;
  return { fwVisibleInterval, fwStopInterval, fwOnResume };
})();
