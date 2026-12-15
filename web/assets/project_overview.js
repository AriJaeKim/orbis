// Keep the Overview composer and the default orchestrator selector in sync.
const mountProjectOverview = (project, pcListeners) => {
  "use strict";
  const { isOn, set: setProjectCreate, defaultTarget,
    getDefaultOrchestrator, setDefaultOrchestrator: setDefaultOrch } = project;
  // Restyle Overview prompter (#promptComposer) to match Full Chat's single-line T3 dark pill + 1-pill Tools popover
  const ovComp = document.getElementById("promptComposer");
  const ovTa = document.getElementById("composerTextarea");
  const ovAttach = document.getElementById("composerAttachBtn");
  const ovVoice = document.getElementById("composerVoiceBtn");
  const ovTargetWrap = document.getElementById("composerTargetWrap");
  const ovSend = document.getElementById("composerSendBtn");
  const ovSuggest = document.getElementById("composerSuggestBtn");
  const ovClarify = document.getElementById("composerClarifyToggle");
  const ovDelegateWrap = document.getElementById("composerDelegateWrap");
  if (ovComp && ovTa && ovSend && !ovComp.__fwT3PillWired) {
    ovComp.__fwT3PillWired = true;
    ovComp.classList.add("fw-t3-pill-composer");
    ovTa.rows = 1;
    // keep original goal placeholder
    ovSend.textContent = "↑";
    ovSend.setAttribute("aria-label", "Send prompt");

    const pillBar = document.createElement("div");
    pillBar.className = "fw-ov-pill-bar";

    const ovToolsMenu = document.createElement("div");
    ovToolsMenu.id = "composerToolsMenu";
    ovToolsMenu.className = "fw-ov-tools-menu";
    ovToolsMenu.hidden = true;
    if (ovSuggest) ovToolsMenu.appendChild(ovSuggest);
    if (ovClarify) ovToolsMenu.appendChild(ovClarify);
    if (ovDelegateWrap) ovToolsMenu.appendChild(ovDelegateWrap);
    const ovPc = document.getElementById("composerProjectCreate");
    if (ovPc) { ovPc.hidden = true; ovToolsMenu.appendChild(ovPc); }

    const ovToolsBtn = document.createElement("button");
    ovToolsBtn.type = "button";
    ovToolsBtn.id = "composerToolsPillBtn";
    ovToolsBtn.className = "orch-tools-pill";
    ovToolsBtn.setAttribute("aria-haspopup", "menu");
    ovToolsBtn.setAttribute("aria-expanded", "false");
    ovToolsBtn.setAttribute("aria-controls", "composerToolsMenu");
    ovToolsBtn.title = "Prompt tools (Project, Ad-Hoc, Clarify, Auto Delegate, Suggest)";
    ovToolsBtn.innerHTML =
      '<svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">' +
      '<path d="M2.5 4h11M2.5 8h11M2.5 12h11" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>' +
      '<circle cx="5.5" cy="4" r="1.5" fill="var(--bg-card, #16101e)" stroke="currentColor" stroke-width="1.3"/>' +
      '<circle cx="10.5" cy="8" r="1.5" fill="var(--bg-card, #16101e)" stroke="currentColor" stroke-width="1.3"/>' +
      '<circle cx="6.5" cy="12" r="1.5" fill="var(--bg-card, #16101e)" stroke="currentColor" stroke-width="1.3"/>' +
      '</svg>';

    const chips = document.getElementById("composerChips");
    if (chips) pillBar.appendChild(chips);
    if (ovAttach) pillBar.appendChild(ovAttach);
    pillBar.appendChild(ovToolsBtn);
    const spacer = document.createElement("span");
    spacer.style.cssText = "flex:1 1 auto;min-width:4px;";
    pillBar.appendChild(spacer);
    pillBar.appendChild(ovTa);
    if (ovTargetWrap) pillBar.appendChild(ovTargetWrap);
    if (ovVoice) pillBar.appendChild(ovVoice);
    pillBar.appendChild(ovSend);
    pillBar.appendChild(ovToolsMenu);

    const inputWrap = ovComp.querySelector(".composer-input-wrap");
    if (inputWrap) inputWrap.after(pillBar);
    else ovComp.appendChild(pillBar);

    const positionOvToolsMenu = () => {
      const rect = pillBar.getBoundingClientRect();
      const topBarReserve = 72;
      const bottomNavReserve = 88;
      const spaceAbove = Math.max(0, rect.top - topBarReserve);
      const spaceBelow = Math.max(0, window.innerHeight - rect.bottom - bottomNavReserve);
      const openUp = spaceBelow < 180 && spaceAbove > spaceBelow;
      ovToolsMenu.classList.toggle("open-up", openUp);
      const avail = openUp ? spaceAbove : spaceBelow;
      ovToolsMenu.style.maxHeight = Math.max(140, Math.min(420, Math.floor(avail))) + "px";
    };
    const setOvToolsOpen = (open) => {
      ovToolsMenu.hidden = !open;
      ovToolsMenu.setAttribute("data-menu-open", open ? "true" : "false");
      ovToolsBtn.setAttribute("aria-expanded", String(open));
      ovComp.classList.toggle("has-open-menu", !!open);
      if (open) positionOvToolsMenu();
      const cOn = ovClarify?.getAttribute("aria-checked") === "true";
      ovToolsBtn.classList.toggle("has-active", !!cOn);
    };
    window.addEventListener("resize", () => {
      if (!ovToolsMenu.hidden) positionOvToolsMenu();
    }, { passive: true });
    ovToolsBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      setOvToolsOpen(ovToolsMenu.hidden);
    });
    document.addEventListener("click", (ev) => {
      if (!ovToolsMenu.hidden && !ovToolsMenu.contains(ev.target) && ev.target !== ovToolsBtn && !ovToolsBtn.contains(ev.target)) {
        setOvToolsOpen(false);
      }
    });
  }

  // Also mount matching toggle in Overview composer right next to Clarify
  const compClarifyWrap = document.getElementById("compClarifyDepthWrap") || document.getElementById("composerClarifyToggle");
  if (compClarifyWrap && !document.getElementById("composerProjectCreate")) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.id = "composerProjectCreate";
    btn.className = "clarify-pill";
    btn.setAttribute("role", "switch");
    btn.style.marginLeft = "6px";
    const sync = (on) => {
      btn.classList.toggle("is-on", on);
      btn.setAttribute("aria-checked", String(on));
      btn.textContent = "Project Create: " + (on ? "ON" : "OFF");
    };
    btn.addEventListener("click", () => setProjectCreate(!isOn()));
    pcListeners.push(sync);
    sync(isOn());
    compClarifyWrap.after(btn);
  }

  // 2. Mount "Default Project Orchestrator" selector in Settings -> General
  const genPage = document.getElementById("settingsPageGeneral");
  if (genPage && !document.getElementById("fwDefaultProjOrchCard")) {
    const card = document.createElement("div");
    card.className = "setting-group";
    card.id = "fwDefaultProjOrchCard";
    const title = document.createElement("div");
    title.className = "setting-title";
    title.textContent = "Default Project Orchestrator";
    const desc = document.createElement("div");
    desc.className = "setting-desc";
    desc.textContent = "Provider/model assigned to newly created projects (defaults to the provider/model used in your prompt).";
    const sel = document.createElement("button");
    sel.type = "button";
    sel.id = "fwDefaultProjOrchSelect";
    sel.className = "mini-btn";
    const updateDefault = () => {
      sel.textContent = getDefaultOrchestrator() === "prompt_default" ? "Match prompt" : window.FW_PROJECTS_API.targetLabel(defaultTarget());
      const manual = document.getElementById("fwNewProjOrch");
      window.dispatchEvent(new Event("fw:project-default"));
      if (manual) manual.textContent = "Orchestrator · " + sel.textContent;
    };
    sel.addEventListener("click", () => window.fwPickProjectModel(defaultTarget(), target => {
      setDefaultOrch(JSON.stringify(target));
      updateDefault();
    }));
    const reset = document.createElement("button");
    reset.type = "button";
    reset.className = "mini-btn";
    reset.textContent = "Use prompt settings";
    reset.onclick = () => { setDefaultOrch("prompt_default"); updateDefault(); };
    updateDefault();
    // Mount "Thinking & Working Animation" & "Surface Transparency" as crash-free segmented buttons in Settings -> Appearance
    const appPage = document.getElementById("settingsPageAppearance") || genPage;
    if (!document.getElementById("fwThinkingAnimCard")) {
      const aCard = document.createElement("div");
      aCard.className = "setting-group";
      aCard.id = "fwThinkingAnimCard";
      const aTitle = document.createElement("div");
      aTitle.className = "setting-title";
      aTitle.textContent = "Thinking & Working Animation";
      const aDesc = document.createElement("div");
      aDesc.className = "setting-desc";
      aDesc.innerHTML = '<span class="fw-gem-dot is-working" aria-hidden="true"></span> Working ? live preview';
      const aSeg = document.createElement("div");
      aSeg.className = "segmented is-full";
      aSeg.id = "fwThinkingAnimSeg";
      aSeg.setAttribute("role", "group");
      aSeg.setAttribute("aria-label", "Thinking and working animation");
      aSeg.style.marginTop = "8px";
      const ANIMATION_KEY = "fw_thinking_anim_v1";
      const animOpts = [
        ["orbital", "Orbit Pulse"],
        ["trace", "Trace Shimmer"],
        ["pulse", "Constellation Dots"],
        ["bar", "Pulse Bar"],
        ["static", "Minimal / Static"]
      ];
      const storedAnim = localStorage.getItem(ANIMATION_KEY);
      const curAnim = animOpts.some(([id]) => id === storedAnim) ? storedAnim : "orbital";
      document.documentElement.dataset.fwThinking = curAnim;
      const syncAnimBtns = (val) => {
        aSeg.querySelectorAll("button[data-anim]").forEach((b) => {
          const on = b.getAttribute("data-anim") === val;
          b.classList.toggle("is-active", on);
          b.setAttribute("aria-pressed", String(on));
        });
      };
      animOpts.forEach(([v, l]) => {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "seg-btn" + (curAnim === v ? " is-active" : "");
        b.setAttribute("data-anim", v);
        b.setAttribute("aria-pressed", String(curAnim === v));
        b.textContent = l;
        b.addEventListener("click", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          try { localStorage.setItem(ANIMATION_KEY, v); } catch (_) {}
          document.documentElement.dataset.fwThinking = v;
          syncAnimBtns(v);
          if (typeof window.showToast === "function") window.showToast("Thinking animation: " + l);
        });
        aSeg.appendChild(b);
      });
      aCard.append(aTitle, aDesc, aSeg);
      appPage.appendChild(aCard);
    }
    const surfaceDefaults = {
      standard: [100, 0], transparent: [86, 16], liquid: [76, 24], ultra_clear: [68, 10], paper: [98, 0]
    };
    const surfKey = "fw_surface_style_v1";
    const applySurface = (v) => {
      if (!v || v === "standard") delete document.documentElement.dataset.fwSurface;
      else document.documentElement.dataset.fwSurface = v;
    };
    const storedSurface = localStorage.getItem(surfKey);
    const curSurf = Object.hasOwn(surfaceDefaults, storedSurface) ? storedSurface : "ultra_clear";
    applySurface(curSurf);
    if (!document.getElementById("fwSurfaceStyleCard")) {
      const sCard = document.createElement("div");
      sCard.className = "setting-group";
      sCard.id = "fwSurfaceStyleCard";
      const sTitle = document.createElement("div");
      sTitle.className = "setting-title";
      sTitle.textContent = "Surface Transparency";
      const sDesc = document.createElement("div");
      sDesc.className = "setting-desc";
      sDesc.textContent = "Apply translucent frosted-glass styling across cards, panels, dialogs, and Full Chat.";
      const sSeg = document.createElement("div");
      sSeg.className = "segmented is-full";
      sSeg.id = "fwSurfaceStyleSeg";
      sSeg.setAttribute("role", "group");
      sSeg.setAttribute("aria-label", "Surface transparency");
      sSeg.style.marginTop = "8px";
      const surfOpts = [
        ["standard", "Solid / Matte"],
        ["liquid", "Liquid Glass"],
        ["paper", "Alabaster Paper"],
        ["transparent", "Frosted Glass"],
        ["ultra_clear", "Ultra Clear"]
      ];
      const syncSurfBtns = (val) => {
        sSeg.querySelectorAll("button[data-surf]").forEach((b) => {
          const on = b.getAttribute("data-surf") === val;
          b.classList.toggle("is-active", on);
          b.setAttribute("aria-pressed", String(on));
        });
      };
      surfOpts.forEach(([v, l]) => {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "seg-btn" + (curSurf === v ? " is-active" : "");
        b.setAttribute("data-surf", v);
        b.setAttribute("aria-pressed", String(curSurf === v));
        b.textContent = l;
        b.addEventListener("click", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          try { localStorage.setItem(surfKey, v); } catch (_) {}
          applySurface(v);
          tune(v);
          syncSurfBtns(v);
          if (typeof window.showToast === "function") window.showToast("Surface style: " + l);
        });
        sSeg.appendChild(b);
      });
      const fine = document.createElement("div");
      fine.className = "studio-row";
      fine.innerHTML = '<label>Card opacity <input type="range" min="65" max="100"><output></output></label>' +
        '<label>Card blur <input type="range" min="0" max="32"><output></output></label>';
      const tune = (style) => {
        const defaults = surfaceDefaults[style];
        const root = document.documentElement;
        // Preserve existing surfaces until explicitly customized.
        root.toggleAttribute("data-studio-surface", style === "paper" || style === "liquid");
        fine.querySelectorAll("input").forEach((input, i) => {
          const prop = i ? "--studio-blur" : "--studio-opacity";
          const key = surfKey + "." + style + "." + prop;
          const stored = localStorage.getItem(key);
          if (stored !== null) root.setAttribute("data-studio-surface", "");
          input.value = stored ?? defaults[i];
          const paint = () => {
            const value = input.value + (i ? "px" : "%");
            input.nextElementSibling.textContent = value;
            document.documentElement.style.setProperty(prop, value);
          };
          input.oninput = () => {
            paint();
            root.setAttribute("data-studio-surface", "");
            try { localStorage.setItem(key, input.value); } catch (_) {}
          };
          paint();
        });
      };
      tune(curSurf);
      sCard.append(sTitle, sDesc, sSeg, fine);
      appPage.appendChild(sCard);
    }
    card.append(title, desc, sel, reset);
    genPage.insertBefore(card, genPage.querySelector(":scope > #fwPhoneSettingsGroup"));
  }

};
