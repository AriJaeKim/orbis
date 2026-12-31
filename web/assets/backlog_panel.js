(() => {
  "use strict";
  const anchor = document.getElementById("backlogPanel");
  if (!anchor || document.getElementById("backlogActions")) return;
  const root = "/v1/backlog";
  const limit = 25;
  // The status summary route comes from the generated contract. The specifier stays a literal so the
  // file-size reachability gate can follow it, and it resolves against this script's URL.
  const COUNTS_PREFIX = "Counts: ";
  const RECONCILED_PREFIX = "last_reconciled_at: ";
  const DEGRADED_PREFIX = "**degraded** ";
  const URGENT_PRIORITY = "P0";
  const READ_OPTIONS = Object.freeze({method: "GET", credentials: "same-origin", redirect: "error", cache: "no-store"});
  let offset = 0;
  function element(tag, text = "", className = "") {
    const node = document.createElement(tag);
    node.textContent = text;
    node.className = className;
    return node;
  }
  function button(text, click) {
    const node = element("button", text, "chip-btn");
    node.type = "button";
    node.onclick = click;
    return node;
  }
  function choices(label, values) {
    const select = element("select");
    select.setAttribute("aria-label", label);
    for (const value of values) select.append(element("option", value));
    select.value = values[0];
    return select;
  }
  function field(label, required = true) {
    const input = element("input");
    input.placeholder = label;
    input.setAttribute("aria-label", label);
    input.required = required;
    return input;
  }
  const panel = element("section", "", "panel rag-panel");
  panel.id = "backlogActions";
  const filter = choices("Filter by status", [
    "all", "proposed", "todo", "in_progress", "in_review", "blocked", "done", "dropped"
  ]);
  const message = element("p");
  message.setAttribute("role", "status");
  const summary = element("p", "", "backlog-summary");
  summary.id = "backlogStatusSummary";
  summary.setAttribute("aria-live", "polite");
  const list = element("div", "", "backlog-list");
  const add = element("details");
  const form = element("form");
  const title = field("Title"), repo = field("Repository"), notes = field("Notes", false);
  const priority = choices("Priority", ["P2", "P0", "P1", "P3"]);
  const status = choices("Initial status", ["todo", "proposed", "blocked", "in_progress", "in_review"]);
  form.append(title, repo, priority, status, notes, element("button", "Save item", "chip-btn"));
  add.append(element("summary", "+ Add Backlog Item"), form);
  const previous = button("Previous", () => load(offset - limit));
  const next = button("Next", () => load(offset + limit));
  panel.append(element("h3", "Backlog & Actions"), summary, filter,
    button("Refresh", () => Promise.all([load(offset), loadSummary()])), add, message, list, previous, next);
  anchor.before(panel);

  async function request(path, body) {
    const response = await fetch(path, {
      method: body ? "POST" : "GET", credentials: "same-origin", redirect: "error",
      cache: "no-store", headers: {"Content-Type": "application/json"},
      body: body && JSON.stringify(body)
    });
    if (!response.ok) throw new Error(response.status === 409
      ? "Item changed. Refresh before trying again." : failure(response));
    return response.json();
  }

  function failure(response) {
    return "Request failed (" + response.status + ").";
  }

  // Daemon summary is markdown: "Counts: {json}", "last_reconciled_at: …", optional "**degraded** reason".
  function parseSummary(text) {
    const lines = text.split("\n");
    const pick = prefix => lines.find(line => line.startsWith(prefix))?.slice(prefix.length).trim();
    const raw = pick(COUNTS_PREFIX);
    const counts = raw ? JSON.parse(raw) : null;
    if (!Number.isSafeInteger(counts?.total)) throw new Error("Summary format not recognised.");
    return {counts, reconciled: pick(RECONCILED_PREFIX), degraded: pick(DEGRADED_PREFIX)};
  }

  function describe({counts, reconciled, degraded}) {
    const statuses = Object.entries(counts.by_status || {}).map(([name, count]) => name + " " + count);
    const urgent = counts.by_priority?.[URGENT_PRIORITY];
    return "Active: " + counts.total + (statuses.length ? " (" + statuses.join(", ") + ")" : "")
      + (urgent ? " · " + URGENT_PRIORITY + " " + urgent : "") + " · Reconciled: " + (reconciled || "unknown")
      + (degraded ? " · Degraded: " + degraded : "");
  }

  let summaryGen = 0;
  async function loadSummary() {
    const gen = ++summaryGen;
    summary.textContent = "Loading status summary…";
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const response = await fetch(V1_ROUTES.getBacklogStatusSummary, READ_OPTIONS);
      if (!response.ok) throw new Error(failure(response));
      const parsed = parseSummary(await response.text());
      if (gen !== summaryGen) return;
      summary.textContent = describe(parsed);
      summary.className = parsed.degraded ? "backlog-summary is-degraded" : "backlog-summary";
    } catch (error) {
      if (gen !== summaryGen) return;
      summary.textContent = "Status summary unavailable. " + error.message;
      summary.className = "backlog-summary is-degraded";
    }
  }

  async function save(path, body, success) {
    panel.inert = true;
    try {
      const result = await request(path, body);
      success?.(result);
      const feedback = result.deduped ? "Already exists: " + result.existing_id + " (" + result.existing_status + "). " : "Saved. ";
      await Promise.all([load(0, feedback), loadSummary()]);
    } catch (error) {
      message.textContent = error.message;
    } finally {
      panel.inert = false;
    }
  }

  form.onsubmit = event => {
    event.preventDefault();
    const proposing = status.value === "proposed";
    const common = {title: title.value.trim(), priority: priority.value};
    const project = repo.value.trim(), description = notes.value.trim() || null;
    function saved(result) {
      form.reset();
      add.open = false;
      filter.value = proposing && !result.deduped ? "proposed" : "all";
    }
    if (proposing) return save(root + "/propose", {...common, project, description, source: "manual"}, saved);
    return save(root, {...common, repo: project, notes: description, status: status.value, source: "web_backlog"}, saved);
  };

  function closeForm(item, done) {
    const details = element("details");
    const receipt = element("form");
    const reference = field(done ? "Merged PR URL or reference" : "Decision reference");
    const note = field("Receipt note");
    receipt.append(reference, note, element("button", done ? "Confirm completion" : "Confirm drop", "chip-btn"));
    receipt.onsubmit = event => {
      event.preventDefault();
      return save(root + "/" + encodeURIComponent(item.id) + "/close", {
        status: done ? "done" : "dropped",
        receipt: { kind: done ? "merged_pr" : "dropped_by_owner", at: new Date().toISOString(),
          reference: reference.value.trim(), note: note.value.trim() }
      });
    };
    details.append(element("summary", done ? "Complete" : "Drop"), receipt);
    return details;
  }

  // Main grants each lease. The deadline comes from Main, so this computer's clock can shift the estimate.
  function leaseLeft(expires) {
    const minutes = Math.floor((Date.parse(expires) - Date.now()) / 60000);
    if (!Number.isFinite(minutes)) return "";
    if (minutes < 1) return minutes < 0 ? " · lease expired" : " · less than 1 min left";
    return " · " + (minutes < 60 ? "" : Math.floor(minutes / 60) + " h ") + minutes % 60 + " min left";
  }

  function lease(item) {
    const box = element("div");
    const release = button("Force Release", () => {
      // Two clicks: another computer can claim the task while the first worker still runs.
      if (release.textContent === "Force Release") {
        release.textContent = "Confirm Force Release";
        return;
      }
      return save(root + "/" + encodeURIComponent(item.id) + "/release", {force: true});
    });
    box.append(element("span", "Claimed by " + item.claim_owner_host
      + (item.claim_worker_id ? " (" + item.claim_worker_id + ")" : "") + leaseLeft(item.claim_expires_at),
    "backlog-pill is-tag"), release);
    return box;
  }

  function review(card, item) {
    const path = root + "/" + encodeURIComponent(item.id);
    const dismiss = element("form");
    const reason = field("Dismissal reason");
    dismiss.append(reason, element("button", "Dismiss", "chip-btn"));
    dismiss.onsubmit = event => {
      event.preventDefault();
      if (reason.value.trim()) return save(path + "/dismiss", {reason: reason.value.trim()});
      message.textContent = "Enter a dismissal reason.";
    };
    card.append(button("Promote to todo", () => save(path + "/promote", {})), dismiss);
    return card;
  }

  function row(item) {
    const card = element("article");
    card.append(element("span", item.priority, "backlog-pill is-ahead"),
      element("strong", " " + item.id + " · " + item.title),
      element("div", item.repo + " · " + item.status),
      element("span", item.source || "Source unknown", "backlog-pill is-tag"));
    if (item.notes) card.append(element("p", item.notes.slice(0, 240)));
    if (item.status === "proposed") return review(card, item);
    if (item.claim_owner_host) card.append(lease(item));
    else if (item.status === "blocked" || item.status === "todo") {
      const blocked = item.status === "blocked";
      card.append(button(blocked ? "Unblock → todo" : "Approve → in progress", () =>
        save(root, {id: item.id, action: blocked ? "unblock" : "approve"})));
    }
    if (!["done", "dropped"].includes(item.status)) card.append(closeForm(item, true), closeForm(item, false));
    return card;
  }

  async function load(start, prefix = "") {
    panel.inert = true;
    message.textContent = prefix + "Loading backlog…";
    previous.disabled = next.disabled = true;
    list.replaceChildren();
    try {
      const query = new URLSearchParams({limit, offset: start});
      if (filter.value !== "all") query.set("status", filter.value);
      const data = await request(root + "?" + query);
      const total = data.counts?.total;
      list.replaceChildren(...data.items.map(row));
      offset = start;
      previous.disabled = !offset;
      next.disabled = !Number.isSafeInteger(total) || offset + data.items.length >= total;
      message.textContent = prefix + (Number.isSafeInteger(total) ? total + " items" : "Total unavailable");
    } catch (error) {
      message.textContent = prefix + "Backlog unavailable. " + error.message;
    } finally {
      panel.inert = false;
    }
  }
  filter.onchange = () => load(0);
  load(0);
  loadSummary();
})();
