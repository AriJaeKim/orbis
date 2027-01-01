/* Pack source, scan findings, line waivers and the removed-pack list. */
(function (host) {
  "use strict";
  const STATES = {
    pinned: "Pinned (not fetched)",
    modified: "Modified since it was pinned. Not used in loops.",
    removed: "Removed. Not used in loops.",
    removals_unavailable: "The removed-pack list could not be read. Not used in loops.",
    blocked: "Blocked by the scan. Not used in loops.",
    local: "Local",
  };
  const FIELDS = { name: "Name", domain: "Domain", description: "Description" };
  const REASON_PROMPT = "Why is this line safe? The reason is saved with the waiver.";

  function el(tag, text, className) {
    const fn = (typeof window !== "undefined" && window.fwElTextClass) || host.fwElTextClass;
    return typeof fn === "function"
      ? fn(tag, text, className)
      : Object.assign(document.createElement(tag), text != null ? { textContent: String(text) } : null, className ? { className } : null);
  }
  function button(label, action) {
    const node = el("button", label, "mini-btn");
    node.type = "button";
    node.addEventListener("click", action);
    return node;
  }
  const sameLine = (waiver, finding) => waiver.asset === finding.asset &&
    waiver.field === finding.field && waiver.rule_id === finding.rule_id &&
    waiver.line === finding.line && waiver.asset_sha256 === finding.asset_sha256;

  /** Send one change, then reload the pack list. `context` comes from the packs panel. */
  async function request(path, method, context, payload) {
    context.panel.inert = true;
    try {
      const response = await fetch(path, {
        method, headers: context.headers(), cache: "no-store", redirect: "error",
        body: payload === undefined ? undefined : JSON.stringify(payload),
      });
      const data = await response.json().catch(() => null);
      if (!response.ok || !data) throw new Error(data?.error?.code || "Request failed (" + response.status + ")");
      return data;
    } finally {
      context.panel.inert = false;
    }
  }
  function perform(context, action) {
    return async () => {
      try {
        if (await action() !== false) await context.reload();
      } catch (error) {
        context.status.textContent = error.message;
      }
    };
  }
  async function saveWaivers(context, id, waivers) {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    return request(V1_ROUTES.putPacksIdWaivers.replace("{id}", encodeURIComponent(id)), "PUT", context, { waivers });
  }

  function findingRow(context, pack, info, finding) {
    const place = finding.field ? FIELDS[finding.field] || finding.field
      : "Asset " + (finding.asset + 1) + (finding.line ? ", line " + finding.line : "");
    const row = el("li", place + " · " + finding.severity + " · " + finding.message +
      (finding.waived ? " · Waived" : ""));
    if (finding.waived) {
      row.append(button("Remove waiver", perform(context, () =>
        saveWaivers(context, pack.id, info.waivers.filter(w => !sameLine(w, finding))))));
    } else if (finding.waivable) {
      row.append(button("Waive line", perform(context, () => {
        const reason = prompt(REASON_PROMPT)?.trim();
        if (!reason) return false;
        const { asset, field, rule_id, line, asset_sha256 } = finding;
        return saveWaivers(context, pack.id, [...info.waivers, { asset, field, rule_id, line, asset_sha256, reason }]);
      })));
    }
    return row;
  }

  /** Details shown under one pack. Built-in packs have none unless there is something to report. */
  function details(context, pack, info) {
    if (!info) return null;
    const node = el("details", null, "setting-desc");
    const open = info.findings.filter(f => !f.waived).length;
    node.append(el("summary", (STATES[info.state] || info.state) + (open ? " · " + open + " to review" : "")));
    if (info.removal_reason) node.append(el("p", "Reason: " + info.removal_reason));
    if (pack.source) {
      node.append(el("p", [pack.source.repo, pack.source.subdir, "commit " + pack.source.sha].filter(Boolean).join(" · ")));
      node.append(el("p", "Orbis records this source but never downloads it or compares the pack with it."));
    }
    const list = el("ul");
    for (const finding of info.findings) list.append(findingRow(context, pack, info, finding));
    node.append(info.findings.length ? list : el("p", "The scan found nothing to review."));
    return node;
  }

  function removalForm(context, V1_ROUTES) {
    const form = el("form");
    const field = (label, name, required) => {
      const wrap = el("label", label);
      const input = el("input", null, "tool-select");
      input.name = name;
      input.required = required;
      wrap.append(input);
      form.append(wrap);
      return input;
    };
    const id = field("Pack ID", "id", true);
    const repo = field("Repository (optional, https)", "repo", false);
    const reason = field("Reason", "reason", true);
    form.append(el("button", "Mark as removed", "mini-btn"));
    form.addEventListener("submit", event => {
      event.preventDefault();
      const entry = { id: id.value.trim(), match: repo.value.trim() ? "id_or_repo" : "id_only", reason: reason.value.trim() };
      if (repo.value.trim()) entry.repo = repo.value.trim();
      return perform(context, () => request(V1_ROUTES.postPackRemovals, "POST", context, entry))();
    });
    return form;
  }

  /** The removed-pack list. A removed pack cannot be added, enabled or used in loops. */
  async function renderRemovals(context, root) {
    const node = el("details", null, "setting-desc");
    node.append(el("summary", "Removed packs"));
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const { removals } = await request(V1_ROUTES.getPackRemovals, "GET", context);
      const list = el("ul");
      for (const entry of removals) {
        const row = el("li", [entry.id, entry.repo, entry.reason, entry.built_in ? "Ships with Orbis" : null]
          .filter(Boolean).join(" · "));
        if (!entry.built_in) {
          row.append(button("Allow again", perform(context, () =>
            request(V1_ROUTES.deletePackRemovalsId.replace("{id}", encodeURIComponent(entry.id)), "DELETE", context))));
        }
        list.append(row);
      }
      node.append(removals.length ? list : el("p", "No packs are marked as removed."), removalForm(context, V1_ROUTES));
    } catch (error) {
      node.append(el("p", "The list is unavailable: " + error.message));
    }
    root.replaceChildren(node);
  }

  host.FWPackProvenance = { STATES, details, renderRemovals };
})(globalThis);
