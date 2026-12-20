(function installAuthLoginGate() {
  if (typeof window.fetch !== "function" || window.__fwAuthLoginGateInstalled) return;
  window.__fwAuthLoginGateInstalled = true;

  const AUTH_STATUS_PATH = "/v1/auth/status";
  const AUTH_LOGIN_PATH = "/v1/auth/login";
  const AUTH_RESET_PATH = "/v1/auth/reset";
  const AUTH_HTTP_UNAUTHORIZED = 401;
  const AUTH_HTTP_CONFLICT = 409;
  const AUTH_HTTP_LOCKED = 429;
  const AUTH_OVERLAY_ID = "fwAuthLoginOverlay";
  const AUTH_OVERLAY_Z_INDEX = "2147483000";
  const AUTH_LOGOUT_BTN_ID = "fwAuthLogoutBtn";
  const AUTH_LOGOUT_STATUS_ID = "fwAuthLogoutStatus";
  const AUTH_LOGOUT_MOUNT_SELECTOR = "#settingsSheetHead .fw-settings-head-actions";
  const AUTH_LOGOUT_BEFORE_SELECTOR = "#closeSettingsBtn";
  const AUTH_LOGOUT_EVENT = "fw:auth-logout";

  let statusCheckInFlight = null;
  let logoutInFlight = null;
  let resetMode = false;

  function makeEl(tag, styles, text) {
    const el = document.createElement(tag);
    if (styles) Object.assign(el.style, styles);
    if (text != null) el.textContent = text;
    return el;
  }

  function showOverlay(lockoutSeconds) {
    if (document.getElementById(AUTH_OVERLAY_ID)) return;

    const backdrop = makeEl("div", {
      position: "fixed",
      inset: "0",
      zIndex: AUTH_OVERLAY_Z_INDEX,
      display: "flex",
      padding: "16px",
      overflowY: "auto",
      WebkitOverflowScrolling: "touch",
      background: "rgba(11, 10, 16, 0.94)",
      backdropFilter: "blur(14px)",
      fontFamily: "system-ui, -apple-system, sans-serif",
      color: "#f3eef8",
    });
    backdrop.id = AUTH_OVERLAY_ID;
    backdrop.setAttribute("role", "dialog");
    backdrop.setAttribute("aria-modal", "true");
    backdrop.setAttribute("aria-label", "Sign in to Orbis");

    const card = makeEl("div", {
      width: "100%",
      maxWidth: "360px",
      maxHeight: "calc(100dvh - 32px)",
      overflowY: "auto",
      margin: "auto",
      padding: "24px",
      borderRadius: "18px",
      background: "rgba(28, 22, 38, 0.96)",
      border: "1px solid rgba(255, 255, 255, 0.12)",
      boxShadow: "0 20px 50px rgba(0, 0, 0, 0.55)",
      display: "flex",
      flexDirection: "column",
      gap: "14px",
    });

    const title = makeEl("h2", { margin: "0", fontSize: "20px", fontWeight: "650" }, "Sign in to Orbis");
    const subtitle = makeEl(
      "p",
      { margin: "0", fontSize: "13px", color: "rgba(243,238,248,0.72)", lineHeight: "1.4" },
      "Enter your Orbis credentials to unlock this device.",
    );

    const inputStyle = {
      width: "100%",
      boxSizing: "border-box",
      padding: "12px 14px",
      borderRadius: "10px",
      border: "1px solid rgba(255,255,255,0.16)",
      background: "rgba(12,10,18,0.85)",
      color: "#f3eef8",
      fontSize: "16px",
      outline: "none",
    };

    const form = makeEl("form", { display: "flex", flexDirection: "column", gap: "10px", margin: "0" });

    const firstInput = makeEl("input", inputStyle);
    Object.assign(firstInput, {
      required: true,
      name: "username",
      autocomplete: "username",
      autocapitalize: "none",
      spellcheck: false,
      placeholder: "Username",
    });
    firstInput.setAttribute("aria-label", "Username");

    const passInput = makeEl("input", inputStyle);
    Object.assign(passInput, {
      type: "password",
      required: true,
      name: "password",
      autocomplete: "current-password",
      placeholder: "Password",
    });
    passInput.setAttribute("aria-label", "Password");

    const stayLabel = makeEl("label", { fontSize: "14px", cursor: "pointer", padding: "4px 0" });
    const stayInput = makeEl("input", {
      margin: "0 8px 0 0",
      verticalAlign: "middle",
      accentColor: "#c084fc",
    });
    Object.assign(stayInput, { type: "checkbox", name: "stay_logged_in", autocomplete: "off", checked: false });
    stayLabel.append(stayInput, "Stay logged in for 30 days");

    const statusMsg = makeEl(
      "div",
      { fontSize: "13px", minHeight: "18px", color: "#ff8da1", whiteSpace: "pre-wrap", userSelect: "text" },
      lockoutSeconds > 0 ? `Too many attempts. Try again in ${lockoutSeconds}s.` : "",
    );

    const submitBtn = makeEl(
      "button",
      {
        width: "100%",
        padding: "12px 16px",
        borderRadius: "10px",
        border: "none",
        background: "linear-gradient(135deg, #c084fc, #f472b6)",
        color: "#120c1a",
        fontSize: "15px",
        fontWeight: "700",
        cursor: "pointer",
      },
      "Sign in",
    );
    submitBtn.type = "submit";

    const toggleBtn = makeEl(
      "button",
      {
        background: "none",
        border: "none",
        color: "rgba(243,238,248,0.68)",
        fontSize: "12px",
        cursor: "pointer",
        padding: "4px 0",
        textAlign: "center",
      },
      "Use a recovery code",
    );
    toggleBtn.type = "button";

    function syncMode() {
      title.textContent = resetMode ? "Reset Orbis password" : "Sign in to Orbis";
      subtitle.textContent = resetMode
        ? "Enter one single-use recovery code and choose a new password."
        : "Enter your Orbis credentials to unlock this device.";
      Object.assign(firstInput, {
        name: resetMode ? "recovery_code" : "username",
        placeholder: resetMode ? "Recovery code" : "Username",
        autocomplete: resetMode ? "off" : "username",
      });
      firstInput.setAttribute("aria-label", firstInput.placeholder);
      Object.assign(passInput, {
        name: resetMode ? "new_password" : "password",
        placeholder: resetMode ? "New password" : "Password",
        autocomplete: resetMode ? "new-password" : "current-password",
      });
      passInput.setAttribute("aria-label", passInput.placeholder);
      stayLabel.hidden = resetMode;
      stayInput.checked = false;
      submitBtn.textContent = resetMode ? "Reset password" : "Sign in";
      toggleBtn.textContent = resetMode ? "Back to sign in" : "Use a recovery code";
      statusMsg.textContent = "";
      statusMsg.style.color = "#ff8da1";
    }

    toggleBtn.addEventListener("click", () => {
      if (toggleBtn.disabled) return;
      resetMode = !resetMode;
      firstInput.value = "";
      passInput.value = "";
      syncMode();
    });

    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (submitBtn.disabled) return;
      const submittingReset = resetMode;
      submitBtn.disabled = true;
      stayInput.disabled = true;
      toggleBtn.disabled = true;
      statusMsg.style.color = "#ff8da1";
      statusMsg.textContent = submittingReset ? "Resetting..." : "Signing in...";
      try {
        const path = submittingReset ? AUTH_RESET_PATH : AUTH_LOGIN_PATH;
        const payload = submittingReset
          ? { recovery_code: firstInput.value.trim(), new_password: passInput.value }
          : {
              username: firstInput.value.trim(),
              password: passInput.value,
              stay_logged_in: Boolean(stayInput.checked),
            };
        const res = await fetch(path, {
          method: "POST",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        });
        if (res.ok) {
          if (submittingReset) {
            const data = await res.json().catch(() => ({}));
            const codes = Array.isArray(data.recovery_codes) ? data.recovery_codes.join("\n") : "";
            resetMode = false;
            firstInput.value = "";
            passInput.value = "";
            stayInput.disabled = false;
            syncMode();
            statusMsg.style.color = "#86efac";
            statusMsg.textContent = codes
              ? `Password reset. Save new recovery codes, then sign in:\n${codes}`
              : "Password reset. Sign in with your new password.";
            submitBtn.disabled = false;
            toggleBtn.disabled = false;
            return;
          }
          backdrop.remove();
          location.reload();
          return;
        }
        if (res.status === AUTH_HTTP_UNAUTHORIZED) {
          statusMsg.textContent = submittingReset ? "Invalid recovery code." : "Invalid username or password.";
        } else if (res.status === AUTH_HTTP_LOCKED) {
          const st = await fetch(AUTH_STATUS_PATH, { credentials: "same-origin", cache: "no-store" })
            .then((r) => (r.ok ? r.json() : null))
            .catch(() => null);
          const secs = Number(st?.lockout_remaining_s || 0);
          statusMsg.textContent =
            secs > 0 ? `Too many attempts. Try again in ${secs}s.` : "Too many attempts. Please wait and try again.";
        } else {
          statusMsg.textContent = `${submittingReset ? "Reset" : "Sign-in"} failed (${res.status}).`;
        }
      } catch {
        statusMsg.textContent = "Could not reach Orbis daemon.";
      }
      submitBtn.disabled = false;
      stayInput.disabled = false;
      toggleBtn.disabled = false;
    });

    form.append(firstInput, passInput, stayLabel, statusMsg, submitBtn, toggleBtn);
    card.append(title);
    if (window.fwConnectGuide) {
      card.append(window.fwConnectGuide.content({ window, document }, {
        status: "sign-in", origin: window.location.origin,
      }));
    }
    card.append(subtitle, form);
    backdrop.append(card);
    (document.body || document.documentElement).append(backdrop);
    window.fwPairing?.requireLogin?.(true);
    firstInput.focus();
  }

  function removeLogoutControls() {
    for (const id of [AUTH_LOGOUT_BTN_ID, AUTH_LOGOUT_STATUS_ID]) document.getElementById(id)?.remove();
  }

  function setLogoutState(busy, message) {
    const btn = document.getElementById(AUTH_LOGOUT_BTN_ID);
    const status = document.getElementById(AUTH_LOGOUT_STATUS_ID);
    if (btn) Object.assign(btn, { disabled: busy, textContent: busy ? "Signing out..." : "Sign out" });
    if (status) status.textContent = message;
  }

  // Ends the daemon session, drops signed-in controls and re-shows the gate; resolves true only on success.
  function logout() {
    if (logoutInFlight) return logoutInFlight;
    logoutInFlight = (async () => {
      setLogoutState(true, "");
      const res = await import("./assets/generated/v1-routes.js").then(({ V1_ROUTES }) => {
        return fetch(V1_ROUTES.postAuthLogout, { method: "POST", credentials: "same-origin", cache: "no-store" });
      }).catch(() => null);
      if (res?.ok) {
        removeLogoutControls();
        resetMode = false;
        window.dispatchEvent(new CustomEvent(AUTH_LOGOUT_EVENT));
        showOverlay(0);
        return true;
      }
      setLogoutState(false, !res ? "Could not reach Orbis daemon."
        : res.status === AUTH_HTTP_CONFLICT ? "Sign-in is not enabled on this daemon."
          : `Sign-out failed (${res.status}). Try again.`);
      return false;
    })().finally(() => {
      logoutInFlight = null;
    });
    return logoutInFlight;
  }

  function mountLogoutButton() {
    const host = document.querySelector(AUTH_LOGOUT_MOUNT_SELECTOR);
    if (!host || document.getElementById(AUTH_LOGOUT_BTN_ID)) return;
    const status = makeEl("span", { fontSize: "12px", color: "#ff8da1", alignSelf: "center" });
    status.id = AUTH_LOGOUT_STATUS_ID;
    status.setAttribute("role", "alert");
    const btn = makeEl("button", null, "Sign out");
    Object.assign(btn, { id: AUTH_LOGOUT_BTN_ID, type: "button", className: "keycap-btn" });
    btn.title = "Sign out of Orbis on this device";
    btn.addEventListener("click", () => {
      logout();
    });
    const before = host.querySelector(AUTH_LOGOUT_BEFORE_SELECTOR);
    host.insertBefore(status, before);
    host.insertBefore(btn, before);
  }

  async function checkAuthGate() {
    if (document.getElementById(AUTH_OVERLAY_ID) || statusCheckInFlight) return statusCheckInFlight;
    statusCheckInFlight = fetch(AUTH_STATUS_PATH, { credentials: "same-origin", cache: "no-store" })
      .then((r) => (r.ok ? r.json() : null))
      .then((data) => {
        if (data?.enabled !== true) return;
        const mount = data.authenticated === true
          ? mountLogoutButton
          : () => {
              removeLogoutControls();
              showOverlay(Number(data.lockout_remaining_s || 0));
            };
        if (document.body) mount();
        else document.addEventListener("DOMContentLoaded", mount, { once: true });
      })
      .catch(() => {})
      .finally(() => {
        statusCheckInFlight = null;
      });
    return statusCheckInFlight;
  }

  window.__fwCheckAuthGate = checkAuthGate;
  window.__fwAuthLogout = logout;
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => {
      checkAuthGate();
    }, { once: true });
  } else {
    checkAuthGate();
  }
})();
