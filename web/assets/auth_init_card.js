(function initAuthSetupCard() {
  "use strict";

  const CARD_ID = "fwAuthInitCard";

  const el = (tag, className, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, className, text)
    : Object.assign(document.createElement(tag), className ? { className } : null, text != null ? { textContent: String(text) } : null);

  // Only a build with an operating-system owner check can turn on Login from the browser. The daemon
  // reports that as owner_confirmation_available. Every other build gets the terminal steps.
  function terminalSetup() {
    const box = el("div", "setting-desc");
    box.id = "fwAuthInitTerminal";
    box.append(
      el("p", "", "This build cannot turn on Login from the browser. Open a terminal on this computer and enter:"),
      el("code", "mono", "fleet-watch auth init"),
      el("p", "", "It prints one command for PowerShell and one for macOS / Linux. Run the one for your terminal, "
        + "then type the new password at its hidden prompt."),
      el("p", "", "Save the single-use recovery codes it prints. Then select Check again and sign in."),
    );
    const checkBtn = el("button", "mini-btn is-accent", "Check again");
    checkBtn.id = "fwAuthInitCheck";
    checkBtn.type = "button";
    checkBtn.addEventListener("click", () => window.fwRemoteAccess?.refresh());
    box.append(checkBtn);
    return { box, checkBtn };
  }

  function mountCard() {
    const page = document.getElementById("fwLoginSetup");
    const guide = window.fwConnectGuide;
    if (!page || document.getElementById(CARD_ID) || !guide?.isLoopbackHost(window.location.hostname)) return;
    const card = el("div");
    card.id = CARD_ID;
    card.hidden = true;
    const steps = el("div");
    const terminal = terminalSetup();

    const form = el("form");
    form.id = "fwAuthInitForm";
    form.style.display = "none";
    form.style.flexDirection = "column";
    form.style.gap = "8px";
    form.style.marginTop = "8px";

    const userInput = el("input", "pro-env-input");
    userInput.id = "fwAuthInitUsername";
    userInput.type = "text";
    userInput.name = "username";
    userInput.value = "owner";
    userInput.autocomplete = "username";
    userInput.placeholder = "Username (e.g. owner)";
    userInput.setAttribute("aria-label", "Owner username");
    userInput.required = true;

    const passInput = el("input", "pro-env-input");
    passInput.id = "fwAuthInitPassword";
    passInput.type = "password";
    passInput.name = "password";
    passInput.autocomplete = "new-password";
    passInput.placeholder = "New password";
    passInput.setAttribute("aria-label", "New password");
    passInput.required = true;

    const confirmInput = el("input", "pro-env-input");
    confirmInput.id = "fwAuthInitConfirm";
    confirmInput.type = "password";
    confirmInput.name = "confirm_password";
    confirmInput.autocomplete = "new-password";
    confirmInput.placeholder = "Confirm password";
    confirmInput.setAttribute("aria-label", "Confirm password");
    confirmInput.required = true;

    const hostStep = el("div", "setting-desc");
    hostStep.id = "fwAuthInitHostStep";
    hostStep.append(
      el("p", "", "Run this in a terminal on this computer to get a confirmation code:"),
      el("code", "mono", "fleet-watch auth confirm-init"),
    );

    const codeInput = el("input", "pro-env-input");
    codeInput.id = "fwAuthInitCode";
    codeInput.type = "password";
    codeInput.name = "confirmation_code";
    codeInput.autocomplete = "off";
    codeInput.spellcheck = false;
    codeInput.placeholder = "Confirmation code";
    codeInput.setAttribute("aria-label", "Confirmation code from this computer");
    codeInput.required = true;

    const actions = el("div");
    actions.style.display = "flex";
    actions.style.gap = "8px";
    actions.style.alignItems = "center";

    const submitBtn = el("button", "mini-btn is-accent", "Enable Login");
    submitBtn.id = "fwAuthInitSubmit";
    submitBtn.type = "submit";
    actions.append(submitBtn);

    form.append(hostStep, codeInput, userInput, passInput, confirmInput, actions);

    const status = el("div", "setting-desc");
    status.id = "fwAuthInitStatus";
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");

    const recoveryBox = el("div");
    recoveryBox.id = "fwAuthInitRecoveryBox";
    recoveryBox.style.display = "none";
    recoveryBox.style.marginTop = "10px";
    recoveryBox.style.padding = "10px";
    recoveryBox.style.borderRadius = "10px";
    recoveryBox.style.border = "1px solid var(--border, rgba(255,255,255,0.14))";

    const recoveryTitle = el(
      "div",
      "setting-name",
      "Save these single-use recovery codes now",
    );
    const recoveryHint = el(
      "div",
      "setting-desc",
      "They are shown once and cannot be retrieved again.",
    );
    const recoveryPre = el("pre", "mono");
    recoveryPre.id = "fwAuthInitRecoveryCodes";
    recoveryPre.style.whiteSpace = "pre-wrap";
    recoveryPre.style.userSelect = "text";
    recoveryPre.style.margin = "8px 0";

    const recoveryActions = el("div");
    recoveryActions.style.display = "flex";
    recoveryActions.style.gap = "8px";
    const copyBtn = el("button", "mini-btn", "Copy codes");
    copyBtn.type = "button";
    const dismissBtn = el("button", "mini-btn", "Done — hide codes");
    dismissBtn.type = "button";
    recoveryActions.append(copyBtn, dismissBtn);
    recoveryBox.append(recoveryTitle, recoveryHint, recoveryPre, recoveryActions);

    card.append(steps, terminal.box, form, status, recoveryBox);
    page.appendChild(card);
    window.fwOpenLoginSetup = () => {
      if (!window.fwOpenSettings) return false;
      window.fwOpenSettings("general");
      window.fwSettingsSections?.reveal(page);
      page.scrollIntoView?.({ block: "center" });
      (terminal.box.hidden ? codeInput : terminal.checkBtn).focus();
      return true;
    };

    let currentCodesText = "";
    copyBtn.addEventListener("click", async () => {
      if (!currentCodesText || !navigator.clipboard?.writeText) return;
      try {
        await navigator.clipboard.writeText(currentCodesText);
        status.textContent = "Recovery codes copied to clipboard.";
      } catch (_) {
        status.textContent = "Select and copy the recovery codes manually.";
      }
    });
    dismissBtn.addEventListener("click", () => {
      currentCodesText = "";
      recoveryPre.textContent = "";
      recoveryBox.style.display = "none";
      card.hidden = true;
      window.fwStartFirstTour?.();
    });

    // Use the Settings card's status read. Never hide the one-time codes on refresh.
    window.fwRenderLoginSetup = data => {
      if (currentCodesText) {
        if (data?.enabled && data.authenticated) steps.replaceChildren(guide.progress(document, "connected"));
        return;
      }
      card.hidden = data?.enabled !== false;
      const browserSetup = data?.owner_confirmation_available === true;
      terminal.box.hidden = browserSetup;
      form.style.display = card.hidden || !browserSetup ? "none" : "flex";
      if (!card.hidden) steps.replaceChildren(guide.progress(document, "local-setup"));
    };

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      const username = userInput.value.trim();
      const password = passInput.value;
      const confirm = confirmInput.value;
      // The code is shown in groups. Drop the spaces and dashes a person may copy with it.
      const confirmationCode = codeInput.value.replace(/[\s-]+/g, "");
      codeInput.value = "";
      passInput.value = "";
      confirmInput.value = "";

      if (!username) {
        status.textContent = "Enter a username.";
        return;
      }
      if (!password) {
        status.textContent = "Enter a password.";
        return;
      }
      if (password !== confirm) {
        status.textContent = "Passwords do not match.";
        return;
      }

      if (!confirmationCode) {
        status.textContent = "Enter the confirmation code from this computer.";
        return;
      }

      submitBtn.disabled = true;
      status.textContent = "Initializing owner login…";
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const res = await fetch(V1_ROUTES.postAuthInit, {
          method: "POST",
          cache: "no-store",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ username, password, confirmation_code: confirmationCode }),
        });
        const data = await res.json().catch(() => null);
        if (res.ok && data && Array.isArray(data.recovery_codes)) {
          form.style.display = "none";
          steps.replaceChildren(guide.progress(document, "sign-in"));
          currentCodesText = data.recovery_codes.join("\n");
          recoveryPre.textContent = currentCodesText;
          recoveryBox.style.display = "block";
          status.textContent = "Login enabled. Save the codes below. On your other device, choose Check again and sign in.";
          window.fwRemoteAccess?.refresh();
        } else if (res.status === 409) {
          form.style.display = "none";
          status.textContent = "Login is already enabled on this daemon.";
          window.fwRemoteAccess?.refresh();
        } else if (res.status === 403) {
          status.textContent = data?.error?.code === "local_confirmation_required"
            ? "That code is missing, wrong or expired. Run fleet-watch auth confirm-init on this computer and try again."
            : "First-time login setup is only allowed from local loopback (127.0.0.1 / localhost).";
        } else {
          const errText =
            data &&
            (typeof data.error === "string"
              ? data.error
              : data.error?.message || data.error?.code || data.message);
          status.textContent =
            errText || "Login setup failed (HTTP " + res.status + ").";
        }
      } catch (_) {
        status.textContent = "Network error while initializing login.";
      } finally {
        submitBtn.disabled = false;
      }
    });

    window.fwRemoteAccess?.refresh();
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", mountCard, { once: true });
  } else {
    mountCard();
  }
})();
