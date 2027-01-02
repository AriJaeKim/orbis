/* Shared request and lifecycle for the two live Settings monitors. */
(function (host) {
  "use strict";
  const REFRESH_MS = 30_000;
  // Only the registered element's own attributes or immediate children. No
  // body-wide subtree scans. Batch each listener once per delivery.
  const scopes = new Map();
  let observer;
  function observe(target, options, listener) {
    if (!target || typeof host.MutationObserver !== "function") return () => {};
    observer ??= new host.MutationObserver(records => {
      const pending = new Set();
      for (const record of records) {
        for (const { options, listener } of scopes.get(record.target) || []) {
          if (record.type === "childList" ? options.childList : options.attributeFilter?.includes(record.attributeName)) {
            pending.add(listener);
          }
        }
      }
      for (const notify of pending) notify();
    });
    function bind(node, entries) {
      const attributeFilter = [...new Set(entries.flatMap(entry => entry.options.attributeFilter || []))];
      const config = { childList: entries.some(entry => entry.options.childList) };
      if (attributeFilter.length) config.attributeFilter = attributeFilter;
      observer.observe(node, config);
    }
    const entry = { options, listener };
    const entries = scopes.get(target) || [];
    entries.push(entry);
    scopes.set(target, entries);
    bind(target, entries);
    return () => {
      const index = entries.indexOf(entry);
      if (index < 0) return;
      entries.splice(index, 1);
      if (!entries.length) scopes.delete(target);
      observer.disconnect();
      scopes.forEach((remaining, node) => bind(node, remaining));
    };
  }
  function el(tag, text, className) {
    const fn = (typeof window !== "undefined" && window.fwElTextClass) || host.fwElTextClass;
    return typeof fn === "function"
      ? fn(tag, text, className)
      : Object.assign(document.createElement(tag), text != null ? { textContent: String(text) } : null, className ? { className } : null);
  }
  function button(label, action) {
    const node = el("button", label, "tool-btn");
    node.type = "button";
    node.addEventListener("click", action);
    return node;
  }
  async function request(path, method = "GET", payload, signal) {
    const options = {method, credentials: "same-origin", cache: "no-store", redirect: "error"};
    if (signal) options.signal = signal;
    if (payload !== undefined) {
      options.headers = {"Content-Type": "application/json"};
      options.body = JSON.stringify(payload);
    }
    const response = await (host.fwPrivateFetch || host.fetch).call(host, path, options);
    const data = await response.json().catch(() => null);
    if (!response.ok || !data || typeof data !== "object" || Array.isArray(data) || data.error) {
      if (data?.error?.code === "pr_watch_unavailable") {
        throw new Error("PR watching is unavailable. Open Settings → PR Watch & CI Logs on the primary daemon.");
      }
      throw new Error("HTTP " + response.status + " · " +
        (data?.error?.message || data?.error?.code || data?.error || "Invalid daemon response"));
    }
    return data;
  }
  function mount(id, setup) {
    const root = document.getElementById(id);
    if (!root || root.dataset.operatorMounted) return;
    root.dataset.operatorMounted = "1";
    const status = el("div", "", "setting-desc");
    status.setAttribute("role", "status");
    const content = el("div");
    const controls = el("fieldset");
    const reload = button("Refresh", () => run(refresh));
    controls.append(reload, content);
    root.append(status, controls);
    let timer;
    async function run(action, background = false) {
      if (controls.disabled) return;
      controls.disabled = true;
      if (!background) status.textContent = "Working…";
      try {
        const message = await action();
        if (!background || status.dataset.failed) status.textContent = message || "Updated";
        delete status.dataset.failed;
      } catch (error) {
        status.dataset.failed = "true";
        status.textContent = error.message || "Request failed";
      } finally {
        controls.disabled = false;
      }
    }
    let load;
    async function refresh() {
      load ??= await setup(content, run);
      return load();
    }
    function syncTimer(event) {
      host.clearInterval(timer);
      if (!root.open || document.hidden || !root.isConnected) return;
      const resume = event.type === "visibilitychange";
      if (!resume || (root.getClientRects().length && !content.contains(document.activeElement))) run(refresh, resume);
      timer = host.setInterval(() => {
        if (!document.hidden && root.getClientRects().length && !content.contains(document.activeElement)) {
          run(refresh, true);
        }
      }, REFRESH_MS);
    }
    root.addEventListener("toggle", syncTimer);
    document.addEventListener("visibilitychange", syncTimer);
  }
  function prWatchBody(url) {
    const id = host.__fwActiveChatThreadId;
    return typeof id === "string" && id !== "subs-console" && /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(id)
      ? {url, thread_id: id} : {url};
  }
  host.FWOperatorPanel = {el, button, request, mount, observe, prWatchBody};
})(window);
