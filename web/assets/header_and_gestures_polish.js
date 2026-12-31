(function initFwHeaderAndGesturesPolish() {
  "use strict";

  // (2) Wire #fwDeskSettingsBtn to open Settings sheet
  const deskSettingsBtn = document.getElementById("fwDeskSettingsBtn");
  if (deskSettingsBtn) {
    deskSettingsBtn.addEventListener("click", (e) => {
      e.preventDefault();
      if (typeof window.fwOpenSettings === "function") {
        window.fwOpenSettings();
      } else {
        const legacyBtn = document.getElementById("openSettingsBtn");
        if (legacyBtn) legacyBtn.click();
      }
    });
  }

  // (3) True FLIP flying morph ghost across 1024px breakpoint
  const compactMq = window.matchMedia ? window.matchMedia("(max-width: 1023px)") : null;
  const reducedMotion = () => !!(window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches);
  const MORPH_MS = 380;
  let wasCompact = compactMq ? compactMq.matches : (window.innerWidth <= 1023);
  let morphTimer = null;
  let rippleTimer = null;
  let lastDesktopNavRect = null;
  let lastBubbleRect = null;

  function snapshotVisibleNavRects() {
    const desk = document.querySelector(".desktop-nav");
    const nav = document.querySelector(".bottom-nav");
    const isCompact = compactMq ? compactMq.matches : (window.innerWidth <= 1023);
    if (!isCompact && desk) {
      const r = desk.getBoundingClientRect();
      if (r.width > 20 && r.height > 10) {
        lastDesktopNavRect = { left: r.left, top: r.top, width: r.width, height: r.height };
      }
    }
    if (isCompact && nav && !nav.classList.contains("is-pill-open")) {
      const r = nav.getBoundingClientRect();
      if (r.width > 16 && r.height > 16) {
        lastBubbleRect = { left: r.left, top: r.top, width: r.width, height: r.height };
      }
    }
  }

  function clearMorphArtifacts() {
    if (morphTimer) { window.clearTimeout(morphTimer); morphTimer = null; }
    if (rippleTimer) { window.clearTimeout(rippleTimer); rippleTimer = null; }
    document.body.classList.remove("fw-morph-to-bubble", "fw-morph-to-desktop", "fw-flip-morphing");
    const nav = document.querySelector(".bottom-nav");
    const desk = document.querySelector(".desktop-nav");
    if (nav) nav.classList.remove("is-bubble-entering", "is-flip-hidden");
    if (desk) desk.classList.remove("is-flip-hidden");
    document.getElementById("fwNavMorphGhost")?.remove();
  }

  function clampRectToViewport(r) {
    const vw = window.innerWidth || 800;
    const vh = window.innerHeight || 600;
    const w = Math.min(r.width, Math.max(44, vw - 24));
    const h = Math.min(r.height, Math.max(36, vh - 24));
    const left = Math.max(12, Math.min(vw - w - 12, r.left));
    const top = Math.max(8, Math.min(vh - h - 8, r.top));
    return { left, top, width: w, height: h };
  }

  function spawnMorphGhost(startRect, startIsOrb) {
    const ghost = document.createElement("div");
    ghost.id = "fwNavMorphGhost";
    ghost.className = "fw-nav-morph-ghost" + (startIsOrb ? " is-orb-phase" : "");
    ghost.setAttribute("aria-hidden", "true");
    ghost.style.left = Math.round(startRect.left) + "px";
    ghost.style.top = Math.round(startRect.top) + "px";
    ghost.style.width = Math.round(startRect.width) + "px";
    ghost.style.height = Math.round(startRect.height) + "px";
    ghost.innerHTML =
      '<span class="fw-ghost-pill-bars">' +
        '<span class="fw-ghost-pill-seg"></span>' +
        '<span class="fw-ghost-pill-seg"></span>' +
        '<span class="fw-ghost-pill-seg is-mid"></span>' +
        '<span class="fw-ghost-pill-seg"></span>' +
        '<span class="fw-ghost-pill-seg"></span>' +
      '</span>' +
      '<span class="fw-ghost-orb-ico">' +
        '<svg width="22" height="22" viewBox="0 0 22 22" fill="none">' +
          '<circle cx="11" cy="11" r="8.2" stroke="currentColor" stroke-width="1" stroke-opacity="0.32" stroke-dasharray="2 2"/>' +
          '<ellipse cx="11" cy="11" rx="8.6" ry="3.7" transform="rotate(-28 11 11)" stroke="currentColor" stroke-width="1.5"/>' +
          '<ellipse cx="11" cy="11" rx="8.6" ry="3.7" transform="rotate(28 11 11)" stroke="currentColor" stroke-width="1.25" stroke-opacity="0.7"/>' +
          '<circle cx="11" cy="11" r="2.3" fill="currentColor"/>' +
          '<circle cx="17.6" cy="7.2" r="1.45" fill="currentColor"/>' +
        '</svg>' +
      '</span>';
    document.body.appendChild(ghost);
    return ghost;
  }

  function handleViewportModeCrossing() {
    const isCompact = compactMq ? compactMq.matches : (window.innerWidth <= 1023);
    if (isCompact === wasCompact) {
      snapshotVisibleNavRects();
      return;
    }
    const prevCompact = wasCompact;
    wasCompact = isCompact;

    clearMorphArtifacts();
    if (reducedMotion()) {
      snapshotVisibleNavRects();
      return;
    }

    const nav = document.querySelector(".bottom-nav");
    const desk = document.querySelector(".desktop-nav");
    const vw = window.innerWidth || 800;
    const vh = window.innerHeight || 600;

    if (!prevCompact && isCompact) {
      // Desktop (>= 1024px) -> Compact/Mobile (< 1024px): FLIP fly-down from .desktop-nav to .bottom-nav orb
      if (nav) {
        nav.classList.remove("is-pill-open", "is-scroll-hidden");
        document.body.classList.remove("fw-nav-pill-open");
        document.getElementById("fwNavOrbToggle")?.setAttribute("aria-expanded", "false");
      }
      const rawEnd = nav ? nav.getBoundingClientRect() : null;
      const endRect = (rawEnd && rawEnd.width > 10 && rawEnd.height > 10)
        ? { left: rawEnd.left, top: rawEnd.top, width: rawEnd.width, height: rawEnd.height }
        : { left: vw - 64, top: vh - 232, width: 50, height: 50 };
      const rawStart = lastDesktopNavRect || { left: Math.round((vw - 320) / 2), top: 10, width: 320, height: 38 };
      const startRect = clampRectToViewport({
        left: Math.round((vw - rawStart.width) / 2),
        top: rawStart.top,
        width: rawStart.width,
        height: rawStart.height
      });

      document.body.classList.add("fw-morph-to-bubble", "fw-flip-morphing");
      if (nav) nav.classList.add("is-flip-hidden");
      const ghost = spawnMorphGhost(startRect, false);
      void ghost.offsetWidth;

      window.requestAnimationFrame(() => {
        ghost.classList.add("is-orb-phase");
        ghost.style.left = Math.round(endRect.left) + "px";
        ghost.style.top = Math.round(endRect.top) + "px";
        ghost.style.width = Math.round(endRect.width) + "px";
        ghost.style.height = Math.round(endRect.height) + "px";
      });

      morphTimer = window.setTimeout(() => {
        morphTimer = null;
        ghost.remove();
        document.body.classList.remove("fw-morph-to-bubble", "fw-flip-morphing");
        if (nav) {
          nav.classList.remove("is-flip-hidden");
          void nav.offsetWidth;
          nav.classList.add("is-bubble-entering");
          rippleTimer = window.setTimeout(() => {
            rippleTimer = null;
            nav.classList.remove("is-bubble-entering");
          }, 430);
        }
        snapshotVisibleNavRects();
        if (typeof window.__fwSyncCompactChatsBubble === "function") window.__fwSyncCompactChatsBubble();
      }, MORPH_MS);
    } else if (prevCompact && !isCompact) {
      // Compact/Mobile (< 1024px) -> Desktop (>= 1024px): FLIP fly-up from orb to centered .desktop-nav
      const rawEnd = desk ? desk.getBoundingClientRect() : null;
      const endRect = (rawEnd && rawEnd.width > 20 && rawEnd.height > 10)
        ? { left: rawEnd.left, top: rawEnd.top, width: rawEnd.width, height: rawEnd.height }
        : { left: Math.round((vw - 340) / 2), top: 10, width: 340, height: 38 };
      const startRect = clampRectToViewport(
        lastBubbleRect || { left: vw - 64, top: vh - 232, width: 50, height: 50 }
      );

      document.body.classList.add("fw-morph-to-desktop", "fw-flip-morphing");
      if (desk) desk.classList.add("is-flip-hidden");
      const ghost = spawnMorphGhost(startRect, true);
      void ghost.offsetWidth;

      window.requestAnimationFrame(() => {
        ghost.classList.remove("is-orb-phase");
        ghost.style.left = Math.round(endRect.left) + "px";
        ghost.style.top = Math.round(endRect.top) + "px";
        ghost.style.width = Math.round(endRect.width) + "px";
        ghost.style.height = Math.round(endRect.height) + "px";
      });

      morphTimer = window.setTimeout(() => {
        morphTimer = null;
        ghost.remove();
        document.body.classList.remove("fw-morph-to-desktop", "fw-flip-morphing");
        if (desk) desk.classList.remove("is-flip-hidden");
        snapshotVisibleNavRects();
        if (typeof window.__fwSyncCompactChatsBubble === "function") window.__fwSyncCompactChatsBubble();
      }, MORPH_MS);
    }
  }

  snapshotVisibleNavRects();
  if (typeof window.ResizeObserver === "function") {
    const deskEl = document.querySelector(".desktop-nav");
    const navEl = document.querySelector(".bottom-nav");
    const ro = new window.ResizeObserver(snapshotVisibleNavRects);
    if (deskEl) ro.observe(deskEl);
    if (navEl) ro.observe(navEl);
  }
  if (compactMq) {
    if (typeof compactMq.addEventListener === "function") {
      compactMq.addEventListener("change", handleViewportModeCrossing);
    } else if (typeof compactMq.addListener === "function") {
      compactMq.addListener(handleViewportModeCrossing);
    }
  }
  window.addEventListener("resize", handleViewportModeCrossing, { passive: true });
})();
