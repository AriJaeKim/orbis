/* FW Review Process settings: global on/off, default profile, per-scope overrides and
   editable review profiles (GET/PUT /v1/review-process, POST /v1/review-process/profiles,
   PUT/DELETE /v1/review-process/profiles/{id}). Built-in profiles are editable and can be
   reset; custom profiles can be created and deleted. Limits (efforts, max weight, max
   reviewers) come from the daemon response, so nothing numeric is hard-coded here.
   The private-bearer header builder is handed in by setup() and never stored on window.
   DOM is built with createElement/textContent only. */
(function () {
  "use strict";
  const ROOT = "/v1/review-process";
  const PROFILES = ROOT + "/profiles";
  const LOOPBACK = ["localhost", "127.0.0.1", "[::1]"];
  const INHERIT = "";
  const OFF = "__off__";
  const NEW_ID = "custom-profile";
  const HTTP_UNAUTHORIZED = 401;
  const HTTP_CONFLICT = 409;
  const JSON_INDENT = 2;

  function el(tag, props, children) {
    if (typeof window !== "undefined" && typeof window.fwElProps === "function") return window.fwElProps(tag, props, children);
    const node = Object.assign(document.createElement(tag), props || null);
    for (const child of children || []) if (child != null) node.append(child);
    return node;
  }
  function option(value, text, selected) {
    return el("option", { value, textContent: text, selected: !!selected });
  }
  function clone(value) {
    return JSON.parse(JSON.stringify(value));
  }

  function setup(options) {
    const $ = options.byId || (id => document.getElementById(id));
    const headers = options.headers;
    const panel = $("reviewProcessPanel");
    if (!panel) return null;
    const status = $("rpStatus"), editor = $("rpEditor");
    const controls = ["rpEnabled", "rpDefault", "rpProfile", "rpNew"].map($);
    if (!LOOPBACK.includes(options.host ?? location.hostname)) {
      status.textContent = "Open Orbis on loopback to manage the review process.";
      $("rpLoad").disabled = true;
      return null;
    }
    let doc = null, draft = null, creating = false, totals = null;

    async function request(method, path, body, recovering = false) {
      panel.inert = true;
      try {
        if (method !== "GET") {
          if (!Number.isSafeInteger(doc.revision)) throw new Error("Cannot safely save this revision.");
          if (method === "DELETE") path += "?expected_revision=" + doc.revision;
          else body = { ...body, expected_revision: doc.revision };
        }
        const response = await fetch(path, {
          method, headers: headers(), cache: "no-store", redirect: "error",
          body: body === undefined ? undefined : JSON.stringify(body)
        });
        const data = await response.json();
        if (!response.ok) {
          const err = data.error || {};
          if (method !== "GET" && response.status === HTTP_CONFLICT) {
            const reason = err.code === "review_process_revision_conflict"
              ? "Revision conflict" : "Conflict (" + (err.code || "request_failed") + ")";
            const loaded = await request("GET", ROOT, undefined, true);
            status.textContent = reason + ". Your change was not saved. " + (loaded
              ? "Loaded revision " + doc.revision + ". Review the latest settings and try again."
              : "Reload failed. " + status.textContent);
            return false;
          }
          throw new Error(response.status === HTTP_UNAUTHORIZED
            ? "Connect with the private daemon bearer above, then retry."
            : [err.code || "request_failed", err.field].filter(Boolean).join(": "));
        }
        // Never silently rebase a draft onto someone else's edits to the same profile.
        const original = snapshot => snapshot.profiles.find(p => p.id === draft.id);
        const keepDraft = recovering && draft &&
          (creating || JSON.stringify(original(doc)) === JSON.stringify(original(data)));
        doc = data;
        renderSettings();
        if (keepDraft) renderProfileSelect();
        else if (method !== "PUT" || path !== ROOT) select(draft?.id);
        const { schema_version, revision, enabled, default_profile, scope_overrides, profiles } = doc;
        $("rpJson").textContent = JSON.stringify({
          schema_version, revision, enabled, default_profile, scope_overrides, profiles
        }, null, JSON_INDENT);
        status.textContent = method === "GET" ? "Review process loaded."
          : "Saved (revision " + doc.revision + ").";
        return true;
      } catch (error) {
        status.textContent = error.message;
        if (doc) renderSettings();
        return false;
      } finally {
        panel.inert = false;
      }
    }

    function settings(patch) {
      return Object.assign({
        enabled: doc.enabled, default_profile: doc.default_profile,
        scope_overrides: clone(doc.scope_overrides || {})
      }, patch);
    }
    function saveOverride(scope, value) {
      const overrides = clone(doc.scope_overrides || {});
      if (value === INHERIT) delete overrides[scope];
      else if (value === OFF) overrides[scope] = { enabled: false };
      else overrides[scope] = { enabled: true, profile_id: value };
      return request("PUT", ROOT, settings({ scope_overrides: overrides }));
    }

    function renderSettings() {
      for (const c of controls) c.disabled = false;
      $("rpEnabled").checked = !!doc.enabled;
      $("rpEnabled").setAttribute("aria-checked", String(!!doc.enabled));
      $("rpDefault").replaceChildren(...doc.profiles.map(p =>
        option(p.id, p.name, p.id === doc.default_profile)));
      const rows = Object.entries(doc.resolved || {}).map(([scope, r]) => {
        const o = (doc.scope_overrides || {})[scope];
        const current = !o ? INHERIT : o.enabled === false ? OFF : (o.profile_id || INHERIT);
        const select = el("select", { ariaLabel: "Override for " + scope }, [
          option(INHERIT, "Inherit (default / scope match)", current === INHERIT),
          option(OFF, "Off for this scope", current === OFF),
          ...doc.profiles.map(p => option(p.id, "Use " + p.name, current === p.id))
        ]);
        select.onchange = () => saveOverride(scope, select.value);
        const outcome = r.enabled ? "Advisory profile " + r.profile_id : "Profile selection off";
        return el("div", { className: "setting-row" }, [
          el("span", { textContent: scope }), select,
          el("span", { className: "setting-desc", textContent: outcome + " (" + r.reason + ")" })
        ]);
      });
      $("rpScopes").replaceChildren(...rows);
    }

    function renderProfileSelect() {
      const selected = creating ? null : draft?.id;
      $("rpProfile").replaceChildren(option(INHERIT, "Choose a profile to edit", !selected),
        ...doc.profiles.map(p => option(p.id, [p.name, p.built_in ? "Built-in" : "Custom",
          p.enabled ? "On" : "Off"].join(" / "), p.id === selected)));
    }

    function field(labelText, input) {
      return el("label", { style: "display:grid;gap:4px" }, [el("span", { textContent: labelText }), input]);
    }
    function textInput(obj, key, extra) {
      const input = el("input", Object.assign({ value: obj[key] ?? "" }, extra));
      input.oninput = () => { obj[key] = input.value; };
      return input;
    }
    function checkbox(obj, key, text) {
      const input = el("input", { type: "checkbox", checked: !!obj[key] });
      input.onchange = () => { obj[key] = input.checked; renderEditor(); };
      return el("label", {}, [input, el("span", { textContent: " " + text })]);
    }

    function reviewerRow(reviewer, index) {
      const limits = doc.limits;
      const effort = el("select", { ariaLabel: "Effort" },
        limits.efforts.map(e => option(e, e, e === reviewer.effort)));
      effort.onchange = () => { reviewer.effort = effort.value; };
      const weight = el("input", { type: "number", min: "0", max: String(limits.max_weight),
        step: "any", value: String(reviewer.weight), ariaLabel: "Weight" });
      weight.oninput = () => { reviewer.weight = Number(weight.value); renderTotals(); };
      const remove = el("button", { type: "button", className: "mini-btn", textContent: "Remove" });
      remove.onclick = () => { draft.reviewers.splice(index, 1); renderEditor(); };
      return el("div", { className: "setting-row", style: "flex-wrap:wrap;gap:6px" }, [
        textInput(reviewer, "id", { placeholder: "id", ariaLabel: "Reviewer id" }),
        textInput(reviewer, "label", { placeholder: "Label", ariaLabel: "Label" }),
        textInput(reviewer, "provider", { placeholder: "provider", ariaLabel: "Provider" }),
        textInput(reviewer, "model", { placeholder: "model", ariaLabel: "Model" }),
        effort, weight, checkbox(reviewer, "enabled", "Enabled"), remove
      ]);
    }

    function renderTotals() {
      const active = draft.reviewers.filter(r => r.enabled);
      const total = active.reduce((sum, r) => sum + (Number(r.weight) || 0), 0);
      totals.textContent = "Quorum " + draft.quorum_required + " of " + active.length +
        " enabled reviewers; enabled weight total " + total + ".";
    }

    function renderEditor() {
      if (!draft) { editor.hidden = true; editor.replaceChildren(); return; }
      const limits = doc.limits;
      const quorum = el("input", { type: "number", min: "1", step: "1",
        max: String(draft.reviewers.length), value: String(draft.quorum_required) });
      quorum.oninput = () => { draft.quorum_required = Number(quorum.value); renderTotals(); };
      const scopes = el("input", { value: draft.scopes.join(", "),
        placeholder: limits.known_scopes.join(", ") });
      scopes.oninput = () => {
        draft.scopes = scopes.value.split(",").map(s => s.trim()).filter(Boolean);
      };
      const add = el("button", { type: "button", className: "mini-btn", textContent: "+ Reviewer",
        disabled: draft.reviewers.length >= limits.max_reviewers });
      add.onclick = () => {
        draft.reviewers.push({ id: "reviewer-" + (draft.reviewers.length + 1), label: "Reviewer",
          provider: "", model: "", effort: limits.efforts[0], weight: 1, enabled: true });
        renderEditor();
      };
      const save = el("button", { type: "button", className: "mini-btn is-accent", textContent: "Save profile" });
      save.onclick = () => creating ? request("POST", PROFILES, draft)
        : request("PUT", PROFILES + "/" + encodeURIComponent(draft.id), draft);
      const verb = draft.built_in ? "Reset to built-in" : "Delete profile";
      const drop = el("button", { type: "button", className: "mini-btn", textContent: verb, hidden: creating });
      drop.onclick = async () => {
        if (!confirm(verb + " " + draft.id + "?")) return;
        await request("DELETE", PROFILES + "/" + encodeURIComponent(draft.id));
      };
      const cancel = el("button", { type: "button", className: "mini-btn", textContent: "Cancel" });
      cancel.onclick = () => select(creating ? null : draft.id);
      editor.replaceChildren(
        el("strong", { textContent: creating ? "New custom profile" : "Edit " + draft.id +
          (draft.built_in ? " (built-in, ID fixed)" : " (custom, ID fixed)") }),
        field("ID", textInput(draft, "id", { readOnly: !creating, pattern: "[a-z0-9][a-z0-9_-]*" })),
        field("Name", textInput(draft, "name", {})),
        el("div", { className: "setting-row" }, [checkbox(draft, "enabled", "Profile enabled"),
          checkbox(draft, "blind_mode", "Blind mode (reviewers do not see each other)")]),
        field("Quorum required", quorum),
        field("Scopes (comma separated)", scopes),
        el("div", { className: "setting-group-label", textContent: "Reviewers" }),
        ...draft.reviewers.map(reviewerRow),
        totals = el("div", { className: "setting-desc" }),
        el("div", {}, [add, save, drop, cancel])
      );
      editor.hidden = false;
      renderTotals();
    }

    function select(id) {
      const found = doc.profiles.find(p => p.id === id);
      creating = false;
      draft = found ? clone(found) : null;
      renderProfileSelect();
      renderEditor();
    }

    // The receipt ledger has its own schema and never takes a profile revision.
    const families = ["codex", "gemini", "claude", "local_open"];
    for (const id of ["rpAuthor", "rpReviewer"]) {
      $(id).append(option("", "Choose"), ...families.map(name => option(name, name)));
    }
    $("rpReceipts").hidden = false;
    const hex = bytes => Array.from(bytes, b => b.toString(16).padStart(2, "0")).join("");
    async function receipt(action) {
      const output = $("rpReceipt");
      panel.inert = true;
      output.textContent = "";
      try {
        const id = $("rpReviewId").value.trim();
        if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) throw new Error("Enter a lowercase review ID.");
        const options = { headers: headers(), cache: "no-store", redirect: "error" };
        const verdict = $("rpVerdict").value;
        if (action !== "lookup" && !verdict) throw new Error("Choose a verdict.");
        let response;
        if (action === "commit") {
          const target = $("rpTarget").value.trim();
          const author = $("rpAuthor").value, reviewer = $("rpReviewer").value;
          if (!target || !author || !reviewer || author === reviewer) {
            throw new Error("Enter a target and choose two different families.");
          }
          if ($("rpNonce").value) throw new Error("Save and clear the previous code before committing.");
          const nonce = hex(crypto.getRandomValues(new Uint8Array(32)));
          const payload = JSON.stringify([id, target, author, reviewer, verdict]) + nonce;
          const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(payload));
          $("rpNonce").value = nonce;
          const body = { review_id: id, pr_or_head_sha: target, author_family: author,
            reviewer_family: reviewer, verdict_commitment_sha256: hex(new Uint8Array(hash)) };
          response = await fetch(ROOT + "/commit", { ...options, method: "POST", body: JSON.stringify(body) });
        } else if (action === "reveal") {
          const nonce = $("rpNonce").value;
          if (!nonce) throw new Error("Enter the private code from the commitment.");
          if (!confirm("Publish the verdict and private code for " + id + "?")) return;
          const body = { review_id: id, verdict, nonce };
          response = await fetch(ROOT + "/reveal", { ...options, method: "POST", body: JSON.stringify(body) });
        } else {
          response = await fetch(ROOT + "/receipts/" + encodeURIComponent(id), { ...options, method: "GET" });
        }
        const data = await response.json();
        if (!response.ok || data.receipt?.review_id !== id) {
          throw new Error(data.error?.code || "Receipt unavailable");
        }
        output.textContent = JSON.stringify(data.receipt, null, JSON_INDENT);
      } catch (error) {
        output.textContent = error.message;
      } finally {
        panel.inert = false;
      }
    }
    $("rpCommit").onclick = () => receipt("commit");
    $("rpReveal").onclick = () => receipt("reveal");
    $("rpLookup").onclick = () => receipt("lookup");

    $("rpLoad").onclick = () => request("GET", ROOT);
    $("rpEnabled").onchange = () => request("PUT", ROOT, settings({ enabled: $("rpEnabled").checked }));
    $("rpDefault").onchange = () => request("PUT", ROOT, settings({ default_profile: $("rpDefault").value }));
    $("rpProfile").onchange = () => select($("rpProfile").value);
    $("rpNew").onclick = () => {
      const base = doc.profiles.find(p => p.id === doc.default_profile) || doc.profiles[0];
      const taken = new Set(doc.profiles.map(p => p.id));
      let id = NEW_ID, n = 1;
      while (taken.has(id)) id = NEW_ID + "-" + (++n);
      draft = Object.assign(clone(base), { id, name: "Custom profile", built_in: false });
      creating = true;
      renderProfileSelect();
      renderEditor();
    };
    return { request, state: () => ({ doc, draft, creating }) };
  }

  window.fwReviewProcess = Object.freeze({ setup });
})();
