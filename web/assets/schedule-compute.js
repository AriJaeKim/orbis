// Shared by native schedules, custom configurations and the loop editor.
(function (root) {
  "use strict";
  const PHASES = ["observe", "dedup", "audit", "triage", "build"];
  const AUTHORS = ["claude", "codex", "antigravity", "gemini", "agy", "bonsai", "qwen4"];
  const MAX_STALL_COUNT = 0xffffffff;
  const FLAGS = { conflict: "Merge conflict", high_risk: "High risk", blind_review: "Blind review" };

  function context(raw) {
    if (!raw) return null;
    const phase = raw.phase ?? "triage";
    const stall_count = raw.stall_count ?? 0;
    if (!PHASES.includes(phase) || !Number.isInteger(stall_count) || stall_count < 0 ||
        stall_count > MAX_STALL_COUNT || (raw.author_provider && !AUTHORS.includes(raw.author_provider))) {
      throw new Error("Invalid schedule compute context");
    }
    const result = { phase, stall_count };
    for (const key of Object.keys(FLAGS)) result[key] = raw[key] === true;
    if (raw.author_provider) result.author_provider = raw.author_provider;
    return result;
  }

  function editor(doc) {
    const element = doc.createElement("fieldset");
    element.className = "fws-field";
    const legend = doc.createElement("legend");
    legend.textContent = "Auto compute";
    element.append(legend);
    const details = doc.createElement("div");
    function field(parent, title, type, options) {
      const label = doc.createElement("label");
      label.textContent = title;
      const input = doc.createElement(type === "select" ? "select" : "input");
      if (options) {
        input.className = "tool-select";
        for (const value of ["", ...options]) {
          const option = doc.createElement("option");
          option.value = value;
          option.textContent = value || (options === PHASES ? "Default routing" : "Unspecified");
          input.append(option);
        }
      } else input.type = type;
      label.append(input);
      parent.append(label);
      return input;
    }
    const phase = field(element, "Phase", "select", PHASES);
    const stalls = field(details, "Consecutive stalls", "number");
    Object.assign(stalls, { min: "0", max: String(MAX_STALL_COUNT), step: "1" });
    const flags = {};
    for (const [key, title] of Object.entries(FLAGS)) flags[key] = field(details, title, "checkbox");
    const author = field(details, "Author provider", "select", AUTHORS);
    const clear = doc.createElement("button");
    clear.type = "button";
    clear.className = "mini-btn";
    clear.textContent = "Clear compute context";
    const previewBtn = doc.createElement("button");
    previewBtn.type = "button";
    previewBtn.className = "mini-btn";
    previewBtn.textContent = "Preview route";
    const previewOut = doc.createElement("div");
    previewOut.className = "mono";
    previewOut.textContent = "";
    details.append(clear, previewBtn, previewOut);
    element.append(details);
    let original;
    let unknownAuthor = false;
    function isUntouched() {
      if (!original) return !phase.value;
      return phase.value === original.phase &&
        stalls.value === String(original.stall_count) &&
        author.value === (original.author_provider || "") &&
        Object.keys(FLAGS).every((key) => flags[key].checked === !!original[key]);
    }
    function sync() {
      details.hidden = !phase.value;
      stalls.disabled = details.hidden;
      stalls.required = !details.hidden;
      author.required = !details.hidden && flags.blind_review.checked && !(unknownAuthor && isUntouched());
    }
    function fill(value) {
      phase.value = value?.phase || "";
      stalls.value = String(value?.stall_count ?? 0);
      author.value = value?.author_provider || "";
      for (const key of Object.keys(FLAGS)) flags[key].checked = !!value?.[key];
      sync();
    }
    function load(value) {
      unknownAuthor = false;
      if (!value || typeof value !== "object") {
        original = null;
        fill(null);
        return;
      }
      try {
        original = context(value);
        fill(original);
      } catch {
        const rawPhase = value.phase ?? "triage";
        const safePhase = PHASES.includes(rawPhase) ? rawPhase : "";
        const safeStalls = Number.isInteger(value.stall_count) && value.stall_count >= 0 &&
          value.stall_count <= MAX_STALL_COUNT ? value.stall_count : 0;
        const safeAuthor = AUTHORS.includes(value.author_provider) ? value.author_provider : "";
        const fallback = { phase: safePhase, stall_count: safeStalls, author_provider: safeAuthor };
        for (const key of Object.keys(FLAGS)) fallback[key] = value[key] === true;
        fill(fallback);
        original = read();
        unknownAuthor = Boolean(original && value.author_provider && !AUTHORS.includes(value.author_provider));
        sync();
      }
    }
    function valid() {
      sync();
      return !phase.value || (stalls.reportValidity() && author.reportValidity());
    }
    function read() {
      if (!phase.value) return null;
      const value = { phase: phase.value, stall_count: Number(stalls.value), author_provider: author.value };
      for (const key of Object.keys(FLAGS)) value[key] = flags[key].checked;
      return context(value);
    }
    function apply(payload, editing) {
      const compute = read();
      // Omission preserves failures that occurred while the editor was open.
      if (editing ? JSON.stringify(original) !== JSON.stringify(compute) : compute !== null) {
        payload.compute = compute;
      }
    }
    phase.addEventListener("change", sync);
    stalls.addEventListener("input", sync);
    stalls.addEventListener("change", sync);
    author.addEventListener("change", sync);
    for (const input of Object.values(flags)) input.addEventListener("change", sync);
    clear.addEventListener("click", () => {
      previewOut.textContent = "";
      fill(null);
    });
    previewBtn.addEventListener("click", async () => {
      previewBtn.disabled = true;
      try {
        const ctx = read();
        if (!ctx) { previewOut.textContent = "Choose a phase first."; return; }
        const helper = root.FWDispatchPreview;
        if (!helper || typeof helper.evaluateDispatch !== "function") {
          previewOut.textContent = "Dispatch preview helper unavailable.";
          return;
        }
        previewOut.textContent = "Evaluating route…";
        const { decision } = await helper.evaluateDispatch(ctx);
        previewOut.textContent = helper.formatDecision(decision);
      } catch (err) {
        previewOut.textContent = "Preview failed: " + (err?.message || "request failed");
      } finally {
        previewBtn.disabled = false;
      }
    });
    load(null);
    return { element, load, valid, read, apply };
  }
  root.ScheduleCompute = { editor, context };
})(globalThis);
