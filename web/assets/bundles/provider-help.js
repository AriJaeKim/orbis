
  function providerHelp(label, key, auto) {
    const wrap = document.createElement("span");
    wrap.className = "studio-help";
    const button = document.createElement("button");
    button.type = "button";
    button.className = "mini-btn";
    button.textContent = label + " (?)";
    const tip = document.createElement("span");
    tip.id = "providerTip-" + key;
    tip.setAttribute("role", "tooltip");
    tip.hidden = true;
    tip.textContent = (auto
      ? "Auto Pacing follows quota headroom and reset windows. Maximize Usage can shift routine work to providers with spare capacity and reserve stronger models for complex tasks."
      : "Auto Mode checks task and tool requirements, then uses live capability calibration, quota headroom and pacing to rank eligible providers and models.") +
      " Unknown quota stays unknown, never 0%. Tasks requiring tools never silently fall back to chat-only local endpoints.";
    let pinned = false;
    function close() { pinned = false; tip.hidden = true; }
    for (const trigger of [button, auto].filter(Boolean)) {
      trigger.setAttribute("aria-describedby", tip.id);
      trigger.addEventListener("focus", () => tip.hidden = false);
      trigger.addEventListener("blur", close);
      trigger.addEventListener("pointerenter", () => tip.hidden = false);
      trigger.addEventListener("pointerleave", () => {
        if (!pinned && document.activeElement !== trigger) tip.hidden = true;
      });
      trigger.addEventListener("keydown", event => {
        if (event.key === "Escape" && !tip.hidden) {
          event.stopPropagation();
          close();
        }
      });
    }
    button.onclick = () => {
      if (pinned) return close();
      button.focus();
      pinned = true;
      tip.hidden = false;
    };
    wrap.append(button, tip);
    return wrap;
  }
