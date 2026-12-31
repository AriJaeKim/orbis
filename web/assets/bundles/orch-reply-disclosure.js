
(() => {
  const ORCH_COLLAPSE_PREVIEW_CHARS = 120;
  const stream = document.getElementById("orchStream");
  const toolbar = document.getElementById("orchToggleAll");
  const collapsed = new Set();
  const controls = new WeakMap();
  let nextBodyId = 0;
  let replies = [];

  function hasExpandedReply() {
    return replies.some(({ button, body }) =>
      !button.disabled && !body.hidden && !body.closest("#fwOrchOutputs[hidden]"));
  }

  function syncToolbar() {
    toolbar.hidden = !replies.length;
    toolbar.disabled = !replies.some(reply => !reply.button.disabled);
    toolbar.textContent = !toolbar.disabled && !hasExpandedReply() ? "Expand all" : "Collapse all";
  }

  function createControl(row, body, index) {
    const thread = row.dataset.replyThread || window.__fwActiveChatThreadId || "";
    const key = JSON.stringify([thread, row.dataset.replyId || index]);
    const button = document.createElement("button");
    button.type = "button";
    button.className = "reply-toggle";
    body.id = body.id || "orch-reply-" + (++nextBodyId);
    button.setAttribute("aria-controls", body.id);
    const preview = document.createElement("div");
    preview.className = "reply-preview";
    const snippet = document.createElement("span");
    const count = document.createElement("small");
    preview.append(snippet, count);
    if (row.classList.contains("orch-feed-output")) {
      // Keep disclosure independent of the existing open-thread action.
      row.append(button);
      row.append(preview);
    } else if (row.firstElementChild?.classList?.contains("orch-entry-head")) {
      row.firstElementChild.append(button);
      row.firstElementChild.after(preview);
    } else if (row.firstElementChild && (row.firstElementChild.tagName === "STRONG" || row.firstElementChild.classList?.contains("orch-entry-meta"))) {
      const head = document.createElement("div");
      head.className = "orch-entry-head";
      const labelEl = row.firstElementChild;
      labelEl.before(head);
      head.append(labelEl, button);
      head.after(preview);
    } else if (row.firstElementChild) {
      row.firstElementChild.after(button, preview);
    } else {
      row.prepend(button, preview);
    }

    function render() {
      button.disabled = row.dataset.streaming === "true";
      const hide = !button.disabled && collapsed.has(key);
      body.hidden = hide;
      preview.hidden = !hide;
      button.setAttribute("aria-expanded", String(!hide));
      button.setAttribute("aria-label", hide ? "Expand reply" : "Collapse reply");
      button.textContent = hide ? "\u25b8 Expand" : "\u25be Collapse";
      if (hide) {
        const text = row.dataset.rawMessage ?? body.textContent;
        const lines = text.split(/\r\n?|\n/);
        const first = Array.from(lines.find(line => line.trim())?.trim() || "Reply");
        snippet.textContent = first.slice(0, ORCH_COLLAPSE_PREVIEW_CHARS).join("") +
          (first.length > ORCH_COLLAPSE_PREVIEW_CHARS ? "\u2026" : "");
        count.textContent = lines.length + (lines.length === 1 ? " line" : " lines") +
          " \u00b7 " + Array.from(text).length + " chars";
      }
    }
    function setCollapsed(hide) {
      if (button.disabled) return;
      if (hide) collapsed.add(key);
      else collapsed.delete(key);
      render();
    }
    button.addEventListener("click", () => {
      setCollapsed(!body.hidden);
      syncToolbar();
    });
    render();
    return { button, body, render, setCollapsed };
  }

  // The main console appends replies, while history and cached threads replace rows.
  function syncRows() {
    replies = [];
    const rows = stream.querySelectorAll(
      ':scope > .orch-entry[data-kind="assistant"]:not(.fw-subs-card), ' +
      ':scope > .orch-entry.is-assistant, :scope > #fwMainConsoleLiveFeed .orch-feed-output'
    );
    for (const row of rows) {
      let control = controls.get(row);
      if (!control) {
        const body = row.querySelector(":scope > .fw-md, :scope > * > .orch-feed-body");
        if (!body) continue;
        control = createControl(row, body, replies.length);
        controls.set(row, control);
      }
      replies.push(control);
    }
    syncToolbar();
  }
  toolbar.addEventListener("click", () => {
    const hide = hasExpandedReply();
    if (!hide && stream.querySelector("#fwOrchOutputs[hidden]")) {
      // Let the card update its stored preference and accessibility state.
      stream.querySelector('button[aria-controls="fwOrchOutputs"]')?.click();
    }
    replies.forEach(reply => reply.setCollapsed(hide));
    syncToolbar();
  });
  let liveFeedObserved = null;
  const childObserver = new MutationObserver(() => {
    syncRows();
    bindLiveFeedObserver();
  });
  function bindLiveFeedObserver() {
    const feed = stream.querySelector(":scope > #fwMainConsoleLiveFeed");
    if (feed && feed !== liveFeedObserved) {
      liveFeedObserved = feed;
      childObserver.observe(feed, { childList: true });
    }
  }
  childObserver.observe(stream, { childList: true });
  bindLiveFeedObserver();
  new MutationObserver(records => {
    const changes = records.filter(record => record.attributeName === "data-streaming");
    for (const record of changes) controls.get(record.target)?.render();
    if (changes.length || records.some(record => record.target.id === "fwOrchOutputs")) syncToolbar();
  }).observe(stream, { attributes: true, subtree: true, attributeFilter: ["data-streaming", "hidden"] });
  syncRows();
})();
