  function synthesizeVibeTheme(rawPrompt) {
    const prompt = String(rawPrompt || "").trim();
    if (!prompt) return null;
    const low = prompt.toLowerCase();

    const blueprints = [
      {
        match: /sakura|anime|cherry|blossom|kawaii|shibuya/,
        label: "Vibe: Anime Sakura",
        bgStyle: "aurora",
        baseMode: "dark",
        bg: "#140B16",
        card: "#251529",
        ink: "#FFF2F8",
        accent: "#FF85B3",
        orbAccent: "#FF6EA8",
        orbRingInner: "#FFA8CA",
        orbRingMid: "#C084FC",
        orbRingOuter: "#7DD3FC"
      },
      {
        match: /cyberpunk|tokyo|rain|synth|vapor|blade|neon/,
        label: "Vibe: Cyberpunk Rain",
        bgStyle: "starfield",
        baseMode: "dark",
        bg: "#070917",
        card: "#111632",
        ink: "#ECF6FF",
        accent: "#22D3EE",
        orbAccent: "#F472B6",
        orbRingInner: "#F472B6",
        orbRingMid: "#22D3EE",
        orbRingOuter: "#A78BFA"
      },
      {
        match: /autumn|cozy|library|coffee|espresso|cabin|fireplace|warm/,
        label: "Vibe: Cozy Autumn",
        bgStyle: "aurora",
        baseMode: "dark",
        bg: "#120C08",
        card: "#211710",
        ink: "#FDF3E7",
        accent: "#F59E0B",
        orbAccent: "#EA580C",
        orbRingInner: "#FBBF24",
        orbRingMid: "#FB923C",
        orbRingOuter: "#84CC16"
      },
      {
        match: /dieter|rams|braun|swiss|minimal|paper|alabaster|studio/,
        label: "Vibe: Dieter Rams",
        bgStyle: "grid",
        baseMode: "light",
        bg: "#EAE9E4",
        card: "#FAF9F5",
        ink: "#141618",
        accent: "#C83E0A",
        orbAccent: "#D9460F",
        orbRingInner: "#D9460F",
        orbRingMid: "#2563EB",
        orbRingOuter: "#4B5563"
      },
      {
        match: /forest|matcha|moss|zen|tea|pine|sage|botanical/,
        label: "Vibe: Forest Matcha",
        bgStyle: "aurora",
        baseMode: "dark",
        bg: "#08120D",
        card: "#13241B",
        ink: "#EDF7F1",
        accent: "#84CC16",
        orbAccent: "#4ADE80",
        orbRingInner: "#A3E635",
        orbRingMid: "#34D399",
        orbRingOuter: "#2DD4BF"
      },
      {
        match: /ocean|midnight|abyss|deep|sea|aqua|marine|whale/,
        label: "Vibe: Ocean Midnight",
        bgStyle: "starfield",
        baseMode: "dark",
        bg: "#050D18",
        card: "#0D1B2E",
        ink: "#EBF6FF",
        accent: "#38BDF8",
        orbAccent: "#2DD4BF",
        orbRingInner: "#2DD4BF",
        orbRingMid: "#38BDF8",
        orbRingOuter: "#818CF8"
      }
    ];

    for (let i = 0; i < blueprints.length; i++) {
      if (blueprints[i].match.test(low)) {
        const bp = blueprints[i];
        return {
          theme: buildDerivedThemeFromCore(Object.assign({}, bp, { id: "custom", vibePrompt: prompt })),
          bgStyle: bp.bgStyle
        };
      }
    }

    // Deterministic HSL hash synthesis with WCAG AA contrast guard for any arbitrary prompt
    const hash = hashStringFnv1a(low);
    const wantsLight = /\blight\b|\bwhite\b|\bbright\b|\bpastel\b|\bday\b|\bsnow\b|\bcream\b|\bsun\b/.test(low);
    const primaryHue = hash % 360;
    const secondaryHue = (primaryHue + 42 + ((hash >> 8) % 60)) % 360;
    const tertiaryHue = (primaryHue + 165 + ((hash >> 14) % 50)) % 360;
    const bg = wantsLight
      ? hslToHex(primaryHue, 16, 93)
      : hslToHex(primaryHue, 30, 6);
    const card = wantsLight
      ? hslToHex(primaryHue, 12, 98)
      : hslToHex(primaryHue, 26, 12);
    const rawInk = wantsLight
      ? hslToHex(primaryHue, 18, 10)
      : hslToHex(primaryHue, 24, 95);
    const rawAccent = wantsLight
      ? hslToHex(primaryHue, 74, 38)
      : hslToHex(primaryHue, 82, 66);
    const orbAccent = hslToHex(secondaryHue, 82, wantsLight ? 42 : 64);
    const bgChoices = ["aurora", "grid", "starfield"];
    const bgStyle = /\bgrid\b|\bblueprint\b|\btech\b|\bmatrix\b/.test(low)
      ? "grid"
      : (/\bspace\b|\bstar\b|\bnight\b|\bcosmos\b|\bgalaxy\b/.test(low)
          ? "starfield"
          : bgChoices[(hash >> 4) % bgChoices.length]);

    const shortName = prompt.length > 20 ? (prompt.slice(0, 20) + "…") : prompt;
    const theme = buildDerivedThemeFromCore({
      id: "custom",
      label: "Vibe: " + shortName,
      vibePrompt: prompt,
      baseMode: wantsLight ? "light" : "dark",
      bg,
      card,
      ink: ensureContrast(rawInk, card, 7.0),
      accent: ensureContrast(rawAccent, card, 4.5),
      orbAccent,
      orbRingInner: orbAccent,
      orbRingMid: rawAccent,
      orbRingOuter: hslToHex(tertiaryHue, 72, wantsLight ? 44 : 68)
    });
    return { theme, bgStyle };
  }

  function applyVibePrompt(rawPrompt) {
    const res = synthesizeVibeTheme(rawPrompt);
    if (!res) return null;
    themeUndoSnapshot = captureThemeSnapshot();
    const applied = applyTheme("custom", { customTheme: res.theme, skipUndo: true, skipSave: true });
    state.backgroundStyle = res.bgStyle;
    applyBackgroundSettings({ skipSave: true });
    saveLivePrefs();

    const ratio = contrastRatio(applied.ink, applied.card).toFixed(1);
    if ($("vibeThemeStatus")) {
      $("vibeThemeStatus").textContent = applied.label + " · AA " + ratio + ":1 · " + res.bgStyle;
    }
    if ($("vibeThemeSwatches")) {
      $("vibeThemeSwatches").innerHTML = [applied.bg, applied.card, applied.accent, applied.orbAccent]
        .map((c) => '<span class="theme-swatch" style="background:' + escapeHtml(c) + '"></span>')
        .join("");
    }
    showToast("Applied " + applied.label + " (AA " + ratio + ":1)");
    return applied;
  }

  // "Use AI to Create" for themes: low-tier model from the user's connected providers (FW_AI_ROUTING "create").
  const VIBE_AI_HEX_RE = /^#[0-9a-fA-F]{6}$/;
  const VIBE_AI_KEYS = ["bg", "card", "ink", "accent", "orbAccent"];
  const VIBE_AI_BG_STYLES = ["aurora", "grid", "starfield"];
  const VIBE_AI_NAME_MAX = 20;
  const VIBE_AI_INK_CONTRAST = 7.0;
  const VIBE_AI_ACCENT_CONTRAST = 4.5;
  let vibeAiSeq = 0;
  async function refineVibeThemeWithAi(prompt) {
    const routing = window.FW_AI_ROUTING;
    if (!routing || typeof routing.runJson !== "function") return;
    const seq = ++vibeAiSeq;
    const statusEl = $("vibeThemeStatus");
    const baseStatus = statusEl ? statusEl.textContent : "";
    await routing.refresh();
    const route = routing.pick("create");
    if (!route || seq !== vibeAiSeq) return;
    if (statusEl) statusEl.textContent = baseStatus + " · refining with " + routing.describe(route) + "…";
    try {
      const res = await routing.runJson("create",
        "Design a dashboard UI color theme for this vibe: " + JSON.stringify(prompt) + ". " +
        "Return {\"baseMode\":\"dark\" or \"light\",\"bg\":\"#RRGGBB\",\"card\":\"#RRGGBB\",\"ink\":\"#RRGGBB\",\"accent\":\"#RRGGBB\"," +
          "\"orbAccent\":\"#RRGGBB\",\"bgStyle\":\"aurora\", \"grid\" or \"starfield\"}.");
      // Skip if the user generated again or picked another theme meanwhile.
      if (seq !== vibeAiSeq || state.themeId !== "custom" || !state.customTheme || state.customTheme.vibePrompt !== prompt) return;
      const j = res.json;
      if (!VIBE_AI_KEYS.every((k) => VIBE_AI_HEX_RE.test(String(j[k] || "")))) throw new Error("bad_palette");
      const light = j.baseMode === "light";
      const shortName = prompt.length > VIBE_AI_NAME_MAX ? (prompt.slice(0, VIBE_AI_NAME_MAX) + "…") : prompt;
      const theme = buildDerivedThemeFromCore({
        id: "custom",
        label: "Vibe: " + shortName,
        vibePrompt: prompt,
        baseMode: light ? "light" : "dark",
        bg: j.bg,
        card: j.card,
        ink: ensureContrast(j.ink, j.card, VIBE_AI_INK_CONTRAST),
        accent: ensureContrast(j.accent, j.card, VIBE_AI_ACCENT_CONTRAST),
        orbAccent: j.orbAccent,
        orbRingInner: j.orbAccent,
        orbRingMid: j.accent,
        orbRingOuter: j.orbAccent
      });
      const applied = applyTheme("custom", { customTheme: theme, skipUndo: true, skipSave: true });
      if (VIBE_AI_BG_STYLES.includes(j.bgStyle)) state.backgroundStyle = j.bgStyle;
      applyBackgroundSettings({ skipSave: true });
      saveLivePrefs();
      const ratio = contrastRatio(applied.ink, applied.card).toFixed(1);
      if (statusEl) {
        statusEl.textContent = applied.label + " · AA " + ratio + ":1 · " + state.backgroundStyle + " · by " + res.route.model +
          (res.fallbackNote ? " (local fallback)" : "");
      }
      if ($("vibeThemeSwatches")) {
        $("vibeThemeSwatches").innerHTML = [applied.bg, applied.card, applied.accent, applied.orbAccent]
          .map((c) => '<span class="theme-swatch" style="background:' + escapeHtml(c) + '"></span>')
          .join("");
      }
    } catch (_) {
      if (seq === vibeAiSeq && statusEl) statusEl.textContent = baseStatus + " · AI refine unavailable, kept the offline palette";
    }
  }

  // ── OPT-IN COMPANION WIDGET (Zero external URLs, live /v1/live mood, local chat) ──
  const companionChatHistory = [];

  function safeHttpUrl(raw) { try { const u = new URL(String(raw || "").trim()); return (u.protocol === "http:" || u.protocol === "https:") ? u.href : "#"; } catch (_) { return "#"; } }
  function readCustomCompanionAvatarUrl() {
    try { const url = window.localStorage.getItem(COMPANION_AVATAR_STORAGE_KEY) || ""; return isLocalImage(url) ? url : ""; } catch (_) { return ""; }
  }

  function getCompanionAvatarSvg(avatarId, mood) {
    const m = mood || "happy";
    const aura = m === "alert" ? "#FB7185" : (m === "sleepy" ? "#F59E0B" : (m === "focused" ? "#38BDF8" : "#34D399"));
    const mouth = m === "alert"
      ? '<path d="M22 36 Q26 32 30 36" stroke="#3A1D2E" stroke-width="2" fill="none" stroke-linecap="round"/>'
      : (m === "sleepy"
          ? '<ellipse cx="26" cy="35" rx="2.4" ry="1.8" fill="#3A1D2E"/>'
          : (m === "focused"
              ? '<path d="M22 35 L30 35" stroke="#3A1D2E" stroke-width="2" stroke-linecap="round"/>'
              : '<path d="M21 34 Q26 39 31 34" stroke="#3A1D2E" stroke-width="2" fill="none" stroke-linecap="round"/>'));
    const eyes = m === "sleepy"
      ? '<path d="M17 28 Q20 30 23 28 M29 28 Q32 30 35 28" stroke="#2D1B30" stroke-width="2" fill="none" stroke-linecap="round"/>'
      : '<circle cx="20" cy="27.5" r="2.6" fill="#2D1B30"/><circle cx="32" cy="27.5" r="2.6" fill="#2D1B30"/><circle cx="20.9" cy="26.6" r="0.9" ' +
        'fill="#FFF"/><circle cx="32.9" cy="26.6" r="0.9" fill="#FFF"/>';

    if (avatarId === "neon") {
      return '<svg viewBox="0 0 52 52" width="100%" height="100%" xmlns="http://www.w3.org/2000/svg">' +
        '<rect width="52" height="52" rx="11" fill="#0D1128"/>' +
        '<circle cx="26" cy="26" r="21" fill="' + aura + '" fill-opacity="0.16"/>' +
        '<path d="M11 26 C11 14 18 9 26 9 C34 9 41 14 41 26 L41 39 L11 39 Z" fill="#1D2654"/>' +
        '<circle cx="26" cy="28" r="12.5" fill="#F2D7C9"/>' +
        '<rect x="14.5" y="23" width="23" height="7" rx="3.5" fill="#0B1228" stroke="#38BDF8" stroke-width="1.6"/>' +
        '<circle cx="20.5" cy="26.5" r="2" fill="' + aura + '"/><circle cx="31.5" cy="26.5" r="2" fill="#FF4FD8"/>' +
        mouth +
        '<path d="M13 18 L20 12 L27 16 L35 11 L39 18" stroke="#38BDF8" stroke-width="2" fill="none" stroke-linecap="round"/>' +
        '</svg>';
    }
    if (avatarId === "catdev") {
      return '<svg viewBox="0 0 52 52" width="100%" height="100%" xmlns="http://www.w3.org/2000/svg">' +
        '<rect width="52" height="52" rx="11" fill="#171C24"/>' +
        '<circle cx="26" cy="27" r="20" fill="' + aura + '" fill-opacity="0.14"/>' +
        '<polygon points="12,21 15,8 23,16" fill="#5A8DEE"/><polygon points="40,21 37,8 29,16" fill="#5A8DEE"/>' +
        '<polygon points="14.5,19 16.5,11.5 21,16.5" fill="#FFB3CE"/><polygon points="37.5,19 35.5,11.5 31,16.5" fill="#FFB3CE"/>' +
        '<circle cx="26" cy="29" r="13.5" fill="#FFE6D5"/>' +
        '<path d="M12 29 C12 20 18 14 26 14 C34 14 40 20 40 29 C38 22 33 19 26 19 C19 19 14 22 12 29 Z" fill="#3B4258"/>' +
        '<rect x="9" y="25" width="4.5" height="9" rx="2.2" fill="' + aura + '"/><rect x="38.5" y="25" width="4.5" height="9" rx="2.2" fill="' + aura + '"/>' +
        eyes + mouth +
        '</svg>';
    }
    if (avatarId === "zenorb") {
      return '<svg viewBox="0 0 52 52" width="100%" height="100%" xmlns="http://www.w3.org/2000/svg">' +
        '<rect width="52" height="52" rx="11" fill="#0B1018"/>' +
        '<ellipse cx="26" cy="26" rx="20" ry="9" transform="rotate(-24 26 26)" fill="none" stroke="' + aura + '" stroke-width="1.6" stroke-opacity="0.7"/>' +
        '<ellipse cx="26" cy="26" rx="20" ry="9" transform="rotate(24 26 26)" fill="none" stroke="#A78BFA" stroke-width="1.4" stroke-opacity="0.6"/>' +
        '<circle cx="26" cy="26" r="11" fill="' + aura + '" fill-opacity="0.22" stroke="' + aura + '" stroke-width="1.8"/>' +
        '<circle cx="22.5" cy="24.5" r="1.8" fill="#FFF"/><circle cx="29.5" cy="24.5" r="1.8" fill="#FFF"/>' +
        '<path d="M22 30 Q26 ' + (m === "alert" ? "27.5" : "33") + ' 30 30" stroke="#FFF" stroke-width="1.7" fill="none" stroke-linecap="round"/>' +
        '</svg>';
    }
    // Default: "sakura" (Sakura Anime)
    return '<svg viewBox="0 0 52 52" width="100%" height="100%" xmlns="http://www.w3.org/2000/svg">' +
      '<rect width="52" height="52" rx="11" fill="#231227"/>' +
      '<circle cx="26" cy="26" r="21" fill="' + aura + '" fill-opacity="0.16"/>' +
      '<path d="M10 27 C10 13 17 8 26 8 C35 8 42 13 42 27 L43 44 L9 44 Z" fill="#FF9BC2"/>' +
      '<circle cx="26" cy="29" r="12.5" fill="#FFE7DC"/>' +
      '<path d="M13 24 C16 14 36 14 39 24 C35 20 31 19 26 22 C21 19 17 20 13 24 Z" fill="#FF79B0"/>' +
      '<circle cx="36" cy="17" r="3.4" fill="#FFD1E4"/><circle cx="36" cy="17" r="1.3" fill="#FF5C9E"/>' +
      '<ellipse cx="17.5" cy="31.5" rx="2.3" ry="1.2" fill="#FF8AB5" fill-opacity="0.55"/>' +
      '<ellipse cx="34.5" cy="31.5" rx="2.3" ry="1.2" fill="#FF8AB5" fill-opacity="0.55"/>' +
      eyes + mouth +
      '</svg>';
  }

  function computeCompanionMood(data) {
    const d = data || liveData || {};
    const provs = d.providers || {};
    const claude = provs.claude || {};
    const codex = provs.codex || {};
    const gq = d.gate_queue || {};
    const running = Array.isArray(gq.running) ? gq.running : [];
    const queued = Array.isArray(gq.queued) ? gq.queued : [];
    const recent = Array.isArray(gq.recent_completed) ? gq.recent_completed : [];
    const latestDone = recent.length ? recent[recent.length - 1] : null;
    const cLevel = String(claude.level || provs.level || "OK").toUpperCase();
    const c5 = claude.ok && claude.session_pct != null ? Number(claude.session_pct) : null;

    if (liveFetchErr && !liveData) {
      return {
        mood: "alert",
        badge: "ALERT",
        tagClass: "danger",
        ledClass: "danger",
        line: "Lost touch with /v1/live (" + liveFetchErr + ") — tap Refresh when ready."
      };
    }
    if (cLevel === "STOP" || (c5 != null && c5 >= 95)) {
      return {
        mood: "sleepy",
        badge: "HOLD",
        tagClass: "amber",
        ledClass: "amber",
        line: "Claude hit HOLD (" + fmtPctOrUnknown(c5) + ") — resting Claude until reset; Codex is " + (codex.ok ? fmtPctOrUnknown(codex.weekly_pct) : "standing by") + "."
      };
    }
    const COMPANION_ALERT_MAX_AGE_MS = 2 * 60 * 60 * 1000;
    const rawDoneTs = latestDone
      ? (latestDone.completed_at_ms ?? latestDone.finished_at_ms ?? latestDone.completed_at ?? latestDone.finished_at)
      : null;
    const doneMs = typeof rawDoneTs === "number" && Number.isFinite(rawDoneTs)
      ? (rawDoneTs > 1e12 ? rawDoneTs : rawDoneTs * 1000)
      : (typeof rawDoneTs === "string" && rawDoneTs.trim() ? Date.parse(rawDoneTs) : NaN);
    const donePrNum = latestDone ? Number(latestDone.pr) : NaN;
    const hasValidDonePr = Number.isInteger(donePrNum) && donePrNum > 0;
    const ageMs = Number.isFinite(doneMs) ? (Date.now() - doneMs) : NaN;
    const isFreshFailure = Number.isFinite(ageMs) && ageMs >= 0 && ageMs <= COMPANION_ALERT_MAX_AGE_MS;
    if (latestDone && latestDone.state === "failed" && running.length === 0 && hasValidDonePr && isFreshFailure) {
      const rawFailed = latestDone.failed;
      const failCount = typeof rawFailed === "number" && Number.isFinite(rawFailed) && rawFailed >= 0
        ? rawFailed : null;
      const failDetail = failCount === 0
        ? " (0 test failures)"
        : (failCount != null ? (" (" + failCount + " fail)") : " (fail count unknown)");
      return {
        mood: "alert",
        badge: "ALERT",
        tagClass: "danger",
        ledClass: "danger",
        line: "Heads up — PR #" + donePrNum + " CORE failed" + failDetail + ". Ready to help triage!"
      };
    }
    if (running.length > 0) {
      const r0 = running[0];
      const r0Pr = Number(r0 && r0.pr);
      const r0Label = Number.isInteger(r0Pr) && r0Pr > 0 ? ("PR #" + r0Pr) : "Active job";
      return {
        mood: "focused",
        badge: "FOCUSED",
        tagClass: "accent",
        ledClass: "accent",
        line: "Locked in — " + r0Label + " running CORE (" + queued.length + " queued" + (c5 != null ? (", Claude 5h " + fmtPctOrUnknown(c5)) : "") + ")."
      };
    }
    if (cLevel === "WARN" || cLevel === "SLOW" || (c5 != null && c5 >= 80)) {
      return {
        mood: "sleepy",
        badge: "PACING",
        tagClass: "amber",
        ledClass: "amber",
        line: "Taking it steady — Claude 5h is at " + fmtPctOrUnknown(c5) + "; pacing lanes to protect headroom."
      };
    }
    return {
      mood: "happy",
      badge: "HAPPY",
      tagClass: "ok",
      ledClass: "ok",
      line: (latestDone && latestDone.state === "passed")
        ? ("Nice! PR #" + latestDone.pr + " passed CORE · Claude 5h fresh at " + fmtPctOrUnknown(c5) + ".")
        : ("All clear! Claude 5h at " + fmtPctOrUnknown(c5) + " · Codex 7d at " + (codex.ok ? fmtPctOrUnknown(codex.weekly_pct) : "—") + ".")
    };
  }

  function renderCompanionAvatarPreviews() {
    document.querySelectorAll("[data-avatar-preview]").forEach((slot) => {
      const key = slot.getAttribute("data-avatar-preview");
      slot.innerHTML = getCompanionAvatarSvg(key, "happy");
    });
  }

