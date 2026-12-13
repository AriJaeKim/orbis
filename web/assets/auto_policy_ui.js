window.renderAutoPolicyForm = function (container, policy, limits, el, apiJson, toast, defaultProviders) {
    container.textContent = "";
    const options = policy.review_options;
    const families = new Set(options.model_families);
    const review = el("form", { class: "setting-group", onsubmit: event => {
      event.preventDefault();
      add.click();
    }});
    const familyGroup = el("fieldset", { style: "display:flex;flex-wrap:wrap;gap:10px;" },
      [el("legend", {}, ["Model Families"])]);
    const chips = el("span", { style: "display:flex;gap:6px;flex-wrap:wrap;" });
    const custom = el("input", { class: "settings-input", maxlength: limits.max_length,
      "aria-label": "Custom model family", placeholder: "e.g. local-v2" });
    function refresh() {
      chips.replaceChildren();
      for (const name of families) {
        if (limits.presets.includes(name)) continue;
        chips.append(el("button", { type: "button", class: "mini-btn", "aria-label": "Remove " + name,
          onclick: () => { families.delete(name); refresh(); } }, [name + " ?"]));
      }
      custom.setCustomValidity(families.size < limits.min_families || families.size > limits.max_families
        ? "Select " + limits.min_families + " to " + limits.max_families + " families."
        : custom.value.trim() ? "Add or clear the custom family before saving." : "");
    }
    const presetBoxes = new Map();
    for (const name of limits.presets) {
      const box = el("input", { type: "checkbox", onchange: () => {
        if (box.checked) families.add(name);
        else families.delete(name);
        refresh();
      }});
      presetBoxes.set(name, box);
      box.checked = families.has(name);
      familyGroup.append(el("label", {}, [box, " " + name]));
    }
    const add = el("button", { class: "mini-btn", type: "button", onclick: () => {
      const name = custom.value.trim().toLowerCase();
      if (!/^[a-z0-9][a-z0-9._-]*$/.test(name) || families.has(name) || families.size >= limits.max_families) {
        custom.setCustomValidity("Use a new family starting with a letter or digit, using letters, digits, dots, underscores or hyphens. Maximum " + limits.max_families + " families.");
        custom.reportValidity();
        return;
      }
      families.add(name);
      const preset = presetBoxes.get(name);
      if (preset) preset.checked = true;
      custom.value = "";
      refresh();
      custom.focus();
    }}, ["Add family"]);
    custom.addEventListener("input", refresh);
    custom.addEventListener("keydown", event => {
      if (event.key === "Enter") { event.preventDefault(); add.click(); }
    });
    familyGroup.append(chips, custom, add);
    review.append(el("strong", {}, ["Review Options"]), familyGroup);
    refresh();
    function numberField(label, value, [min, max]) {
      const input = el("input", { type: "number", class: "settings-input", required: "", min, max, value });
      review.append(el("label", { class: "setting-row" }, [label, input]));
      return input;
    }
    const count = numberField("Number of Reviewers", options.reviewer_count, limits.reviewers);
    const rounds = numberField("Max Review Rounds", options.max_review_rounds, limits.rounds);
    const guards = policy.resource_guards || {
      max_ram_pct: 90,
      min_disk_free_gb: 25,
      max_open_prs_per_repo: 10,
      max_concurrent_local_requests: 1
    };

    // Auto-Delegate Mode + Toggles
    const delSel = el("select", { class: "tool-select", id: "fwApDelegateMode", style: "width:160px;" }, [
      el("option", { value: "off" }, ["Off (Single Agent)"]),
      el("option", { value: "smart" }, ["Smart (Local + Cloud)"]),
      el("option", { value: "full_fleet" }, ["Full Fleet (Tailscale)"])
    ]);
    delSel.value = policy.auto_delegate_mode || "smart";

    const evalCb = el("input", { type: "checkbox", id: "fwApEvalOnAdd" });
    evalCb.checked = policy.eval_on_add_provider !== false;
    const adjCb = el("input", { type: "checkbox", id: "fwApAutoAdjust" });
    adjCb.checked = policy.auto_adjust_capabilities !== false;
    const backlogCb = el("input", { type: "checkbox", id: "fwApAutoBacklog" });
    backlogCb.checked = policy.auto_route_to_backlog === true;

    const topGrid = el("div", { style: "display:grid;grid-template-columns:repeat(auto-fit,minmax(170px,1fr));gap:8px;" }, [
      el("div", {}, [
        el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);margin-bottom:4px;" }, ["AUTO-DELEGATE MODE"]),
        delSel
      ]),
      el("label", { style: "display:flex;align-items:center;gap:6px;font-size:12px;cursor:pointer;" }, [evalCb, "Eval on Add Provider"]),
      el("label", { style: "display:flex;align-items:center;gap:6px;font-size:12px;cursor:pointer;" }, [adjCb, "Auto-Adjust Capabilities"]),
      el("label", { style: "display:flex;align-items:center;gap:6px;font-size:12px;cursor:pointer;" }, [backlogCb, "Auto-Route to Backlog"])
    ]);

    // Resource Guards
    function numField(id, label, val, min, max, step) {
      const inp = el("input", {
        class: "settings-input mono",
        id,
        type: "number",
        min: String(min),
        max: String(max),
        step: String(step || 1),
        value: String(val)
      });
      return el("div", {}, [
        el("label", { for: id, class: "mono", style: "display:block;font-size:10px;color:var(--ink-3);margin-bottom:3px;" }, [label]),
        inp
      ]);
    }
    const guardsGrid = el("div", {
      style: "display:grid;grid-template-columns:repeat(auto-fit,minmax(130px,1fr));gap:8px;padding:8px;border-radius:10px;background:rgba(255,255,255,0.025);border:1px solid rgba(255,255,255,0.08);"
    }, [
      numField("fwApMaxRam", "MAX RAM (%)", guards.max_ram_pct, 10, 100, 1),
      numField("fwApMinDisk", "MIN DISK FREE (GiB)", guards.min_disk_free_gb, 0, 10000, 1),
      numField("fwApMaxPrs", "MAX OPEN PRS / REPO", guards.max_open_prs_per_repo, 1, 500, 1),
      numField("fwApMaxLocal", "MAX CONCURRENT LOCAL", guards.max_concurrent_local_requests, 1, 32, 1)
    ]);

    // Peer Roles (Full Fleet)
    const peerRoles = Object.assign({}, policy.peer_roles || {});
    const peerList = el("div", { id: "fwApPeerRoles", style: "display:flex;flex-direction:column;gap:6px;" });
    function renderPeers() {
      peerList.textContent = "";
      const entries = Object.entries(peerRoles);
      if (entries.length === 0) {
        peerList.appendChild(el("div", { class: "setting-desc" }, ["No peer role overrides yet (all peers default to Test/Gate Only)."]));
      }
      entries.forEach(([peerId, role]) => {
        const sel = el("select", { class: "tool-select", style: "width:150px;" }, [
          el("option", { value: "test_gate_only" }, ["Test/Gate Only"]),
          el("option", { value: "full_worker" }, ["Full Worker"])
        ]);
        sel.value = role;
        sel.addEventListener("change", () => { peerRoles[peerId] = sel.value; });
        const rm = el("button", { class: "mini-btn", type: "button", onclick: () => { delete peerRoles[peerId]; renderPeers(); } }, ["Remove"]);
        peerList.appendChild(el("div", { style: "display:flex;align-items:center;gap:8px;justify-content:space-between;" }, [
          el("span", { class: "mono", style: "font-size:12px;" }, [peerId]),
          el("div", { style: "display:flex;gap:6px;align-items:center;" }, [sel, rm])
        ]));
      });
      const addPeerInp = el("input", { class: "settings-input mono", placeholder: "peer hostname (e.g. mac-mini)", style: "flex:1;" });
      const addPeerBtn = el("button", {
        class: "mini-btn",
        type: "button",
        onclick: () => {
          const id = addPeerInp.value.trim().toLowerCase().replace(/[^a-z0-9._-]+/g, "");
          if (!id) return;
          peerRoles[id] = "test_gate_only";
          renderPeers();
        }
      }, ["+ Add Peer Role"]);
      peerList.appendChild(el("div", { style: "display:flex;gap:6px;margin-top:4px;" }, [addPeerInp, addPeerBtn]));
    }
    renderPeers();

    // Task-Category Routing Matrix (editable + custom-creatable)
    const categories = (policy.categories || []).map((c) => Object.assign({}, c, { allowed_providers: (c.allowed_providers || []).slice() }));
    const matrixWrap = el("div", { id: "fwApMatrix", style: "display:flex;flex-direction:column;gap:6px;" });
    function renderMatrix() {
      matrixWrap.textContent = "";
      categories.forEach((cat, idx) => {
        const provInput = el("input", {
          class: "settings-input mono",
          value: cat.allowed_providers.join(", "),
          placeholder: defaultProviders.join(", "),
          style: "flex:1;font-size:11px;"
        });
        provInput.addEventListener("change", () => {
          cat.allowed_providers = provInput.value.split(",").map((s) => s.trim().toLowerCase()).filter(Boolean);
        });
        const rowChildren = [
          el("div", { style: "min-width:140px;" }, [
            el("div", { style: "font-size:12px;font-weight:600;" }, [cat.label]),
            el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);" }, [cat.id])
          ]),
          provInput
        ];
        if (cat.custom) {
          rowChildren.push(el("button", {
            class: "mini-btn",
            type: "button",
            onclick: () => { categories.splice(idx, 1); renderMatrix(); }
          }, ["×"]));
        }
        matrixWrap.appendChild(el("div", {
          style: "display:flex;align-items:center;gap:8px;padding:6px 8px;border-radius:8px;background:rgba(255,255,255,0.02);border:1px solid rgba(255,255,255,0.06);"
        }, rowChildren));
      });
      const newLabel = el("input", { class: "settings-input", placeholder: "Custom category name", style: "flex:1;" });
      const newProvs = el("input", { class: "settings-input mono", placeholder: "Allowed providers (e.g. qwen4_local, claude)", style: "flex:1;" });
      const addCatBtn = el("button", {
        class: "mini-btn is-accent",
        type: "button",
        onclick: () => {
          const label = newLabel.value.trim();
          if (!label) return;
          const id = label.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "").slice(0, 48);
          const allowed = newProvs.value.split(",").map((s) => s.trim().toLowerCase()).filter(Boolean);
          if (!id || allowed.length === 0) { toast("Provide a category label and at least one provider"); return; }
          categories.push({ id, label, allowed_providers: allowed, custom: true });
          renderMatrix();
        }
      }, ["+ Add Custom Category"]);
      matrixWrap.appendChild(el("div", { style: "display:flex;gap:6px;flex-wrap:wrap;margin-top:4px;" }, [newLabel, newProvs, addCatBtn]));
    }
    renderMatrix();

    const saveBtn = el("button", {
      class: "keycap-btn is-accent",
      type: "button",
      onclick: async () => {
        if (!review.reportValidity()) return;
        const payload = {
          review_options: { model_families: [...families], reviewer_count: count.valueAsNumber, max_review_rounds: rounds.valueAsNumber },
          schema_version: policy.schema_version || 1,
          high_risk_rules: policy.high_risk_rules || [],
          categories,
          resource_guards: {
            max_ram_pct: Number(document.getElementById("fwApMaxRam").value),
            min_disk_free_gb: Number(document.getElementById("fwApMinDisk").value),
            max_open_prs_per_repo: parseInt(document.getElementById("fwApMaxPrs").value, 10),
            max_concurrent_local_requests: parseInt(document.getElementById("fwApMaxLocal").value, 10)
          },
          eval_on_add_provider: !!evalCb.checked,
          auto_adjust_capabilities: !!adjCb.checked,
          auto_delegate_mode: delSel.value,
          peer_roles: peerRoles,
          auto_route_to_backlog: !!backlogCb.checked
        };
        try {
          const saved = await apiJson("/v1/auto-policy", {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(payload)
          });
          if (!saved.policy?.review_options) throw new Error("Daemon did not confirm review options");
          toast("Saved Auto Mode policy");
        } catch (err) {
          toast("Save failed: " + err.message);
        }
      }
    }, ["Save Auto Policy"]);

    container.append(
      topGrid, review,
      el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);margin-top:4px;" }, ["RESOURCE GUARDS"]),
      guardsGrid,
      el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);margin-top:4px;" }, ["TAILSCALE PEER ROLES (FULL FLEET)"]),
      peerList,
      el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);margin-top:4px;" }, ["TASK-CATEGORY ROUTING MATRIX"]),
      matrixWrap,
      el("div", { style: "display:flex;justify-content:flex-end;margin-top:4px;" }, [saveBtn])
    );
  };
