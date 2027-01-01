  // Template content is inert even to the speculative parser. Restore the real nodes
  // in source order for CSS, then run classic producers, deferred consumers and modules.
  // Keep independent classic scopes, currentScript data, import bases and versioned URLs.
  function plan() {
    const styles = [], classic = [], deferred = [], modules = [];
    for (const host of document.querySelectorAll("template[data-fw-runtime]")) {
      for (const tag of host.content.children) {
        const group = tag.localName === "link" ? styles : tag.type === "module" ? modules :
          tag.defer ? deferred : classic;
        group.push({host, tag});
      }
    }
    return {styles, classic, deferred, modules};
  }
  function load({host, tag}) {
    return new Promise((resolve, reject) => {
      const child = document.createElement(tag.localName);
      for (const attr of tag.attributes) child.setAttribute(attr.name, attr.value);
      if (child.localName === "script") child.async = false;
      child.onload = resolve;
      child.onerror = () => reject(new Error("Failed to load " + (child.src || child.href)));
      host.before(child);
    });
  }
  async function loadGroup(assets) {
    const results = await Promise.allSettled(assets.map(load));
    for (const [index, result] of results.entries()) {
      if (result.status !== "rejected") continue;
      if (assets[index].tag.getAttribute("src")?.split("?")[0] === "/assets/bundles/dashboard.js") {
        throw result.reason;
      }
      console.warn(result.reason);
    }
  }
  let activating = false;
  let pendingAction;
  let timer;
  const lifetime = new AbortController();
  const listen = (target, type, handler) => target.addEventListener(type, handler, {signal: lifetime.signal});
  async function activate(after) {
    pendingAction ??= after;
    if (activating) return;
    activating = true;
    lifetime.abort();
    clearTimeout(timer);
    const badge = $("demoBrandBadge");
    badge.textContent = "Loading dashboard...";
    root.setAttribute("aria-busy", "true");
    try {
      const {styles, classic, deferred, modules} = plan();
      await loadGroup(styles);
      await loadGroup([...classic, ...deferred]);
      await loadGroup(modules);
      for (const host of document.querySelectorAll("template[data-fw-runtime]")) host.remove();
      $("fwBootStyle")?.remove();
      $("fwBootDetails")?.remove();
      delete root.dataset.fwBoot;
      root.removeAttribute("aria-busy");
    } catch (error) {
      // Never execute a partial set of classic global declarations twice.
      root.removeAttribute("aria-busy");
      console.error(error);
      const retry = document.createElement("button");
      retry.textContent = "Dashboard load failed. Reload";
      retry.onclick = () => location.reload();
      $("homeCockpit").replaceChildren(retry);
      badge.textContent = "Unavailable";
      return;
    }
    pendingAction?.();
  }
  function navigateHomeTarget(id) {
    void activate(() => window.fwHomeCockpit.navigate(id));
  }
  function click(event) {
    const target = event.target.closest("button");
    if (!target || target.hasAttribute("data-home-nav")) return;
    event.preventDefault();
    if (target.id === "fwBootDetails") {
      void activate(() => $("homeProjects")?.scrollIntoView({block: "nearest"}));
    } else {
      void activate(() => target.click());
    }
  }
  function shortcut(event) {
    if (!(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== "k") return;
    event.preventDefault();
    void activate(() => document.querySelector('[aria-controls="fwCmdPalette"]')?.click());
  }
  const POLL_MS = 5000;
  const TIMEOUT_MS = 12000;
  let reading = false;
  async function refresh() {
    if (reading || activating || document.hidden) return;
    reading = true;
    clearTimeout(timer);
    try {
      const {V1_ROUTES} = await import("/assets/generated/v1-routes.js");
      if (activating) return;
      const read = path => fetch(path, {
        credentials: "same-origin", cache: "no-store", signal: AbortSignal.timeout(TIMEOUT_MS),
      });
      const authorize = response => {
        if (response.status === 401 || response.status === 403) void activate();
        return response;
      };
      const [response, safety] = await Promise.all([
        read(V1_ROUTES.getLive).then(authorize),
        read(V1_ROUTES.getStatus).then(authorize).then(async status => {
          const data = status.ok ? await status.json() : null;
          if (data?.estop?.active === true) void activate();
          return data;
        }),
      ]);
      if (activating) return;
      if (!response.ok) throw new Error("Live data unavailable");
      const data = await response.json();
      if (activating) return;
      if (!data || data.synthetic || data.demo_mode || data.status?.demo_mode || data.estop?.active) {
        return void activate();
      }
      liveFetchErr = null;
      $("demoBrandBadge").textContent = safety?.estop?.active === false ? "LIVE" : "ESTOP unknown";
      $("homeHealth").textContent = "Daemon connected";
      normalizeLiveMeters(data);
      renderHomeCockpit(data);
    } catch (error) {
      if (activating) return;
      liveFetchErr = error;
      $("demoBrandBadge").textContent = "OFFLINE";
      $("homeHealth").textContent = "Disconnected";
      renderHomeCockpit(null);
    } finally {
      reading = false;
      if (!activating && !document.hidden) timer = setTimeout(refresh, POLL_MS);
    }
  }
  // The sidebar logo is hidden until activation. Share the header's copy of the image.
  $("fwSidebarBrandLogo").src = $("fwHeaderBrandLogo").src;
  // Saved destinations, pairing links and demo pages require the full router.
  const saved = window.__fwBootPrefs?.tab;
  if (location.hash || location.search || fwDemoActive() || (saved && !["now", "home"].includes(saved))) {
    void activate();
    return;
  }
  window.__fwFinishBoot();
  const details = document.createElement("button");
  details.type = "button";
  details.id = "fwBootDetails";
  details.textContent = "Full status and pinned projects";
  $("homeCockpitRefreshBtn").after(details);
  listen(document, "click", click);
  listen(document, "keydown", shortcut);
  listen(document, "visibilitychange", refresh);
  listen(window, "online", refresh);
  listen(window, "hashchange", () => { void activate(); });
  renderHomeCockpit(null);
  // Give Now its first render before starting the dashboard's alert and
  // auxiliary pollers. A timer also fires in tabs without animation frames.
  void refresh().then(() => {
    if (!activating) setTimeout(() => void activate(), 1500);
  });
})();
