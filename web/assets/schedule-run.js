// Shared by native schedule rows, long press and the loop editor.
(function (root) {
  "use strict";
  const POLL_MS = 2000;
  const MAX_POLLS = 900;
  const inFlight = new Set();

  function detail(error) {
    if (typeof error === "string") return error;
    return [error?.code, error?.reason, error?.failure_category, error?.diagnostic || error?.message || error?.detail]
      .filter(value => typeof value === "string" && value).join(" · ");
  }

  function failure(text) {
    const raw = String(text || "No diagnostic returned");
    const marker = "cli_failed ";
    const index = raw.indexOf(marker);
    if (index !== -1) {
      try {
        const exit = JSON.parse(raw.slice(index + marker.length));
        return [exit.provider, exit.failure_category, Number.isInteger(exit.exit_code) && "exit " + exit.exit_code,
          exit.diagnostic].filter(Boolean).join(" · ") || raw;
      } catch { /* Legacy summaries are already bounded by the daemon. */ }
    }
    return raw;
  }

  function state(schedule, row = schedule.run_history?.at(-1)) {
    const latest = row === schedule.run_history?.at(-1);
    const live = latest && (schedule.running ? "running" : schedule.last_run_status);
    if (row?.status === "pending") return (row.run_status || live) === "running" ? "running" : "queued";
    return row?.status || live || (schedule.last_outcome?.startsWith?.("error:") ? "failed" : "");
  }

  function eligible(item) {
    return !!item.id && !item.auto_retire && item.status !== "completed" &&
      !["pending", "queued", "running"].includes(state(item)) &&
      !item.run_history?.some(row => row.status === "pending") && !inFlight.has(item.id);
  }

  // Only a terminal receipt for this occurrence proves the result. A 202 is an
  // admission, and a later unrelated run must never be substituted for this one.
  async function track(receipt, read, report, temporary = false) {
    const id = receipt?.occurrence_id || receipt?.schedule?.run_history?.at(-1)?.occurrence_id;
    let current = receipt?.run_status || (receipt?.queued ? "queued" : "unconfirmed");
    report(current);
    if (!id && !temporary) return false;
    for (let attempt = 0; attempt < MAX_POLLS; attempt++) {
      const record = await read();
      const history = record?.run_history || [];
      const row = id ? history.find(run => run.occurrence_id === id) : history.at(-1);
      if (!row) throw new Error("Run receipt unavailable");
      const next = state(record, row);
      if (next === "failed" || next === "skipped" || next === "succeeded") {
        report(next, next === "succeeded" ? "" : failure(row.summary || record.last_outcome));
        return true;
      }
      if (!["queued", "running"].includes(next)) throw new Error("Unknown run status");
      if (next !== current) report(next);
      current = next;
      await new Promise(resolve => setTimeout(resolve, POLL_MS));
    }
    throw new Error("Check schedule history for the final result");
  }

  function message(label, status, reason) {
    return "Run " + status + " · " + label + (reason ? " · " + reason : "");
  }

  function confirmDelete(name) {
    return root.confirm("Delete schedule “" + name + "”? This cannot be undone.");
  }

  function confirmRemoval(message) {
    const dialog = root.document.createElement("dialog");
    const text = root.document.createElement("p");
    text.textContent = message;
    dialog.setAttribute("aria-label", message);
    dialog.append(text);
    for (const label of ["Cancel", "Delete"]) {
      const button = root.document.createElement("button");
      button.type = "button";
      button.className = "mini-btn";
      button.textContent = label;
      button.autofocus = label === "Cancel";
      button.addEventListener("click", () => dialog.close(label));
      dialog.append(button);
    }
    return new Promise(resolve => {
      dialog.addEventListener("close", () => {
        dialog.remove();
        resolve(dialog.returnValue === "Delete");
      }, { once: true });
      root.document.body.append(dialog);
      dialog.showModal();
    });
  }

  root.ScheduleRun = { detail, failure, state, eligible, inFlight, track, message, confirmDelete, confirmRemoval };
})(globalThis);
