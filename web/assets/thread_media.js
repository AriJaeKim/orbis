// Authenticated local raster images only. Never navigate to a filesystem URL.
(function () {
  "use strict";
  const MEDIA_PATH = "/v1" + "/media/local?path=";
  const IMAGE = /\.(?:png|jpe?g|gif|webp)$/i;
  function localPath(raw) {
    let path = raw;
    if (/^file:\/\/\//i.test(path)) {
      try { path = decodeURIComponent(path.slice("file://".length)); }
      catch { return null; }
      path = path.replace(/^\/(?=[a-z]:\/)/i, "");
    }
    if (!/^(?:[a-z]:[\\/]|\/(?![\\/]))/i.test(path) || !IMAGE.test(path)
        || /[\x00-\x1f]/.test(path) || path.split(/[\\/]/).includes("..")
        || /^\/(?:api|v1)\//.test(path)) return null;
    return path;
  }

  function zoom(button, image) {
    const dialog = document.createElement("dialog");
    dialog.className = "fw-media-zoom";
    dialog.setAttribute("aria-label", image.alt || "Image preview");
    const close = document.createElement("button");
    close.type = "button";
    close.textContent = "Close";
    close.className = "mini-btn";
    close.addEventListener("click", () => dialog.close());
    dialog.addEventListener("click", event => { if (event.target === dialog) dialog.close(); });
    dialog.addEventListener("close", () => {
      button.append(image);
      dialog.remove();
      button.focus();
    }, { once: true });
    dialog.append(close, image);
    document.body.append(dialog);
    dialog.showModal();
  }

  function append(parent, raw, alt) {
    const path = localPath(raw);
    if (!path) return false;
    const url = MEDIA_PATH + encodeURIComponent(path);
    const button = document.createElement("button");
    button.type = "button";
    button.className = "fw-media-thumb";
    button.setAttribute("aria-label", "Enlarge " + (alt || "image"));
    const image = document.createElement("img");
    image.alt = alt || "Local image";
    image.loading = "lazy";
    image.referrerPolicy = "no-referrer";
    // Native lazy loading uses the same-origin session. A private listener
    // may require the connected bearer instead, never a credential in the URL.
    const unavailable = () => button.replaceWith(document.createTextNode("[image unavailable: " + image.alt + "]"));
    image.addEventListener("error", async () => {
      try {
        const response = await fwPrivateFetch(url);
        if (!response.ok) return unavailable();
        const blob = URL.createObjectURL(await response.blob());
        const release = () => URL.revokeObjectURL(blob);
        image.addEventListener("load", release, { once: true });
        image.addEventListener("error", () => { release(); unavailable(); }, { once: true });
        image.loading = "eager";
        image.src = blob;
      } catch { unavailable(); }
    }, { once: true });
    image.src = url;
    button.append(image);
    button.addEventListener("click", () => zoom(button, image));
    parent.appendChild(button);
    return true;
  }
  window.fwThreadMedia = Object.freeze({ append });
})();
