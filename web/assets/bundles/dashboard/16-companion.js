  function renderCompanionWidget() {
    const card = $("companionCard");
    const enabled = !!state.companionEnabled;
    if (card) {
      card.classList.toggle("is-hidden", !enabled);
    }
    if ($("settingsCompanionToggle")) {
      $("settingsCompanionToggle").setAttribute("aria-checked", String(enabled));
    }
    const nudge = $("sakuraCompanionNudge");
    if (nudge) {
      nudge.classList.toggle("is-visible", state.themeId === "sakura-anime" && !enabled);
    }
    document.querySelectorAll("[data-companion-avatar]").forEach((btn) => {
      const isAct = btn.getAttribute("data-companion-avatar") === state.companionAvatar;
      btn.classList.toggle("is-active", isAct);
      btn.setAttribute("aria-pressed", String(isAct));
    });
    const customUrl = readCustomCompanionAvatarUrl();
    if ($("settingsClearCompanionAvatarBtn")) {
      $("settingsClearCompanionAvatarBtn").style.display = customUrl ? "inline-flex" : "none";
    }
    if ($("settingsCompanionAvatarFileStatus")) {
      $("settingsCompanionAvatarFileStatus").textContent = customUrl
        ? "Custom local avatar active (browser-only)"
        : "Optional local custom avatar (≤ 512 KiB)";
    }
    if ($("settingsCompanionNameInput") && document.activeElement !== $("settingsCompanionNameInput")) {
      $("settingsCompanionNameInput").value = state.companionName || "Mika";
    }
    if ($("settingsCompanionPersonaInput") && document.activeElement !== $("settingsCompanionPersonaInput")) {
      $("settingsCompanionPersonaInput").value = state.companionPersona || "";
    }

    const moodInfo = computeCompanionMood(liveData);
    const cname = state.companionName || "Mika";
    if ($("companionHeaderName")) $("companionHeaderName").textContent = cname;
    if ($("companionMoodLed")) $("companionMoodLed").className = "led " + moodInfo.ledClass;
    if ($("companionMoodBadge")) {
      $("companionMoodBadge").textContent = moodInfo.badge;
      $("companionMoodBadge").className = "tag mono " + moodInfo.tagClass;
    }
    if ($("companionMoodLine")) $("companionMoodLine").textContent = moodInfo.line;
    if ($("companionMinSummary")) $("companionMinSummary").textContent = moodInfo.badge + " · " + moodInfo.line;
    if ($("companionPersonaLine")) {
      $("companionPersonaLine").textContent = state.companionPersona || "Calm co-pilot · cheers wins, flags quota holds";
    }
    const frame = $("companionAvatarFrame");
    if (frame) {
      if (state.companionAvatar === "custom" && customUrl) {
        frame.innerHTML = '<img src="' + escapeHtml(customUrl) + '" alt="' + escapeHtml(cname) + ' avatar">';
      } else {
        frame.innerHTML = getCompanionAvatarSvg(state.companionAvatar || "sakura", moodInfo.mood);
      }
    }

    const logEl = $("companionChatLog");
    if (logEl) {
      if (!companionChatHistory.length) {
        companionChatHistory.push({
          role: "bot",
          text: "Hi! I'm " + cname + ". Ask me about quota, CORE queue, RAM, or fleet status anytime — 100% local."
        });
      }
      logEl.innerHTML = companionChatHistory.slice(-8).map((m) =>
        '<div class="companion-msg ' + (m.role === "user" ? "is-user" : "is-bot") + '">' + escapeHtml(m.text) + '</div>'
      ).join("");
      logEl.scrollTop = logEl.scrollHeight;
    }
  }
