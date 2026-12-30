(() => {
  "use strict";
  const { miniButton, previewDialog, showPreview } = window.fwThreadDocuments;
  async function file(url, type) {
    const response = await window.fwPrivateFetch(url, { cache: "no-store" });
    if (!response.ok) throw Error();
    const blob = await response.blob();
    if (!blob.type.startsWith(type)) throw Error();
    return URL.createObjectURL(blob);
  }

  async function previewPdf(button, url, name, status) {
    button.disabled = true;
    try {
      const src = await file(url, "application/pdf");
      if (!button.isConnected) return URL.revokeObjectURL(src);
      const dialog = previewDialog(name);
      const frame = document.createElement("iframe");
      frame.setAttribute("sandbox", "");
      frame.referrerPolicy = "no-referrer";
      frame.title = name;
      frame.className = "fw-pdf";
      frame.src = src;
      dialog.append(frame);
      showPreview(button, dialog, () => URL.revokeObjectURL(src));
    } catch { status.textContent = "PDF unavailable. Try Download."; }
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
        const link = document.createElement("a");
        link.download = name;
        link.href = await file(url + "&download=1", kind === "pdf" ? "application/pdf" : kind + "/");
        link.click();
        setTimeout(() => URL.revokeObjectURL(link.href), 60000);
      } catch { status.textContent = "Download unavailable."; }
    };
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const res = await window.fwPrivateFetch(V1_ROUTES.getMediaProbe + "?path=" + encodeURIComponent(path));
      const info = await res.json();
      if (!res.ok || !info.ok || info.kind !== kind || info.previewable === false) throw Error();
      const size = info.bytes > 0 ? info.bytes.toLocaleString() + " B" : "—";
      const seconds = info.duration_ms > 0 ? Math.ceil(info.duration_ms / 1000) : null;
      const time = seconds ? Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0") : "—";
      meta.textContent = size + " · " + (kind === "pdf" ? (info.page_count || "—") + " pages" : time);
      if (kind === "pdf") {
        const preview = miniButton("Preview PDF");
        preview.onclick = () => previewPdf(preview, url, name, status);
        body.append(preview);
        return;
      }
      const player = document.createElement(kind);
      player.controls = true;
      player.preload = "metadata";
      player.setAttribute("playsinline", "");
      player.onerror = () => { status.textContent = "Playback unavailable. Try Download."; };
      player.src = url;
      body.append(player);
      card.open = kind === "audio" || (info.bytes <= 16 * 1024 * 1024 &&
        (parent.closest("article, .orch-entry, .fw-md") || parent.parentNode || parent)
          .querySelectorAll("video").length === 1);
      card.addEventListener("toggle", () => { if (!card.open && !player.paused) player.pause(); });
    } catch { status.textContent = "Media unavailable or blocked by file policy."; }
  }
  window.fwPlayers = { render };
})();
