// Monitor command and notepad of a native schedule, inside its editor.
(function (root) {
  "use strict";
  const MAX_TIMEOUT_SECS = 120;
  const MS_PER_SEC = 1000;

  function notepadPath(id, query = "") {
    return "/" + encodeURIComponent(id) + "/notepad" + query;
  }

  function retryLabel(schedule) {
    if (schedule?.status && schedule.status !== "active") return "";
    const retry = schedule?.retry;
    if (!Number.isInteger(retry?.attempt) || !Number.isFinite(retry.retry_at_ms)) return "";
    const at = new Date(retry.retry_at_ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
    return "Retry " + retry.attempt + " at " + at + ": the last run failed before using a tool";
  }

  // `call(method, path, body)` reaches the schedules API and throws on failure.
  function editor(doc, call) {
    function make(tag, className, text) {
      const node = doc.createElement(tag);
      if (className) node.className = className;
      if (text) node.textContent = text;
      return node;
    }
    function field(parent, title, tag, className = "fws-input") {
      const label = make("label", "fws-field");
      const input = make(tag, className);
      label.append(make("span", "fws-label", title), input);
      parent.append(label);
      return input;
    }
    function button(title, onClick) {
      const node = make("button", "mini-btn", title);
      node.type = "button";
      node.addEventListener("click", onClick);
      return node;
    }

    const element = make("div", "fws-field");
    const monitorBox = make("fieldset", "fws-field");
    monitorBox.append(make("legend", "", "Monitor"),
      make("span", "fws-hint", "Runs this command first and skips the run when its output has not changed. " +
        "Leave empty to always run. The change joins the prompt, " +
        "except for backlog schedules and fixed-prompt local jobs."));
    const command = field(monitorBox, "Command", "input", "fws-input mono");
    command.type = "text";
    command.placeholder = "git";
    const args = make("textarea", "fws-input mono");
    const argsTitle = make("span", "fws-label", "");
    const argsLabel = make("label", "fws-field");
    argsLabel.append(argsTitle, args);
    monitorBox.append(argsLabel);
    args.rows = 3;
    const directory = field(monitorBox, "Working directory", "input", "fws-input mono");
    directory.type = "text";
    directory.placeholder = "Default";
    const timeout = field(monitorBox, "Timeout (seconds)", "input");
    Object.assign(timeout, { type: "number", min: "0.1", max: String(MAX_TIMEOUT_SECS), step: "any", placeholder: "30" });

    const notesBox = make("fieldset", "fws-field");
    const usage = make("span", "fws-hint", "");
    const list = make("div", "stack");
    const status = make("div", "fws-hint", "");
    status.setAttribute("role", "status");
    notesBox.append(make("legend", "", "Notepad"),
      make("span", "fws-hint", "Notes the schedule keeps between runs. Each run sees them, " +
        "except for backlog schedules and fixed-prompt local jobs. Changes here save at once."), usage, list);
    const newKey = field(notesBox, "New note", "input", "fws-input mono");
    newKey.type = "text";
    newKey.placeholder = "Key";
    const newValue = make("textarea", "fws-input");
    newValue.rows = 2;
    newValue.placeholder = "Value";
    newValue.setAttribute("aria-label", "New note value");
    const add = button("Add note", async () => {
      const saved = await write("PUT", "", { key: newKey.value, value: newValue.value }, "Added");
      if (saved) newKey.value = newValue.value = "";
    });
    const clear = button("Clear all notes", () => {
      if (root.confirm("Delete every note of this schedule? This cannot be undone.")) {
        return write("DELETE", "?all=true", undefined, "Cleared");
      }
    });
    notesBox.append(newValue, add, clear, status);
    element.append(monitorBox, notesBox);

    let id = null;
    let original = "null";
    // Arguments that are empty or hold line breaks cannot be shown one per line.
    let argsAsJson = false;

    function readArgs() {
      if (!argsAsJson) return args.value.split("\n").map(arg => arg.replace(/\r$/, "")).filter(Boolean);
      const parsed = JSON.parse(args.value || "[]");
      if (!Array.isArray(parsed) || parsed.some(arg => typeof arg !== "string")) throw new Error("not a list of strings");
      return parsed;
    }

    function valid() {
      args.setCustomValidity("");
      if (!command.value.trim()) return true;
      try { readArgs(); } catch { args.setCustomValidity("Enter a JSON array of strings."); }
      return args.reportValidity() && timeout.reportValidity();
    }

    function read() {
      const name = command.value.trim();
      if (!name) return null;
      const monitor = { command: name };
      const values = readArgs();
      if (values.length) monitor.args = values;
      if (directory.value.trim()) monitor.working_dir = directory.value.trim();
      if (timeout.value) monitor.timeout_ms = Math.round(Number(timeout.value) * MS_PER_SEC);
      return monitor;
    }

    let rows = [];

    // Writing one note must not discard unsaved text in another row.
    function render(notepad, changedKey) {
      const drafts = new Map(rows.filter(row => row.key !== changedKey && row.box.value !== row.saved)
        .map(row => [row.key, row.box.value]));
      usage.textContent = notepad.total_bytes + " / " + notepad.max_total_bytes + " bytes used, at most " +
        notepad.max_value_bytes + " per note";
      list.replaceChildren();
      rows = notepad.entries.map(entry => {
        const line = make("div", "fws-field");
        const box = field(line, entry.key, "textarea");
        box.rows = 2;
        box.value = drafts.get(entry.key) ?? entry.value;
        line.append(button("Save note", () => write("PUT", "", { key: entry.key, value: box.value }, "Saved")),
          button("Delete note", () => write("DELETE", "?key=" + encodeURIComponent(entry.key), undefined, "Deleted", entry.key)));
        list.append(line);
        return { key: entry.key, box, saved: entry.value };
      });
      clear.hidden = !rows.length;
    }

    async function write(method, query, body, done, key = body?.key) {
      const target = id;
      status.textContent = "";
      try {
        const { notepad } = await call(method, notepadPath(target, query), body);
        if (target !== id) return false;
        render(notepad, key);
        status.textContent = done;
        return true;
      } catch (error) {
        if (target === id) status.textContent = "Not saved: " + error.message;
        return false;
      }
    }

    async function load(schedule) {
      const monitor = schedule?.monitor;
      const saved = monitor?.args || [];
      argsAsJson = saved.some(arg => !arg || /[\r\n]/.test(arg));
      argsTitle.textContent = argsAsJson ? "Arguments (JSON array)" : "Arguments (one per line)";
      command.value = monitor?.command || "";
      args.value = argsAsJson ? JSON.stringify(saved) : saved.join("\n");
      directory.value = monitor?.working_dir || "";
      timeout.value = monitor?.timeout_ms ? String(monitor.timeout_ms / MS_PER_SEC) : "";
      original = JSON.stringify(read());

      const target = id = schedule?.id || null;
      rows = [];
      list.replaceChildren();
      usage.textContent = status.textContent = newKey.value = newValue.value = "";
      clear.hidden = true;
      notesBox.hidden = !target;
      if (!target) return;
      try {
        const { notepad } = await call("GET", notepadPath(target));
        if (target === id) render(notepad);
      } catch (error) {
        if (target === id) status.textContent = "Notes unavailable: " + error.message;
      }
    }

    return {
      element, load, read, valid,
      // Only a change is sent, so saving never undoes a monitor set elsewhere.
      apply(payload) {
        const monitor = read();
        if (JSON.stringify(monitor) !== original) payload.monitor = monitor;
      },
    };
  }

  root.ScheduleState = { editor, retryLabel };
})(globalThis);
