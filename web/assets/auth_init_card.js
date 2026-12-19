(function initAuthSetupCard() {
  "use strict";

  const CARD_ID = "fwAuthInitCard";

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = text;
    return node;
  }

  function mountCard() {
    const page = document.getElementById("settingsPageEngine");
    if (!page || document.getElementById(CARD_ID)) return;

    const card = el("div", "setting-group");
    card.id = CARD_ID;

    const headRow = el("div", "setting-row");
    const label = el("div", "setting-group-label", "Login & Remote Access");
    label.style.margin = "0";
    const badge = el("span", "tag mono", "Checking…");
    badge.id = "fwAuthInitBadge";
    headRow.append(label, badge);

    const desc = el(
      "div",
      "setting-desc",
      "Set up an owner username and password on local loopback to require sign-in before remote Tailscale access.",
    );
    desc.id = "fwAuthInitDesc";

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

    const actions = el("div");
    actions.style.display = "flex";
    actions.style.gap = "8px";
    actions.style.alignItems = "center";

    const submitBtn = el("button", "mini-btn is-accent", "Enable Login");
    submitBtn.id = "fwAuthInitSubmit";
    submitBtn.type = "submit";
    actions.append(submitBtn);

    form.append(userInput, passInput, confirmInput, actions);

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

    card.append(headRow, desc, form, status, recoveryBox);

    const anchor = document.getElementById("fwEngineJsonGroup");
    if (anchor && anchor.parentElement === page) {
      page.insertBefore(card, anchor);
    } else {
      page.appendChild(card);
    }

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
    });

    function renderEnabled() {
      badge.className = "tag ok mono";
      badge.textContent = "Enabled";
      form.style.display = "none";
      desc.textContent =
        "Owner login is enabled. Remote Tailscale access requires signing in.";
    }

    function renderDisabled() {
      badge.className = "tag mono";
      badge.textContent = "Not set up";
      form.style.display = "flex";
      desc.textContent =
        "Set up an owner username and password on local loopback to protect remote Tailscale access.";
    }

    async function refreshStatus() {
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const res = await fetch(V1_ROUTES.getAuthStatus, {
          cache: "no-store",
          credentials: "same-origin",
        });
        if (!res.ok) {
          badge.textContent = "Unavailable";
          status.textContent = "Unable to check login status.";
          return;
        }
        const data = await res.json();
        if (data && data.enabled) {
          renderEnabled();
        } else {
          renderDisabled();
        }
      } catch (_) {
        badge.textContent = "Offline";
      }
    }

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      const username = userInput.value.trim();
      const password = passInput.value;
      const confirm = confirmInput.value;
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

      submitBtn.disabled = true;
      status.textContent = "Initializing owner login…";
      try {
        const { V1_ROUTES } = await import("./generated/v1-routes.js");
        const res = await fetch(V1_ROUTES.postAuthInit, {
          method: "POST",
          cache: "no-store",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ username, password }),
        });
        const data = await res.json().catch(() => null);
        if (res.ok && data && Array.isArray(data.recovery_codes)) {
          renderEnabled();
          currentCodesText = data.recovery_codes.join("\n");
          recoveryPre.textContent = currentCodesText;
          recoveryBox.style.display = "block";
          status.textContent = "Login enabled. Save your single-use recovery codes below.";
          window.fwRemoteAccess?.refresh();
        } else if (res.status === 409) {
          renderEnabled();
          status.textContent = "Login is already enabled on this daemon.";
          window.fwRemoteAccess?.refresh();
        } else if (res.status === 403) {
          status.textContent =
            "First-time login setup is only allowed from local loopback (127.0.0.1 / localhost).";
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

    refreshStatus();
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", mountCard, { once: true });
  } else {
    mountCard();
  }
})();
