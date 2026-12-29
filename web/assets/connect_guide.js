/* One guide for the connection panel, the sign-in gate and local Login setup. */
(function () {
  "use strict";
  const DEFAULT_DAEMON_BASE = "http://127.0.0.1:39180";
  const INSTALL_URL = "https://raw.githubusercontent.com/AriJaeKim/orbis/main/install";
  const UNIX_DAEMON = '"$HOME/.fleet-watch/bin/fw-daemon"';
  const SHELLS = ["Browser (Easiest)", "PowerShell", "Command Prompt (cmd)", "macOS / Linux"];

  function isLoopbackHost(host) {
    // Match the daemon's strict Host check for first-time owner setup.
    return ["localhost", "127.0.0.1", "[::1]", "::1"].includes(String(host).toLowerCase());
  }

  function detectOs(nav) {
    const hint = nav?.userAgentData?.platform || nav?.platform || "";
    const text = (hint + " " + (nav?.userAgent || "")).toLowerCase();
    if (/android|iphone|ipad|ipod/.test(text)) return "mobile";
    if (text.includes("win")) return "windows";
    if (text.includes("mac")) return "macos";
    if (/linux|x11|cros/.test(text)) return "linux";
    return "unknown";
  }

  function startOptions(origin = DEFAULT_DAEMON_BASE) {
    const port = new URL(origin).port;
    return "--run --web" + (port === "39280" ? " --staging" : "") + (port ? " --port " + port : "");
  }

  function bootstrapCommand(os, origin) {
    const flags = startOptions(origin);
    if (os === "windows") {
      return { shell: "PowerShell", command: "irm " + INSTALL_URL + ".ps1 | iex; fw-daemon " + flags };
    }
    return {
      shell: os === "macos" ? "Terminal" : "a terminal",
      command: "curl -fsSL " + INSTALL_URL + '.sh | sh && ' + UNIX_DAEMON + " " + flags,
    };
  }

  function setupLink(origin) {
    const url = new URL(origin);
    if (isLoopbackHost(url.hostname)) return url.origin + "/#login";
    return (url.port === "8447" ? "http://127.0.0.1:39280" : DEFAULT_DAEMON_BASE) + "/#login";
  }

  function promptText(origin, status, os) {
    const url = new URL(origin);
    const local = isLoopbackHost(url.hostname);
    const host = local ? "this computer" : url.hostname;
    const current = {
      unreachable: "The local daemon did not answer. Check whether Orbis is installed and running.",
      "remote-setup": "Orbis is running. Login is off and is required for remote access.",
      "local-setup": "Orbis is running. Login is optional for local use.",
      "remote-offline": "The remote host did not answer. Check its address and network first.",
      "remote-unknown": "The host answered but Login status is unknown. Check it before making changes.",
      "sign-in": "Login is enabled. Help me sign in with my existing account. Do not initialize it again.",
    }[status];
    const start = "fw-daemon " + startOptions(setupLink(origin));
    const instructions = [
      "Walk me through connecting to Orbis one step at a time. My Orbis address is " + url.origin + ".",
      current,
      "My browser reports " + os + ". Confirm the operating system of " + host + " before giving commands.",
      "Ask before installing anything or changing settings.",
      "Label commands for PowerShell, Command Prompt (cmd), or macOS / Linux Terminal as appropriate.",
      "Never ask for or print passwords, tokens, confirmation codes or recovery codes.",
      "Keep them out of chat, commands, shell history and logs. I enter credentials myself.",
    ];
    if (status !== "sign-in") {
      instructions.push("1. Confirm Orbis is running on " + host + ".");
      if (status === "unreachable") {
        instructions.push("If stopped, start Orbis 0.5 or newer on the host with " + start + " and keep that terminal open.");
      }
      instructions.push(
        "2. Only if Login is off and I want remote access, "
          + "have me use fleet-watch auth --help on " + host + " itself.",
        "I use the auth init command it shows and type the password only at its hidden prompt.",
        "Enable Login at " + setupLink(origin)
          + " needs a code from fleet-watch auth confirm-init. "
          + "If that is unavailable, use auth init.",
        "Remind me to save the single-use recovery codes privately.",
      );
    }
    instructions.push("Return to " + url.origin + ", check again and sign in if prompted. Verify that my dashboard loads.");
    return instructions.join("\n");
  }

  function element(doc, tag, text, className) {
    const node = doc.createElement(tag);
    if (text) node.textContent = text;
    if (className) node.className = className;
    return node;
  }

  function progress(doc, status) {
    const step = { unreachable: 1, "remote-offline": 1, "sign-in": 3, connected: 4 }[status] || 2;
    const list = element(doc, "ol", "", "fw-setup-steps");
    list.setAttribute("aria-label", "Setup progress");
    for (const [i, label] of ["Orbis running", "Login enabled", "Connected & ready"].entries()) {
      const done = i + 1 < step;
      const item = element(doc, "li", (i + 1) + ". " + label);
      if (done) item.append(element(doc, "span", " ✓", "fw-step-done"));
      if (i + 1 === step) item.setAttribute("aria-current", "step");
      list.append(item);
    }
    return list;
  }

  function content(env, { status, origin, retry, openLogin, skip }) {
    const doc = env.document;
    const nav = env.navigator || env.window.navigator;
    const el = (tag, text, cls) => element(doc, tag, text, cls);
    const url = new URL(origin);
    const host = url.hostname;
    const setup = setupLink(origin);
    const local = status === "local-setup";
    const down = status === "unreachable";
    const signIn = status === "sign-in";
    const remoteSetup = status === "remote-setup";
    const view = el("div", "", "fw-setup-guide");

    function button(id, label, action, accent = false) {
      const btn = el("button", label, accent ? "keycap-btn is-accent" : "keycap-btn");
      btn.type = "button";
      btn.id = id;
      btn.onclick = action;
      return btn;
    }

    function link(address) {
      const a = el("a", address, "fw-setup-link");
      a.href = address;
      a.rel = "noreferrer";
      return a;
    }

    function copy(id, label, value) {
      const btn = button(id, label, async () => {
        try {
          await nav.clipboard.writeText(value);
          btn.textContent = "Copied";
        } catch (_) {
          btn.textContent = "Select and copy";
          const field = el("textarea");
          field.readOnly = true;
          field.value = value;
          field.setAttribute("aria-label", label);
          btn.replaceWith(field);
          field.select();
        }
      });
      btn.setAttribute("aria-live", "polite");
      return btn;
    }

    const title = {
      "remote-setup": "Enable Login on " + host,
      "local-setup": "Use Orbis on other devices?",
      unreachable: "Orbis isn't running on this computer yet",
      "remote-offline": "Can’t reach " + host,
      "remote-unknown": "Check Login on " + host,
    };
    if (!signIn) view.append(el("h2", title[status]));
    view.append(progress(doc, status));
    if (remoteSetup || local || down) {
      const action = el("div", "", "fw-setup-action");
      if (remoteSetup) {
        action.append(el("p", "Open this link on " + host + " itself."));
        const a = link(setup);
        a.target = "_blank";
        action.append(a, copy("fwCopySetupLink", "Copy host link", setup));
        action.append(el("p", "On another device? Copy the link to the host first. It always opens the computer using it."));
        action.append(el("p", "To use a terminal instead, enter fleet-watch auth --help on " + host
          + " and follow the auth init steps. Save your recovery codes privately."));
      } else if (local) {
        const a = link(setup);
        a.onclick = e => { e.preventDefault(); openLogin(); };
        action.append(el("p", "You’re connected locally. To sign in from another device, set up Login here."), a,
          el("p", "Setup needs one terminal command on this computer. Save your recovery codes privately."));
      } else {
        action.append(el("p", "Start Orbis on this computer, then press Connect. Your local dashboard is at"),
          link(url.origin));
        const install = link("https://github.com/AriJaeKim/orbis/releases/latest");
        install.textContent = "Download Orbis";
        install.target = "_blank";
        action.append(install);
      }
      view.append(methods(action));
    } else if (!signIn) {
      view.append(el("p", status === "remote-offline"
        ? "Check the host address and your network connection, then try again."
        : "The host replied but Login status is unavailable. Try checking again."));
    }
    if (!down && !local) {
      view.append(el("p", remoteSetup ? "Then return here and sign in" : "Your Orbis address"), link(url.origin));
    }
    const actions = el("div", "", "fw-setup-actions");
    if (!signIn) {
      actions.append(button("fwConnectBtn", local ? "Set up Login" : down ? "Connect" : "Check again",
        local ? openLogin : retry, true));
      if (local) actions.append(button("fwLocalOnly", "Use only this computer", skip));
    }
    actions.append(copy("fwCopySetupPrompt", "Copy AI Setup Prompt", promptText(origin, status, detectOs(nav))));
    view.append(actions);
    return view;

    function methods(browser) {
      const container = el("div", "", "fw-setup-methods");
      const tabs = el("div", "", "fw-setup-tabs");
      tabs.setAttribute("role", "tablist");
      tabs.setAttribute("aria-label", "Setup method");
      const body = el("div");
      body.id = "fwSetupInstructions";
      body.setAttribute("role", "tabpanel");
      const buttons = SHELLS.map((label, i) => {
        const tab = button("fwSetupTab" + i, label, () => select(i));
        tab.setAttribute("role", "tab");
        tab.setAttribute("aria-controls", body.id);
        tab.onkeydown = event => {
          const n = SHELLS.length;
          const next = { ArrowLeft: (i + n - 1) % n, ArrowRight: (i + 1) % n, Home: 0, End: n - 1 }[event.key];
          if (next == null) return;
          event.preventDefault();
          select(next);
          buttons[next].focus();
        };
        return tab;
      });
      function select(i) {
        buttons.forEach((b, j) => {
          b.setAttribute("aria-selected", String(i === j));
          b.tabIndex = i === j ? 0 : -1;
        });
        body.setAttribute("aria-labelledby", buttons[i].id);
        if (i === 0) return body.replaceChildren(browser);
        const target = remoteSetup ? host : "this computer";
        const instructions = el("p", "Open " + SHELLS[i] + " on " + target + ".");
        const text = command(i, down, setup);
        const code = el("code", text, "mono");
        code.id = "fwConnectCommandText";
        body.replaceChildren(instructions, el("p", down
          ? "Install and start Orbis 0.5 or newer. If already installed, use the start command below. Leave the terminal open."
          : "This opens the local Login form. Enter your password only in the browser."), code,
          copy("fwConnectCopyBtn", "Copy command", text));
        if (down) {
          const start = (i === 3 ? UNIX_DAEMON : "fw-daemon") + " " + startOptions(setup);
          body.append(el("code", start, "mono"), copy("fwCopyStart", "Copy start command", start));
        }
      }
      tabs.append(...buttons);
      container.append(tabs, body);
      select(0);
      return container;
    }
  }

  function command(tab, install, setup) {
    if (!install) {
      if (tab === 1) return "Start-Process '" + setup + "'";
      if (tab === 2) return 'start "" "' + setup + '"';
      return 'if command -v xdg-open >/dev/null; then xdg-open "' + setup + '"; else open "' + setup + '"; fi';
    }
    if (tab === 3) return bootstrapCommand("linux", setup).command;
    const ps = bootstrapCommand("windows", setup).command;
    return tab === 1 ? ps : 'powershell.exe -NoProfile -Command "' + ps + '"';
  }

  const api = { DEFAULT_DAEMON_BASE, isLoopbackHost, detectOs, bootstrapCommand, setupLink, content, progress };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  if (typeof window !== "undefined") window.fwConnectGuide = api;
})();
