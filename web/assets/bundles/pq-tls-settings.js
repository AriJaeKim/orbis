
(() => {
  const mode = document.getElementById("pqTlsMode");
  const status = document.getElementById("pqTlsStatus");
  const group = document.getElementById("pqTlsGroup");
  if (!mode || !status || !group) return;
  let saved = "";
  mode.selectedIndex = -1;
  function display(value) {
    group.textContent = ["X25519MLKEM768", "X25519", "secp256r1"].includes(value) ? value : "Unknown";
  }
  window.addEventListener("fw:live-connected", event => display(event.detail?.tls_group));
  window.addEventListener("fw:live-disconnected", () => display(null));
  async function sync(next) {
    mode.disabled = true;
    status.textContent = next ? "Saving..." : "Loading...";
    try {
      const response = await fetch("/v1/toggles", {
        cache: "no-store",
        ...(next ? { method: "POST", headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ pq_tls: next }) } : {})
      });
      if (!response.ok) throw Error();
      const data = await response.json();
      const value = data.toggles?.pq_tls;
      if (![...mode.options].some(option => option.value === value) || (next && value !== next)) throw Error();
      saved = value;
      display(data.tls_group);
      status.textContent = next ? "Saved for new connections." : "";
    } catch {
      display(null);
      status.textContent = next ? "Save unconfirmed. Reload to check the current policy." : "TLS policy unavailable.";
    } finally {
      mode.value = saved;
      mode.disabled = !saved;
    }
  }
  mode.addEventListener("change", () => sync(mode.value));
  sync();
})();
