(function (host) {
  "use strict";
  const {mount, el, button, request} = host.FWOperatorPanel;
  const STATUS_TEXT = {
    active: "Active",
    awaiting_sanctioned_feed: "Awaiting a sanctioned X feed (RSS/Atom URL or X API v2). X pages are never scraped.",
    unconfigured: "Not configured",
    disabled: "All accounts disabled",
  };
  const URL_FIELDS = [
    ["rss_atom_url", "X posts RSS/Atom feed URL"],
    ["github_atom_url", "GitHub activity Atom URL"],
    ["github_starred_url", "GitHub starred API URL"],
  ];
  const unknown = value => value == null ? "unknown" : String(value);
  function field(labelText, input) {
    const label = el("label", labelText);
    label.append(input);
    return label;
  }
  function sourceResults(results) {
    if (!results || typeof results !== "object") return "No checks yet";
    return Object.entries(results).map(([kind, r]) => kind + ": " +
      (r?.ok ? "ok, " + unknown(r.new_count) + " new" : "failed (" + unknown(r?.error) + ")")).join(" · ");
  }
  const TRIAGE_SOURCES = {
    default: "Using the built-in instructions",
    config: "Using your custom instructions",
    file: "Using an instructions file",
  };
  /* The fields stay in place between refreshes, so a refresh never discards a draft. */
  function triageEditor(save) {
    const node = el("article"), status = el("p"), current = el("p", null, "setting-desc");
    const shown = el("details"), form = el("form"), fileForm = el("form");
    const text = el("textarea", null, "tool-select"), path = el("input", null, "tool-select");
    const textLabel = field("Custom instructions", text);
    let saved = ["", ""];
    text.name = "triage_instructions";
    text.rows = 6;
    text.required = true;
    path.name = "triage_instructions_path";
    path.placeholder = "triage/rules.md";
    path.required = true;
    current.style.whiteSpace = "pre-wrap";
    shown.append(el("summary", "Instructions in use"), current);
    form.append(textLabel, el("button", "Save instructions", "tool-btn"));
    fileForm.append(field("Or a .md or .txt file in the Fleet Watch folder", path),
      el("button", "Use file", "tool-btn"));
    form.addEventListener("submit", event => {
      event.preventDefault();
      save({triage_instructions: text.value}, "Saved the triage instructions");
    });
    fileForm.addEventListener("submit", event => {
      event.preventDefault();
      save({triage_instructions_path: path.value.trim()}, "Now using " + path.value.trim());
    });
    node.append(el("strong", "Triage instructions"), status, shown, form, fileForm,
      button("Use default", () => save({triage_instructions: null, triage_instructions_path: null},
        "Now using the built-in instructions")));
    function update(triage, reset) {
      node.hidden = !triage || typeof triage !== "object";
      if (node.hidden) return;
      const limit = Number(triage.max_bytes);
      status.textContent = [TRIAGE_SOURCES[triage.source] || unknown(triage.source),
        triage.source === "file" && triage.instructions_path,
        triage.truncated && "Cut at the size limit",
        triage.error && "Your file could not be used (" + triage.error + ")",
        limit > 0 && "Limit " + limit + " bytes"].filter(Boolean).join(" · ");
      current.textContent = unknown(triage.instructions);
      const next = [triage.source === "config" ? triage.instructions || "" : "", triage.instructions_path || ""];
      const draft = text.value !== saved[0] || path.value !== saved[1];
      if (draft && !reset) return;
      [text.value, path.value] = next;
      // A textarea can normalize its text, so compare later edits with what it kept.
      saved = [text.value, path.value];
    }
    return {node, update};
  }
  mount("xWatchPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const summary = el("p"), rows = el("div");
    const triage = triageEditor((body, message) => run(async () => {
      render(await request(V1_ROUTES.patchXWatch, "PATCH", body), true);
      return message;
    }));
    content.append(summary, triage.node, rows);
    function accountCard(account, bounds) {
      const card = el("article"), title = el("strong"), status = el("p"), results = el("p");
      title.textContent = "@" + account.handle;
      status.textContent = ["X: " + (STATUS_TEXT[account.x_status] || account.x_status),
        "Last check " + unknown(account.last_checked_at),
        "Next check " + unknown(account.next_check_at),
        "Seen posts " + unknown(account.seen_status_count),
        "Seen feed items " + unknown(account.seen_feed_count)].join(" · ");
      results.textContent = sourceResults(account.last_result);
      const form = el("form"), inputs = {};
      for (const [key, labelText] of URL_FIELDS) {
        const input = el("input", null, "tool-select");
        input.type = "url";
        input.value = account.sources?.[key] || "";
        input.placeholder = "https://…";
        inputs[key] = input;
        form.append(field(labelText, input));
      }
      const interval = el("input", null, "tool-select");
      interval.type = "number";
      interval.min = String(bounds[0]);
      interval.max = String(bounds[1]);
      interval.step = "60";
      interval.value = String(account.interval_seconds);
      const enabled = el("input");
      enabled.type = "checkbox";
      enabled.checked = account.enabled === true;
      form.append(field("Interval (seconds)", interval), field("Enabled", enabled),
        el("button", "Save", "tool-btn"));
      form.addEventListener("submit", event => {
        event.preventDefault();
        run(async () => {
          const body = {handle: account.handle, interval_seconds: Number(interval.value), enabled: enabled.checked};
          for (const [key] of URL_FIELDS) body[key] = inputs[key].value.trim() || null;
          const saved = await request(V1_ROUTES.patchXWatch, "PATCH", body);
          render(saved);
          return "Saved @" + account.handle;
        });
      });
      card.append(title, status, results, form);
      return card;
    }
    function render(data, resetTriage = false) {
      if (!data || !Array.isArray(data.accounts)) throw new Error("Invalid account watch state");
      summary.textContent = [STATUS_TEXT[data.status] || data.status,
        "Delivers to " + unknown(data.target_thread_id)].join(" · ");
      triage.update(data.triage, resetTriage);
      const bounds = Array.isArray(data.interval_bounds_seconds) ? data.interval_bounds_seconds : [900, 86400];
      rows.replaceChildren(...data.accounts.map(account => accountCard(account, bounds)));
      const add = el("form"), handle = el("input", null, "tool-select");
      handle.pattern = "@?[A-Za-z0-9_]{1,15}";
      handle.required = true;
      add.append(field("Add account handle", handle), el("button", "Add account", "tool-btn"));
      add.addEventListener("submit", event => {
        event.preventDefault();
        run(async () => {
          render(await request(V1_ROUTES.patchXWatch, "PATCH", {handle: handle.value.trim()}));
          return "Added " + handle.value.trim();
        });
      });
      rows.append(add);
    }
    return async () => render(await request(V1_ROUTES.getXWatch));
  });
})(window);
