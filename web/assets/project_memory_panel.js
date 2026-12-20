(() => {
  "use strict";

  const categories = ["architecture", "build", "deploy", "convention", "gotcha", "lesson"];
  const mounted = new WeakMap();

  function element(tag, text, className) {
    const node = document.createElement(tag);
    if (text !== undefined) node.textContent = text;
    if (className) node.className = className;
    return node;
  }

  function button(text, action, accent = false) {
    const node = element("button", text, accent ? "mini-btn is-accent" : "mini-btn");
    node.type = "button";
    node.addEventListener("click", action);
    return node;
  }

  function field(label, type = "text") {
    const node = element(type === "textarea" || type === "select" ? type : "input");
    if (node.tagName === "INPUT") node.type = type;
    node.className = type === "select" ? "fw-proj-select" : "fw-proj-input";
    node.setAttribute("aria-label", label);
    node.placeholder = label;
    return node;
  }

  function mount(root, projectId) {
    if (!root || mounted.get(root)?.id === projectId) return;
    const session = { id: projectId };
    mounted.set(root, session);
    const active = () => mounted.get(root) === session;
    const title = element("h3", "Project Memory", "fw-proj-sec-title");
    const status = element("div", "", "live-empty-note");
    status.setAttribute("role", "status");
    root.replaceChildren(title, status);
    if (typeof projectId !== "string" || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(projectId)) {
      status.textContent = "Choose a saved project to manage its memory.";
      return;
    }
    const operations = {
      GET: "getProjectsProjectIdMemory", POST: "postProjectsProjectIdMemory",
      PATCH: "patchProjectsProjectIdMemoryId", DELETE: "deleteProjectsProjectIdMemoryId"
    };
    const search = field("Search project memory", "search");
    const bar = element("div", undefined, "fw-proj-inline-form");
    const list = element("div", undefined, "fw-proj-list");
    const editor = element("form");
    const key = field("Key");
    const category = field("Category", "select");
    for (const name of categories) {
      const option = element("option", name);
      option.value = name;
      category.append(option);
    }
    const content = field("Content", "textarea");
    content.rows = 4;
    content.style.width = "100%";
    key.required = content.required = true;
    const evidence = field("Evidence (file:line or document)");
    const sha = field("Full commit SHA (optional)");
    sha.pattern = "[a-fA-F0-9]{40}([a-fA-F0-9]{24})?";
    const pin = field("Pinned", "checkbox");
    pin.className = "";
    const pinLabel = element("label", "Pinned ");
    pinLabel.append(pin);
    const save = element("button", "Create", "mini-btn is-accent");
    save.type = "submit";
    const heading = element("h4");
    const identity = element("div", undefined, "fw-proj-inline-form");
    identity.append(key, category, pinLabel);
    const references = element("div", undefined, "fw-proj-inline-form");
    references.append(evidence, sha);
    editor.append(heading, identity, content, references, save, button("Cancel", () => edit()));
    editor.hidden = true;
    bar.append(search, button("Search", refresh), button("Show all", () => {
      search.value = "";
      return refresh();
    }), button("New memory", () => edit({}), true));
    root.append(bar, editor, list);

    let editingId, original, revision;
    function fields() {
      return {
        key: key.value.trim(), category: category.value, content: content.value,
        evidence_ref: evidence.value.trim() || null, commit_sha: sha.value.trim() || null,
        pinned: pin.checked
      };
    }
    let requestId = 0;
    let saving = false;
    function edit(row) {
      if (saving) return;
      editingId = row?.id;
      editor.hidden = !row;
      if (!row) return;
      heading.textContent = editingId ? "Edit memory" : "New memory";
      save.textContent = editingId ? "Save changes" : "Create";
      key.value = row.key || "";
      category.value = row.category || categories[0];
      content.value = row.content || "";
      evidence.value = row.evidence_ref || "";
      sha.value = row.commit_sha || "";
      pin.checked = Boolean(row.pinned);
      // Compare normalized control values so untouched whitespace and CRLF stay intact.
      original = fields();
      revision = row.updated_at_ms;
      key.focus();
    }

    async function request(method, id, data, query = "") {
      const { v1Route } = await import("./generated/v1-routes.js");
      const path = v1Route(operations[method], projectId, id);
      const options = { method, credentials: "same-origin", cache: "no-store" };
      if (data) {
        options.headers = { "Content-Type": "application/json" };
        options.body = JSON.stringify(data);
      }
      const response = await (window.fwPrivateFetch || window.fetch).call(window, path + query, options);
      if (!response.ok) {
        const message = {
          400: "Check the fields, category and full commit SHA. Content is limited to 4096 bytes.",
          401: "Sign in again to access project memory.",
          404: "That entry is no longer available. Refresh the list.",
          409: method === "PATCH"
            ? "This memory changed in another tab. Copy your edits, then Show all and reopen it."
            : "Project memory is full. Delete an entry before adding another."
        }[response.status];
        throw new Error(message || "Project memory request failed (" + response.status + ").");
      }
      return response.json();
    }

    function render(row) {
      const item = element("article", undefined, "fw-proj-item");
      const label = element("strong", (row.pinned ? "Pinned - " : "") + row.key + " - " + row.category);
      const text = element("p", row.content);
      text.style.whiteSpace = "pre-wrap";
      item.style.overflowWrap = "anywhere";
      const ref = element("div", [row.evidence_ref, row.commit_sha].filter(Boolean).join(" - "), "mono");
      const controls = element("div", undefined, "fw-proj-inline-form");
      controls.append(button("Edit", () => edit(row)),
        button(row.pinned ? "Unpin" : "Pin", () => mutate("PATCH", row.id, { pinned: !row.pinned, expected_updated_at_ms: row.updated_at_ms })),
        button("Delete", () => {
          if (window.confirm("Delete memory \"" + row.key + "\"?")) return mutate("DELETE", row.id);
        }));
      item.append(label, text, ref, controls);
      return item;
    }

    async function refresh() {
      if (saving || !active()) return;
      const current = ++requestId;
      const q = search.value.trim();
      status.textContent = "Loading memory...";
      try {
        const result = await request("GET", undefined, undefined, q ? "?q=" + encodeURIComponent(q) : "");
        if (!active() || current !== requestId) return;
        list.replaceChildren(...result.memories.map(render));
        status.textContent = result.memories.length ? (q ? "Top matches" : "") :
          (q ? "No matching memories." : "No memories yet.");
      } catch (error) {
        if (active() && current === requestId) status.textContent = error.message;
      }
    }

    async function mutate(method, id, data, fromEditor = false) {
      if (saving || !active()) return;
      if (method === "PATCH" && !Number.isSafeInteger(data.expected_updated_at_ms)) {
        status.textContent = "Missing memory revision. Show all and reopen this entry.";
        return;
      }
      saving = save.disabled = true;
      ++requestId;
      status.textContent = "Saving...";
      let result;
      try {
        result = await request(method, id, data);
      } catch (error) {
        status.textContent = error.message;
        return;
      } finally {
        saving = save.disabled = false;
      }
      if (!active()) return;
      if (fromEditor || (method === "DELETE" && editingId === id)) edit();
      else if (editingId === id && method === "PATCH" && revision === data.expected_updated_at_ms) {
        pin.checked = original.pinned = data.pinned;
        revision = result.memory.updated_at_ms;
      }
      if (fromEditor) search.value = "";
      await refresh();
    }

    editor.addEventListener("submit", event => {
      event.preventDefault();
      const data = fields();
      if (!editingId) return mutate("POST", undefined, data, true);
      for (const name of Object.keys(data)) {
        if (data[name] === original[name]) delete data[name];
      }
      if (!Object.keys(data).length) {
        status.textContent = "No changes to save.";
        return;
      }
      return mutate("PATCH", editingId, { ...data, expected_updated_at_ms: revision }, true);
    });
    search.addEventListener("keydown", event => {
      if (event.key === "Enter") {
        event.preventDefault();
        return refresh();
      }
    });
    return refresh();
  }

  window.fwProjectMemory = { mount };
})();
