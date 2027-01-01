/* Fleet Watch 6-page role tour. Replaces the 3-step onboarding modal when enabled; the main script calls
   window.fwTour.open() from openOnboardingModal() and the tour calls back through window.fwTourBridge.
   Turn it off with CFG.enabled = false, or per browser with localStorage[CFG.disableKey] = "1" (old modal returns). */
(function () {
  "use strict";

  const CFG = Object.freeze({
    enabled: true,
    disableKey: "fw_tour6_disabled_v1",
    api: { auth: "/v1/providers/auth", toggles: "/v1/toggles", live: "/v1/live" },
    pageOrder: ["role", "about", "setup", "settings", "check", "tutorial"],
    settingsRoles: ["engineer", "complex"],     // page 4 is shown only to these roles
    autoCheckRoles: ["default"],                // page 5: one tap runs the check and jumps to the tutorial
    expertRoles: ["complex"],                   // direct Provider setup + quick prompt on page 3
    roles: [
      { key: "default", label: "Guided", desc: "New to AI" },
      { key: "vibe", label: "Creative", desc: "For someone who has an idea and wants something tailor-made" },
      { key: "engineer", label: "Coder", desc: "For the programmer who knows what they're doing" },
      { key: "complex", label: "Expert", desc: "For the AI Expert that wants to cut time" }
    ],
    providers: [
      { key: "claude", label: "Claude" },
      { key: "codex", label: "OpenAI (Codex)" },
      { key: "gemini", label: "Gemini" },
      { key: "bonsai", label: "Bonsai (local)" },
      { key: "ollama", label: "Ollama (local)" }
    ],
    manualProviders: ["GitHub Copilot", "Custom provider"],
    connectedStatus: "connected",
    statusTone: { connected: "ok", auth_required: "warn", offline: "warn", not_installed: "bad" },
    statusText: { connected: "Connected", auth_required: "Sign-in needed", offline: "Not running", not_installed: "Not installed" },
    pacingProviders: [["claude", "Claude"], ["codex", "OpenAI (Codex)"], ["gemini", "Gemini"], ["colab", "Colab"], ["bonsai", "Bonsai (local)"], ["ollama", "Ollama (local)"]],
    pacingModes: window.ORBIS_PACING_MODES.map((m) => [m.wire, m.label + ({ burn: " (use it up)", hold: " (pause)" }[m.wire] || "")]),
    expertPageSize: 6,
    swipeMinPx: 48,
    msPerSecond: 1000
  });

  const COPY = {
    nav: { skip: "Skip tour", back: "← Back", next: "Next →", finish: "Finish", close: "Close tour",
      welcome: "Welcome to Fleet Watch — {role} is ready", skipped: "Tour skipped — replay it any time from Settings" },
    pill: "Step {n} of {total}",
    pages: {
      role: { title: "Pick the most accurate role", sub: "This sets how much Fleet Watch shows and decides for you. You can switch any time from the mode menu." },
      about: { title: "What is Fleet Watch" },
      setup: {
        title: "Set up your AI providers",
        sub: {
          default: "Tap Auto check. Fleet Watch looks for AI apps that are already on this computer.",
          vibe: "Tap Auto check to see which AI tools are ready to build with.",
          engineer: "Auto check probes each provider's CLI sign-in and the local model endpoints.",
          complex: "Probe every provider, open Provider setup directly, or paste the quick setup prompt."
        }
      },
      settings: { title: "Settings changes", sub: "Adjust these now or later in Settings. Every change saves right away." },
      check: {
        title: "Safe console check",
        sub: { default: "One tap and you're done.", other: "Run one read-only prompt to confirm the console works end to end." }
      },
      tutorial: {
        title: { default: "How it works", vibe: "How it works", engineer: "Concepts and a quick tutorial", complex: "Every concept and feature" },
        sub: { default: "Swipe or tap the arrows.", vibe: "Swipe or tap the arrows.", engineer: "The AI ideas Fleet Watch is built on, then the basics.", complex:
          "24/7 Loop. How it works. Each wake checks queued work, provider capacity and gate availability. Eligible work goes to an available worker. " +
            "Holds and approval requests stay pending. Workers return results for review, and the next wake checks capacity again." }
      }
    },
    about: {
      default: {
        lead: "Fleet Watch is your control room for AI helpers. Tell it what you want in plain words, it picks a helper that's ready, and you watch the work happen step by step.",
        points: ["24/7 Loop keeps queued work moving as capacity becomes available.", "Type a goal. No special words needed.",
          "See which AI helpers are connected and how much they have left.", "Anything risky waits for your OK.", "Tap ? Guide any time to see what a word means."]
      },
      vibe: {
        lead: "Bring the idea and Fleet Watch handles the rest. Describe what you want made, and it sends the work to the best connected AI, keeps it on track and shows results as they land.",
        points: ["24/7 Loop keeps queued work moving as capacity becomes available.", "Describe the result you want. It asks when something is unclear.",
          "Models are picked for you, so you can stay on the idea.", "The console and visualizer show progress live.",
            "Safety checks and usage pacing protect your files and your limits while you experiment."]
      },
      engineer: {
        lead: "Fleet Watch is a local orchestration dashboard for AI coding CLIs (Claude Code, Codex, Gemini) and local models (Bonsai, Ollama). It " +
          "routes prompts, paces usage against your plan limits, and shows agents, gates and PRs in one live view.",
        points: [
          "24/7 Loop keeps queued work moving as capacity becomes available.",
          "Per-task model and effort routing: auto-generated or hand-picked.",
          "Per-provider pacing: auto, burn, hold, catch-up or slow.",
          "Agents, subagents, schedules and gates stream live from the local server.",
          "Guard switches require separate client registration."
        ]
      },
      complex: {
        lead: "Fleet Watch is the control plane for a multi-provider agent fleet: routing, pacing, gates, schedules, RAG and hooks on one local server, with separate client registration for hooks.",
        points: ["24/7 Loop keeps queued work moving as capacity becomes available.", "Custom per-task routing with effort tiers; falls back to auto when a provider drops.",
          "Weekly-pace balancer with a 5-hour reserve and a hard cap per provider.",
            "Schedules, Coach lessons, skills, stores, hooks and board settings export and import as Markdown.", "Unknown is shown as unknown, never as a made-up zero."]
      }
    },
    setup: {
      checkBtn: "Auto check providers",
      checking: "Checking…",
      runScript: "Run as Script",
      runningScript: "Running…",
      runScriptTitle: "Runs the safe, read-only check: finds the CLI, prints its version and reads sign-in state. Never installs anything or sends a prompt.",
      openSetup: "Open Provider setup",
      listTitle: "Providers",
      notChecked: "Not checked yet",
      unknown: "Unknown",
      manualStatus: "Not auto-checked",
      manualHint: "Use the setup prompt below with this provider.",
      signInHint: "Sign in from a terminal: {cmd}",
      installHint: "Install its command-line tool, then run: {cmd}",
      startHint: "Start it, then check again ({endpoint}).",
      failed: "Auto check failed: {err}",
      noneConnected: "No provider is connected yet.",
      someConnected: "{n} provider(s) connected. You're ready to go.",
      showPrompt: "Using Copilot or another provider? Show the setup prompt",
      failTitle: "Copy and paste this prompt into your provider",
      promptTitle: "Setup prompt for any provider",
      expertTitle: "Quick setup prompt",
      copy: "Copy",
      copied: "Copied. Paste it into your provider's chat.",
      copyFailed: "Couldn't copy. Select the text and copy it by hand.",
      prompt: "I want to connect you to Fleet Watch, a dashboard that runs on my own computer and sends work to AI tools. Please walk me through it " +
        "one step at a time:\n1. Which app, command-line tool or local server do I need from you, and how do I install it on Windows?\n2. What exact " +
          "command signs me in or starts it? (Examples: claude login, codex login, gemini auth login, gh auth login for GitHub Copilot, or starting " +
            "Ollama on port 11434.)\n3. How can I check from a terminal that it works?\nNever ask me to paste an API key, token or password into this chat.",
      expertPrompt: "Set this Windows machine up as a Fleet Watch provider. Reply with commands only: install the CLI or local server, sign in or " +
        "start it (claude login / codex login / gemini auth login / gh auth login / ollama serve), then a one-line health check. Don't request or echo any keys or tokens."
    },
    settings: {
      routingTitle: "Model and effort",
      routingHint: "Auto-generate picks from your connected providers. Custom lets you choose a model and effort per task.",
      auto: "Auto-generate",
      custom: "Custom",
      autoDone: "Auto-generated from your connected providers.",
      saved: "Saved.",
      noProviders: "Connect a provider on the previous page to pick models.",
      noRoute: "No connected provider for this task yet.",
      routingMissing: "Model routing isn't available on this page.",
      pacingTitle: "Pacing",
      pacingHint: "How hard each provider works against your plan limits.",
      pacingMissing: "Pacing settings are unavailable (the server didn't return them).",
      pacingSaved: "{name} pacing set to {mode}.",
      modulesTitle: "Modules",
      modulesHint: "Guard preferences require an enabled config and client registration. Enforcement is unverified.",
      modulesMissing: "Module list is unavailable (the server didn't return it).",
      offConfirm: "Save the off preference for {name}?",
      moduleSaved: "{name} preference saved as {state}.",
      loading: "Loading…",
      loadFailed: "Couldn't load: {err}",
      saveFailed: "Not saved: {err}"
    },
    check: {
      guidedLead: "Fleet Watch will send one test prompt that only asks for status, so you can see it working. Nothing on your computer is changed.",
      lead: "Press ▶ to send this read-only prompt. The check passes when the console gets a reply.",
      start: "Let's start!",
      promptTitle: "Test prompt",
      play: "Run the safe console check",
      idle: "Not run yet.",
      running: "Running… waiting for a reply.",
      passed: "Verified: reply from {model}{time}.",
      failed: "Check failed: {err}",
      waive: "Continue without the check",
      statusLabel: "Safe check: "
    },
    tutorial: {
      deckLabel: "Tutorial cards",
      prevCard: "Previous",
      nextCard: "Next",
      cardLabel: "Card {n} of {total}: {title}",
      default: [
        { title: "Say what you want", text: "Type your goal in the box on Overview, the way you'd text a friend. Then press Send." },
        { title: "Fleet Watch picks a helper", text: "It chooses an AI that's connected and has room left. You don't need to know any model names." },
        { title: "Watch it work", text: "The console shows each step as it happens. You can stop it any time." },
        { title: "Check what's left", text: "The usage bars show how much each AI can still do this week." },
        { title: "You stay in charge", text: "Anything risky waits for your OK. Safety switches live in Settings." },
        { title: "Help is one tap away", text: "Tap ? Guide for plain-English meanings, or replay this tour from Settings." }
      ],
      vibe: [
        { title: "Pitch your idea", text: "Describe what you want made and who it's for. The more you say about the result, the better it fits." },
        { title: "Answer quick questions", text: "If something is unclear, Fleet Watch asks before it builds. Short answers are fine." },
        { title: "Let the fleet build", text: "Your request goes to the best connected AI, and big jobs can be split across helpers." },
        { title: "See it live", text: "Follow progress in the console and the visualizer. Results land on Overview." },
        { title: "Tweak and repeat", text: "Ask for changes in plain words. Each run builds on the last one." },
        { title: "Play safe", text: "Risky steps wait for your OK, and pacing keeps you from running out of usage mid-week." }
      ],
      engineer: {
        conceptsTitle: "AI concepts in Fleet Watch",
        concepts: [
          { term: "Prompt caching", desc:
            "Providers reuse an unchanged prompt prefix (system prompt, tools, long context) for a fraction of the cost. Keep stable content first and changing content last." },
          { term: "Context budgets", desc:
            "Every model has a token window. Fleet Watch keeps prompts lean (read only what's needed, summarize long logs) so runs stay fast, cheap and inside the window." },
          { term: "Subagents", desc: "A lead agent hands a scoped task to a child agent with its own context and gets back only the result. Good for parallel or noisy work." },
          { term: "Schedules", desc: "Recurring or one-shot tasks run prompts on a timer. Edit, pause, export or import them from Settings." },
          { term: "Gates", desc: "Test and regression gates must pass on the exact commit before a merge or deploy. Approval hooks hold risky actions until you OK them." },
          { term: "RAG", desc: "Retrieval-augmented generation: matching chunks of your docs or code are found and added to the prompt so answers " +
            "stay grounded. The RAG visualizer shows what was retrieved." }
        ],
        basicsTitle: "Basic tutorial",
        basics: [
          "Write a goal in the Overview composer and send it.",
          "Routing: keep Auto, or set a model and effort per task in Settings → Providers.",
          "Watch agents, gates and the console update live.",
          "Tune pacing per provider so work slows near your limits.",
          "Turn modules on or off in Settings → Safety.",
          "Export Configs (MD) to back up or share your whole setup."
        ]
      },
      complex: {
        indexLabel: "Sections",
        pageLabel: "Page {n} of {total}",
        partLabel: "{title} ({n} of {total})",
        prevPage: "‹ Previous page",
        nextPage: "Next page ›",
        sections: [
          { title: "Prompting and routing", items: [
            { term: "Composer goals", desc: "Describe what done looks like; the goal-clarity meter flags vague prompts before you send." },
            { term: "Ask to clarify", desc: "Per-mode switch that lets the model ask questions before it acts." },
            { term: "Per-task routing", desc: "Auto-generate a route from connected providers, or pin a provider, model and effort per task." },
            { term: "Effort tiers", desc: "Low, Medium, High, XHigh and Max trade speed and cost for depth of reasoning." },
            { term: "Low-tier helpers", desc: "Use AI to Create (themes, rules) always runs on the cheapest connected model." },
            { term: "Provider fallback", desc: "A custom route that loses its provider falls back to the auto route instead of failing." },
            { term: "/ui and /cmd commands", desc: "Change Fleet Watch's own settings from the composer without calling any AI." }
          ] },
          { title: "Context and cost", items: [
            { term: "Prompt caching", desc: "Stable prefixes are cached by the provider; order prompts stable-first to raise the hit rate." },
            { term: "Context budgets", desc: "Keep each run inside the model's token window; read slices of large files, not whole files." },
            { term: "Auto-clear", desc: "Rotates a long session's context before it overflows, then restores the handoff." },
            { term: "Handoff snapshots", desc: "Live orchestrator state is saved so a fresh session resumes where the last one stopped." },
            { term: "Local triage", desc: "Long logs and mechanical summaries can go to a local model so they cost no cloud usage." }
          ] },
          { title: "Agents and orchestration", items: [
            { term: "Subagents", desc: "Scoped child agents with their own context; only their result returns to the lead." },
            { term: "Parallel workstreams", desc: "Split a large job into disjoint parts, run them at once, then integrate and verify." },
            { term: "Builder and reviewer roles", desc: "One agent builds, another reviews blind against the spec and the exact commit." },
            { term: "Collab channel", desc: "Agents coordinate through a shared, append-only channel with typed entries." },
            { term: "Fleet visualizer", desc: "Orbit view of providers, agents, gates and hooks; packets fire only from real live activity." }
          ] },
          { title: "Usage and pacing", items: [
            { term: "Weekly pace", desc: "Usage is paced to land near 100% at the weekly reset, not to run out early." },
            { term: "Pacing modes", desc: "Auto, burn, hold, catch-up and slow set how hard each provider works." },
            { term: "5-hour reserve", desc: "Keeps headroom in the short window so urgent work can still run." },
            { term: "Hard cap", desc: "Dispatch stops for a provider when its meter reaches the cap." },
            { term: "Max streams and always-active", desc: "Limit parallel runs per provider, or keep a local provider available at all times." },
            { term: "Unknown is not zero", desc: "A meter that can't be read shows as unknown, never as 0%." }
          ] },
          { title: "Schedules and automation", items: [
            { term: "Scheduled tasks", desc: "Prompts that run on a timer or once at a set time; edit, pause or delete them in Settings." },
            { term: "Watchers and heartbeats", desc: "Background checks that notice stalls and restart what has stopped." },
            { term: "Auto-resume", desc: "Wakes idle sessions on a schedule so queued work keeps moving." },
            { term: "Work queue", desc: "To-do, in-progress and review lists that idle agents pick work from." }
          ] },
          { title: "Gates and safety", items: [
            { term: "Test gates", desc: "CORE and GUI gate slots run checks on the exact commit before merge." },
            { term: "Regression checks", desc: "Whole-package tests, callers and smoke tests on every change." },
            { term: "Approval hooks", desc: "Risky actions wait for your explicit OK." },
            { term: "Pre-tool safety", desc: "Blocks dangerous commands before a tool runs them." },
            { term: "Secret redaction", desc: "Keys and tokens are masked in logs, exports and prompts." },
            { term: "Resource gates", desc: "Heavy jobs wait while RAM, CPU or disk use is above your limits." },
            { term: "Local-only controls", desc: "Settings that change the system accept requests only from this machine." }
          ] },
          { title: "Knowledge and RAG", items: [
            { term: "Retrieval", desc: "Relevant chunks of your files are found by meaning and added to the prompt." },
            { term: "RAG visualizer", desc: "Shows which sources were retrieved for a run and how well they matched." },
            { term: "Coach lessons", desc: "Short lessons learned from past runs that are reused in later prompts." },
            { term: "Skills", desc: "Packaged instructions for recurring workflows that agents load when a task matches." },
            { term: "Stores", desc: "Saved data sets the dashboard and agents read from; included in config export." }
          ] },
          { title: "Providers and local models", items: [
            { term: "CLI sign-in probes", desc: "Auto check reads each CLI's install and sign-in state without sending a prompt." },
            { term: "Local models", desc: "Bonsai and Ollama run on this computer at no cloud cost; latency is measured live." },
            { term: "Opt-in providers", desc: "Some providers stay off until you opt in." },
            { term: "Any provider", desc: "Copilot or a custom provider can be set up with the copy-paste setup prompt." }
          ] },
          { title: "Board and portability", items: [
            { term: "Grid layout", desc: "Drag, resize and hide dashboard tiles; the layout is saved on the server." },
            { term: "Themes", desc: "Pick, save or AI-generate a theme." },
            { term: "Visualizer modes", desc: "2D Calm, 3D Orbis and 3D Flashy views of the same live data." },
            { term: "Export Configs (MD)", desc: "Back up schedules, skills, Coach lessons, stores, hooks and board settings as one Markdown file, secrets masked." },
            { term: "Import", desc: "Bring a config file or service export back in, choosing exactly which items to apply." }
          ] }
        ]
      }
    }
  };

  const st = { mode: null, idx: 0, pages: [], auth: null, authErr: null, authBusy: false, scriptOut: {}, scriptBusy: {}, showPrompt: false,
    safe: { status: "idle", detail: "", waived: false }, cardIdx: 0, expertPage: 0 };
  let dlg = null;
  let ui = null;
  let settingsWatch = null;

  function bridge() { return window.fwTourBridge || null; }
  function enabled() {
    if (!CFG.enabled || !bridge()) return false;
    try { return window.localStorage.getItem(CFG.disableKey) !== "1"; } catch (_) { return true; }
  }
  function fill(tpl, vars) { return String(tpl).replace(/\{(\w+)\}/g, (m, k) => (vars && vars[k] != null ? String(vars[k]) : m)); }
  function byRole(v) { return (v && typeof v === "object") ? (v[st.mode] || v.other || v.default || "") : (v || ""); }
  function roleOf(key) { return CFG.roles.find((r) => r.key === key) || null; }
  function pagesFor(mode) { return CFG.pageOrder.filter((p) => p !== "settings" || CFG.settingsRoles.includes(mode)); }
  function page() { return st.pages[st.idx]; }
  function errText(e) { return (e && e.message) ? e.message : String(e || "error"); }
  function setTone(node, tone) { if (tone) node.setAttribute("data-tone", tone); else node.removeAttribute("data-tone"); }

  const el = (tag, cls, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, cls, text)
    : Object.assign(document.createElement(tag), cls ? { className: cls } : null, text != null ? { textContent: String(text) } : null);
  function btn(label, cls, onClick, attrs) {
    const b = el("button", "fws-btn" + (cls ? " " + cls : ""), label);
    b.type = "button";
    if (onClick) b.addEventListener("click", onClick);
    if (attrs) Object.keys(attrs).forEach((k) => b.setAttribute(k, attrs[k]));
    return b;
  }
  function msgEl(text, tone) { const m = el("div", "fwt-msg", text); setTone(m, tone); return m; }
  function section(title, hint) {
    const s = el("section", "fwt-section");
    s.appendChild(el("h3", "fwt-section-title", title));
    if (hint) s.appendChild(el("p", "fwt-section-hint", hint));
    return s;
  }
  function terms(items) {
    const dl = el("dl", "fwt-terms");
    items.forEach((it) => {
      const d = el("div");
      d.append(el("dt", null, it.term), el("dd", null, it.desc));
      dl.appendChild(d);
    });
    return dl;
  }

  async function getJson(url, opts) {
    const r = await fetch(url, Object.assign({ cache: "no-store" }, opts || {}));
    let j = null;
    try { j = await r.json(); } catch (_) {}
    if (!r.ok || !j || j.ok === false) throw new Error((j && j.error) || ("HTTP " + r.status));
    return j;
  }
  function postJson(url, body) {
    return getJson(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  }

  async function copyText(text) {
    try {
      if (navigator.clipboard && window.isSecureContext) { await navigator.clipboard.writeText(text); return true; }
    } catch (_) {}
    try {
      const ta = el("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      (dlg || document.body).appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      return !!ok;
    } catch (_) { return false; }
  }

  // ---- dialog chrome ----
  function build() {
    if (dlg) return;
    dlg = el("dialog", "fws-dialog fwt-dialog");
    dlg.id = "fwTourDialog";
    dlg.setAttribute("aria-labelledby", "fwTourTitle");
    ui = {};
    const head = el("div", "fwt-head");
    const main = el("div", "fwt-head-main");
    ui.pill = el("span", "fwt-pill");
    ui.title = el("h2", "fwt-title");
    ui.title.id = "fwTourTitle";
    ui.sub = el("p", "fwt-sub");
    main.append(ui.pill, ui.title, ui.sub);
    ui.x = btn("✕", null, skip, { "aria-label": COPY.nav.close, title: COPY.nav.close });
    head.append(main, ui.x);
    ui.body = el("div", "fwt-body");
    const foot = el("div", "fwt-foot");
    ui.skip = btn(COPY.nav.skip, null, skip);
    const right = el("div", "fwt-foot-right");
    ui.back = btn(COPY.nav.back, null, () => go(-1));
    ui.next = btn(COPY.nav.next, "is-accent", next);
    right.append(ui.back, ui.next);
    foot.append(ui.skip, right);
    dlg.append(head, ui.body, foot);
    dlg.addEventListener("cancel", (e) => { e.preventDefault(); skip(); });
    document.body.appendChild(dlg);
  }

  function renderChrome() {
    ui.pill.textContent = fill(COPY.pill, { n: st.idx + 1, total: st.pages.length });
    const p = page();
    const last = st.idx === st.pages.length - 1;
    const oneTap = p === "check" && CFG.autoCheckRoles.includes(st.mode);
    ui.back.hidden = st.idx === 0;
    ui.next.textContent = last ? COPY.nav.finish : COPY.nav.next;
    ui.next.hidden = oneTap;
    ui.next.disabled = (p === "role" && !st.mode) || (p === "check" && !oneTap && st.safe.status !== "ok" && !st.safe.waived);
  }

  function render(focusKey) {
    const p = page();
    const copy = COPY.pages[p];
    ui.title.textContent = byRole(copy.title);
    const sub = byRole(copy.sub);
    ui.sub.textContent = sub;
    ui.sub.hidden = !sub;
    ui.body.textContent = "";
    ui.body.scrollTop = 0;
    RENDER[p](ui.body);
    renderChrome();
    focusIn(focusKey);
  }

  function focusIn(key) {
    if (!dlg || !dlg.open) return;
    let target = key ? ui.body.querySelector('[data-fwt-k="' + key + '"]') : null;
    if (target && target.disabled) target = null;
    if (!target) target = ui.body.querySelector('[aria-pressed="true"], button:not(:disabled), select:not(:disabled), input:not(:disabled)');
    if (!target) target = ui.next.hidden || ui.next.disabled ? ui.skip : ui.next;
    try { target.focus({ preventScroll: !!key }); } catch (_) {}
  }

  function go(delta) {
    st.idx = Math.max(0, Math.min(st.pages.length - 1, st.idx + delta));
    render();
  }

  function next() {
    if (page() === "role") {
      if (!st.mode) return;
      bridge().applyMode(st.mode);
      st.pages = pagesFor(st.mode);
    }
    if (st.idx >= st.pages.length - 1) { finish(); return; }
    go(1);
  }

  function closeDlg() {
    if (settingsWatch) { settingsWatch.disconnect(); settingsWatch = null; }
    if (dlg && dlg.open) dlg.close();
  }
  function finish() {
    const b = bridge();
    const mode = b.finish(st.mode || b.getMode(), false);
    closeDlg();
    b.toast(fill(COPY.nav.welcome, { role: (roleOf(mode) || CFG.roles[0]).label }));
  }
  function skip() {
    const b = bridge();
    b.finish(st.mode || b.getMode(), true);
    closeDlg();
    b.toast(COPY.nav.skipped);
  }

