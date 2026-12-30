(() => {
  "use strict";
  const { miniButton } = window.fwThreadDocuments;
  async function file(url, type, signal) {
    const response = await window.fwPrivateFetch(url, { cache: "no-store", signal });
    if (!response.ok) throw await window.fwArtifacts.refusal(response);
    const blob = await response.blob();
    if (type.endsWith("/") ? !blob.type.startsWith(type) : blob.type.split(";")[0] !== type) throw Error();
    return URL.createObjectURL(blob);
  }

  async function previewPdf(button, url, status) {
    button.disabled = true;
    try {
      const src = await file(url, "application/pdf");
      if (!button.isConnected) return URL.revokeObjectURL(src);
      // noopener can return null even for an opened tab. Keep Download available either way.
      setTimeout(() => URL.revokeObjectURL(src), 60000);
      status.textContent = window.open(src, "_blank", "noopener,noreferrer")
        ? "" : "If the PDF did not open, choose Download.";
    } catch (error) { status.textContent = error.reason || "PDF unavailable. Try Download."; }
    finally { button.disabled = false; }
  }

  async function render(parent, path) {
    const kind = /\.pdf$/i.test(path) ? "pdf" : /\.(mp4|webm|mov)$/i.test(path) ? "video" : "audio";
    const name = path.split(/[\\/]/).pop();
    const { card, body, tools, meta, status } = window.fwArtifacts.shell(parent, kind, name);
    const url = window.fwThreadMedia.localMediaUrl(path);
    const download = miniButton("Download");
    tools.append(download);
    download.onclick = async () => {
      try {
        const src = await file(url + "&download=1", kind === "pdf" ? "application/pdf" : kind + "/");
        window.fwArtifacts.download(src, name);
      } catch (error) { status.textContent = error.reason || "Download unavailable."; }
    };
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const res = await window.fwPrivateFetch(V1_ROUTES.getMediaProbe + "?path=" + encodeURIComponent(path));
      if (!res.ok) throw await window.fwArtifacts.refusal(res);
      const info = await res.json();
      if (!info.ok || info.kind !== kind || info.previewable === false) throw window.fwArtifacts.reason(info);
      const size = info.bytes > 0 ? info.bytes.toLocaleString() + " B" : "—";
      const seconds = info.duration_ms > 0 ? Math.ceil(info.duration_ms / 1000) : null;
      const time = seconds ? Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0") : "—";
      meta.textContent = size + " · " + (kind === "pdf" ? (info.page_count || "—") + " pages" : time);
      if (kind === "pdf") {
        const preview = miniButton("Preview PDF");
        preview.onclick = () => previewPdf(preview, url, status);
        body.append(preview);
        return;
      }
      const player = document.createElement(kind);
      player.controls = true;
      player.preload = "metadata";
      player.setAttribute("playsinline", "");
      const retry = miniButton("Retry");
      retry.hidden = true;
      body.append(player, retry);
      let controller, blob;
      const observer = new MutationObserver(() => {
        if (!card.isConnected) stop();
      });
      function stop() {
        observer.disconnect();
        controller?.abort();
        controller = null;
        player.onerror = null;
        if (player.hasAttribute("src")) {
          player.removeAttribute("src");
          player.load();
        }
        if (blob) URL.revokeObjectURL(blob);
        blob = null;
        retry.hidden = true;
        status.textContent = "";
      }
      async function start() {
        if (!card.isConnected || !card.open || controller) return;
        retry.hidden = true;
        status.textContent = "";
        const current = controller = new AbortController();
        observer.observe(document.body, { childList: true, subtree: true });
        function failed(error) {
          if (current.signal.aborted) return;
          stop();
          status.textContent = error.reason || "Playback unavailable. Try Download.";
          retry.hidden = false;
        }
        player.onerror = failed;
        try {
          if (window.fwPrivateFetch?.hasBearer?.()) {
            const src = await file(url, kind + "/", current.signal);
            if (current.signal.aborted || !card.open || !card.isConnected) return URL.revokeObjectURL(src);
            blob = src;
          }
          player.src = blob || url;
        } catch (error) { failed(error); }
      }
      retry.onclick = start;
      card.addEventListener("toggle", () => card.open ? start() : stop());
      card.open = kind === "audio" || (info.bytes <= 16 * 1024 * 1024 &&
        (parent.closest("article, .orch-entry, .fw-md") || parent.parentNode || parent)
          .querySelectorAll("video").length === 1);
      start();
    } catch (error) { status.textContent = error.reason || "Media unavailable or blocked by file policy."; }
  }
  window.fwPlayers = { render };
})();
