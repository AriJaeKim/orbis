      pillsRow.style.cssText = "display:flex;flex-wrap:wrap;gap:6px;";
      if (activeProjects.length) {
        activeProjects.forEach((p) => {
          const tag = document.createElement("span");
          tag.className = "tag accent mono";
          tag.textContent = p.name + " · " + p.count;
          pillsRow.appendChild(tag);
        });
      } else {
        const none = document.createElement("span");
        none.className = "tag mono";
        none.textContent = !projectList.value ? "Projects unavailable." : !projects.length ? "Create a project to start work."
          : !Array.isArray(data?.threads) ? "Activity unavailable." : "No running project tasks in recent threads.";
        pillsRow.appendChild(none);
      }
      projCard.appendChild(pillsRow);

      const launchRow = document.createElement("div");
      launchRow.style.cssText = "display:flex;gap:6px;flex-wrap:wrap;margin-top:6px;align-items:center;";
      const projSel = document.createElement("select");
      projSel.className = "tool-select";
      projSel.style.cssText = "min-height:32px;height:32px;flex:0 1 150px;";
      projSel.setAttribute("aria-label", "Project to start work on");
      projects.forEach((p) => {
        const o = document.createElement("option");
        o.value = p.id;
        o.textContent = p.name;
        projSel.appendChild(o);
      });
      if (activeProjects.length) projSel.value = activeProjects[0].id;

      const taskInp = document.createElement("input");
      taskInp.type = "text";
      taskInp.className = "fw-proj-input";
      taskInp.style.cssText = "flex:1 1 160px;min-height:32px;padding:4px 10px;border-radius:10px;border:1px solid var(--line-strong);background:var(--bg-raised);color:var(--ink);font-size:12.5px;";
      taskInp.placeholder = "Task or leave blank to pick next…";
      taskInp.setAttribute("aria-label", "Task to start on " + (displayName || pid));

      const startBtn = document.createElement("button");
      startBtn.type = "button";
      startBtn.className = "mini-btn is-accent";
      startBtn.style.cssText = "min-height:32px;padding:0 12px;";
      startBtn.textContent = "Start Work →";
      startBtn.addEventListener("click", async () => {
        const project = projects.find(p => p.id === projSel.value);
        if (!project || startBtn.disabled) return;
        const prompt = taskInp.value.trim() || "Pick up the highest-priority open task on " + project.name + " and report status.";
        startBtn.disabled = true;
        try {
          const target = { provider: pid, model: "Auto", effort: "Auto" };
          const result = await window.fwSubmitProjectPrompt({ ...project, target }, prompt);
          if (!result?.ok) throw new Error();
          if (request === providerSheetRequest) puDlg.close();
          window.showToast?.("Work submitted to " + project.name);
        } catch (_) {
          window.showToast?.("Work unconfirmed. Check the project thread before retrying.");
        } finally { startBtn.disabled = false; }
      });

      if (projects.length) launchRow.append(projSel, taskInp, startBtn);
      projCard.appendChild(launchRow);
      puBody.appendChild(projCard);

      function openActivityThread(id) {
        puDlg.close();
        openInspectorOverOrch(id);
      }
      const runLbl = document.createElement("div");
      runLbl.className = "fw-ti-section-label";
      runLbl.textContent = Array.isArray(data?.threads) ? "Running in recent threads (" + running.length + ")" : "Activity unavailable";
      puBody.appendChild(runLbl);

      if (!running.length) {
        const idle = document.createElement("div");
        idle.className = "live-empty-note";
        idle.textContent = Array.isArray(data?.threads) ? "No running tasks in recent threads." : "Could not load recent threads.";
        puBody.appendChild(idle);
      } else {
        running.forEach((m) => {
          puBody.appendChild(renderSubNode(m, 3, openActivityThread));
        });
      }

      if (recent.length) {
        const recLbl = document.createElement("div");
        recLbl.className = "fw-ti-section-label";
        recLbl.textContent = "Recent threads (" + recent.length + ")";
        puBody.appendChild(recLbl);
        recent.forEach((m) => {
          puBody.appendChild(renderSubNode(m, 3, openActivityThread));
        });
      }
    } catch (_) {
      puBody.replaceChildren();
      const err = document.createElement("div");
      err.className = "live-empty-note";
      err.textContent = "Could not load live provider tasks.";
      puBody.appendChild(err);
    }
  }

  function findProviderCard(target) {
    if (!target || typeof target.closest !== "function") return null;
    if (target.closest("select, option, button, input, a")) return null;
    return target.closest("[data-provider-card], .overview-prov-card, .quota-card");
  }
  function extractProviderFromCard(card) {
    if (!card) return null;
    let pid = card.getAttribute("data-provider-card") || card.getAttribute("data-overview-provider");
    if (!pid) {
      const sel = card.querySelector("[data-overview-pace-provider], [data-pace-provider]");
      pid = sel ? (sel.getAttribute("data-overview-pace-provider") || sel.getAttribute("data-pace-provider")) : "";
    }
    const nameEl = card.querySelector(".overview-prov-name, .quota-provider-name, .simple-quota-name");
    const name = nameEl ? nameEl.textContent.trim() : pid;
    return pid ? { pid, name } : null;
  }
  // Long-press (or ContextMenu / Shift+F10) opens the usage sheet; the swallowed release click keeps the backdrop from closing it.
  window.__fwProviderCardHold = window.__fwCreatePressHold({
    root: document,
    holdMs: 450,
    slopPx: 10,
    find: (target) => (extractProviderFromCard(findProviderCard(target)) ? findProviderCard(target) : null),
    findKey: (target) => {
      const card = target && typeof target.closest === "function"
        ? target.closest("[data-provider-card], .overview-prov-card, .quota-card")
        : null;
      return extractProviderFromCard(card) ? card : null;
    },
    onHold: (card) => {
      const info = extractProviderFromCard(card);
      if (info) openProviderUsageSheet(info.pid, info.name);
    },
  });
})();
