(function () {
  if (window.__fwAutoModePr4Wired) return;
  window.__fwAutoModePr4Wired = true;

  const DEFAULT_PROVIDERS = ["qwen4_local", "bonsai", "colab", "claude", "codex", "antigravity"];
  const ADHOC_MAX_CHIPS = 6;
  let cachedPolicy = null;

  function toast(msg) {
    if (typeof window.fwToast === "function") {
      window.fwToast(msg);
      return;
    }
    if (typeof window.showToast === "function") {
      try { window.showToast(msg); return; } catch (_) {}
    }
    console.info("[fw-auto-pr4]", msg);
  }

  function isProOrEngineerMode() {
    const m = (window.state && (window.state.uiMode || window.state.mode)) || localStorage.getItem("fw_ui_mode_v1") || "";
    return /engineer|complex|pro/i.test(String(m));
  }

  async function apiJson(url, opts) {
    const res = await fetch(url, Object.assign({ credentials: "same-origin" }, opts || {}));
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      const code = (data && data.error && data.error.code) || data.error || ("HTTP " + res.status);
      throw new Error(String(code));
    }
    return data;
  }

  function el(tag, attrs, children) {
    if (typeof window !== "undefined" && typeof window.fwElProps === "function") {
      return window.fwElProps(tag, attrs, children);
    }
    const node = document.createElement(tag);
    if (attrs) {
      for (const [k, v] of Object.entries(attrs)) {
        if (k === "style" && typeof v === "string") node.style.cssText = v;
        else if (k === "class") node.className = v;
        else if (k.startsWith("on") && typeof v === "function") node.addEventListener(k.slice(2), v);
        else if (v !== undefined && v !== null) node.setAttribute(k, String(v));
      }
    }
    for (const c of children || []) {
      if (typeof c === "string") node.appendChild(document.createTextNode(c));
      else if (c) node.appendChild(c);
    }
    return node;
  }

  // 1. Add Provider Opt-Out Capability Eval UI (checked ON by default; tucked in Advanced for Default/Vibe)
  function wireAddProviderEval(formId, pfx) {
    const form = document.getElementById(formId);
    if (!form || form.__fwEvalWired) return;
    form.__fwEvalWired = true;
    const details = el("details", {
      class: "fw-add-prov-eval-adv",
      style: "margin:8px 0;padding:8px 10px;border-radius:10px;background:rgba(255,255,255,0.03);border:1px solid rgba(255,255,255,0.08);"
    });
    if (isProOrEngineerMode()) details.open = true;
    const summary = el("summary", {
      style: "cursor:pointer;font-size:12px;color:var(--ink-2,#cbd5e1);user-select:none;"
    }, ["Advanced: Capability Evaluation"]);
    const cbId = pfx + "RunEvalCb";
    const cb = el("input", { type: "checkbox", id: cbId });
    cb.checked = true;
    const lbl = el("label", {
      for: cbId,
      style: "display:flex;align-items:center;gap:8px;margin-top:8px;font-size:12px;color:var(--ink-1,#e2e8f0);cursor:pointer;"
    }, [cb, "Run 3-probe capability eval on add (latency, JSON/tools, coding/reasoning) — opt-out"]);
    details.append(summary, lbl);
    const submitRow = form.querySelector('button[type="submit"]')?.parentElement;
    if (submitRow) form.insertBefore(details, submitRow);
    else form.appendChild(details);

    form.addEventListener("submit", () => {
      if (form.__fwSubmitAborted) {
        form.__fwSubmitAborted = false;
        return;
      }
      const snap = form.__fwLastSubmittedProvider || null;
      form.__fwLastSubmittedProvider = null;
      const rawName = (document.getElementById(pfx + "Name")?.value || snap?.name || "").trim();
      if (!rawName) return;
      if (window.fwDemoActive?.() || window.FW_DEMO) return;
      const slug = snap?.slug ||
        rawName.toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^[^a-z0-9]+|-+$/g, "").slice(0, 40) ||
        "custom-provider";
      const modelName = (document.getElementById(pfx + "Model")?.value || "").trim() ||
        (snap?.model || "").trim() || slug;
      const runEval = snap ? !!snap.runEval : !!cb.checked;
      apiJson("/v1/providers/eval", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider: slug, model: modelName, skip: !runEval })
      }).then((res) => {
        if (!runEval) toast("Saved " + rawName + " (capability eval skipped by opt-out)");
        else if (res && res.profile && typeof res.profile.overall_score === "number") {
          toast("Evaluated " + rawName + ": score " + Math.round(res.profile.overall_score * 100) + "%");
        }
      }).catch((err) => {
        toast("Provider eval note: " + err.message);
      });
    });
  }

  // 2. Engineer / Complex Auto Mode Policy Panel (Routing Matrix, ResourceGuards, AutoDelegateMode, PeerRole, Backlog)
  function mountAutoPolicyPanel() {
    const anchor = document.getElementById("settingsOverviewProvidersGroup");
    if (!anchor || document.getElementById("fwAutoPolicyPanel")) return;

    const panel = el("div", {
      class: "setting-group",
      id: "fwAutoPolicyPanel",
      style: "margin-top:12px;"
    });
    async function testAutoClassify() {
      const sample = window.prompt("Test Auto-Mode classifier with a prompt:", "Fix a Rust clippy warning in fw-daemon");
      if (!sample || !sample.trim()) return;
      try {
        const res = await fetch("/v1/auto/classify", {
          method: "POST", credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ prompt: sample.trim() })
        });
        const data = await res.json().catch(() => null);
        if (typeof showToast === "function") {
          const category = data?.suggested_category;
          const backend = data?.backend;
          const summary = [category && backend ? category + " (" + backend + ")" : category || backend || "ok",
            Number.isFinite(data?.confidence) ? "confidence " + data.confidence : "",
            data?.fallback_reason ? "fallback: " + data.fallback_reason : ""].filter(Boolean).join(" / ");
          showToast(res.ok ? ("Classified: " + summary) : ("Classify failed (HTTP " + res.status + ")"));
        }
      } catch (_) {
        if (typeof showToast === "function") showToast("Classify failed (daemon offline)");
      }
    }
    const headerRow = el("div", { class: "setting-row", style: "padding-bottom:4px;" }, [
      el("div", { class: "setting-group-label", style: "margin:0;" }, ["Auto Mode Policy & Routing Matrix"]),
      el("div", { style: "display:flex;gap:6px;" }, [
        el("button", { class: "mini-btn", id: "fwAutoClassifyBtn", type: "button", onclick: testAutoClassify }, ["Test Classify"]),
        el("button", { class: "mini-btn is-accent", id: "fwAutoPolicyReloadBtn", type: "button", onclick: loadAndRenderPolicy }, ["Refresh"])
      ])
    ]);
    const desc = el("div", { class: "setting-desc" }, [
      "Engineer & Complex controls: configure Auto-Delegate, Peer Roles, Resource Guards (zero hardcoded limits), and Task-Category provider routing."
    ]);
    const body = el("div", { id: "fwAutoPolicyBody", style: "display:flex;flex-direction:column;gap:10px;margin-top:8px;" }, [
      el("div", { class: "setting-desc" }, ["Loading live policy from /v1/auto/policy..."])
    ]);
    panel.append(headerRow, desc, body);
    if (typeof providerHelp === "function") headerRow.firstElementChild.append(providerHelp("Auto routing", "policy"));
    anchor.insertAdjacentElement("afterend", panel);
    loadAndRenderPolicy();
  }

  async function loadAndRenderPolicy() {
    const body = document.getElementById("fwAutoPolicyBody");
    if (!body) return;
    try {
      const data = await apiJson("/v1/auto/policy");
      cachedPolicy = data.policy || data;
      renderPolicyForm(body, cachedPolicy);
    } catch (err) {
      body.textContent = "";
      body.appendChild(el("div", { class: "setting-desc", style: "color:#f87171;" }, ["Auto policy unavailable: " + err.message]));
    }
  }

  function renderPolicyForm(container, policy) {
    container.textContent = "";
    const guards = policy.resource_guards || {
      max_ram_pct: 90,
      min_disk_free_gb: 25,
      max_open_prs_per_repo: 30,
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
          placeholder: DEFAULT_PROVIDERS.join(", "),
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
        const payload = {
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
          const saved = await apiJson("/v1/auto/policy", {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(payload)
          });
          cachedPolicy = saved.policy || saved;
          toast("Saved Auto Mode policy");
        } catch (err) {
          toast("Save failed: " + err.message);
        }
      }
    }, ["Save Auto Policy"]);

    container.append(
      topGrid,
      el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);margin-top:4px;" }, ["RESOURCE GUARDS"]),
      guardsGrid,
      el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);margin-top:4px;" }, ["TAILSCALE PEER ROLES (FULL FLEET)"]),
      peerList,
      el("div", { class: "mono", style: "font-size:10px;color:var(--ink-3);margin-top:4px;" }, ["TASK-CATEGORY ROUTING MATRIX"]),
      matrixWrap,
      el("div", { style: "display:flex;justify-content:flex-end;margin-top:4px;" }, [saveBtn])
    );
  }

  // 3. Decoupled Ad-Hoc Detached Background Thread Chips + Save to Backlog button
  function mountAdhocBar() {
    const composer = document.getElementById("composerTextarea") || document.getElementById("orchInput");
    if (!composer || document.getElementById("fwAdhocChipsBar")) return;
    const bar = el("div", {
      id: "fwAdhocChipsBar",
      style: "display:flex;flex-wrap:wrap;gap:6px;align-items:center;padding:4px 8px;"
    });
    const host = composer.closest("form") || composer.parentElement;
    if (host && host.parentElement) host.parentElement.insertBefore(bar, host);

    const pmWrap = document.getElementById("orchProjectModeWrap");
    if (pmWrap && !document.getElementById("fwSaveBacklogBtn")) {
      const backlogBtn = el("button", {
        id: "fwSaveBacklogBtn",
        type: "button",
        class: "orch-starter-chip",
        style: "justify-content:center;padding:6px 8px;font-size:11px;border-radius:8px;margin-top:2px;",
        onclick: async (ev) => {
          ev.stopPropagation();
          const text = (composer.value || "").trim();
          if (!text) { toast("Type a prompt first to save to Backlog"); return; }
          const proj = (window.__fwPromptRouting && window.__fwPromptRouting.existingProject) || "fleet-watch";
          try {
            await apiJson("/v1/backlog", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ project_id: proj, prompt: text, source: "composer_backlog" })
            });
            composer.value = "";
            toast("Saved to Backlog (" + proj + ")");
          } catch (err) {
            toast("Backlog save failed: " + err.message);
          }
        }
      }, ["Save to Backlog"]);
      pmWrap.appendChild(backlogBtn);
    }

    let chipRows = [];
    function renderAdhocChips(list) {
        const threads = list.slice(0, ADHOC_MAX_CHIPS);
        const fields = ["id", "status", "prompt_preview", "reply", "error", "model", "provider"];
        if (bar.childElementCount === threads.length && threads.length === chipRows.length && threads.every((t, i) =>
          fields.every(key => t[key] === chipRows[i][key]))) return;
        chipRows = threads;
        bar.textContent = "";
        threads.forEach((t) => {
          const dotColor = t.status === "running" ? "#38bdf8" : (t.status === "completed" ? "#34d399" : "#f87171");
          const chip = el("div", {
            class: "orch-starter-chip",
            style: "display:inline-flex;align-items:center;gap:6px;padding:4px 8px;font-size:11px;border-radius:999px;max-width:260px;"
          }, [
            el("span", { style: "width:7px;height:7px;border-radius:50%;background:" + dotColor + ";flex-shrink:0;" }),
            el("span", { style: "overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" }, [
              "Ad-Hoc: " + (t.prompt_preview || t.id)
            ])
          ]);
          chip.title = t.reply || t.error || ("Status: " + t.status);
          chip.style.cursor = "pointer";
          chip.addEventListener("click", () => {
            if (typeof window.__fwLoadChatThread === "function") {
              window.__fwLoadChatThread(t.id);
              return;
            }
            const detail = t.reply || t.error || ("Ad-Hoc thread " + t.id + " is " + t.status + ".");
            if (typeof window.__fwOrchAddEntry === "function") {
              window.__fwOrchAddEntry("assistant", "Ad-Hoc · " + (t.model || t.provider || t.status), detail);
            } else {
              toast(detail.slice(0, 140));
            }
          });
          if (t.status !== "running") {
            chip.appendChild(el("button", {
              type: "button",
              style: "background:none;border:none;color:inherit;cursor:pointer;padding:0 2px;font-size:12px;",
              onclick: async (e) => {
                e.stopPropagation();
                try {
                  await apiJson("/v1/adhoc/" + encodeURIComponent(t.id), { method: "DELETE" });
                  window.__fwRefreshAdhoc?.();
                } catch (_) {}
              }
            }, ["×"]));
          }
          bar.appendChild(chip);
        });
    }
    window.__fwRenderAdhocChips = renderAdhocChips;
    renderAdhocChips(window.__fwAllAdhocThreads || []);
  }

  function init() {
    wireAddProviderEval("addProviderForm", "addProv");
    wireAddProviderEval("settingsAddProviderForm", "settingsAddProv");
    mountAutoPolicyPanel();
    mountAdhocBar();
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
