// Names the computer each thread or run is on. Peer rows carry host_name from the daemon.
// Rows created in this page before the first reply fall back to this computer's own name.
(() => {
  const text = value => typeof value === "string" ? value.trim() : "";
  const short = value => /^[\d.:[\]]+$/.test(text(value)) ? text(value) : text(value).split(".")[0];
  const esc = value => value.replace(/[&<>"']/g, c => "&#" + c.charCodeAt(0) + ";");
  const idOf = row => String(row.thread_id || row.id || "");
  let local = "";

  /** The daemon stamps its own name on native threads, so the first one names this computer. */
  function learn(rows) {
    const own = (rows || []).find(row => row && text(row.host_name) && !row.target_node && !row.remote_id
      && !idOf(row).startsWith("delegate:"));
    if (own) local = text(own.host_name);
  }

  function name(row) {
    if (!row) return "";
    return text(row.host_name) || text(row._t3Thread?.host_name) || short(row.target_node) || local;
  }

  function html(row) {
    const host = esc(name(row));
    return host && '<span class="tag fw-host-tag" title="Runs on ' + host + '">' + host + "</span>";
  }

  function node(row) {
    const host = name(row);
    if (!host) return null;
    const badge = document.createElement("span");
    badge.className = "tag fw-host-tag";
    badge.title = "Runs on " + host;
    badge.textContent = host;
    return badge;
  }

  /** Label the open thread's header. */
  function header(id) {
    const badge = document.getElementById("orchHost");
    if (!badge) return;
    const wanted = String(id || "");
    const bare = wanted.replace(/^delegate:/, "");
    const row = [...(window.__fwAllThreads || []), ...(window.__fwAllDelegates || [])]
      .find(item => item && [wanted, bare].includes(idOf(item)));
    const host = wanted ? name(row || {}) : "";
    badge.hidden = !host;
    if (badge.textContent !== host) badge.textContent = host;
    badge.title = host && "Runs on " + host;
  }

  window.fwHost = { learn, name, html, node, header };
})();
