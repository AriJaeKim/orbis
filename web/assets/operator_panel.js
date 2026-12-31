/* Shared request and lifecycle for the two live Settings monitors. */
(function (host) {
  "use strict";
  const REFRESH_MS = 30_000;
  function el(tag, text, className) {
    const node = document.createElement(tag);
    if (text != null) node.textContent = text;
    if (className) node.className = className;
    return node;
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
    if (!response.ok || !data || typeof data !== "object" || data.error) {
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
    if (!root) return;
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
    root.addEventListener("toggle", () => {
      host.clearInterval(timer);
      if (!root.open) return;
      run(refresh);
      timer = host.setInterval(() => {
        if (!document.hidden && root.getClientRects().length && !content.contains(document.activeElement)) {
          run(refresh, true);
        }
      }, REFRESH_MS);
    });
  }
  function prWatchBody(url) {
    const id = host.__fwActiveChatThreadId;
    return typeof id === "string" && id !== "subs-console" && /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/.test(id)
      ? {url, thread_id: id} : {url};
  }
  host.FWOperatorPanel = {el, button, request, mount, prWatchBody};
})(window);
