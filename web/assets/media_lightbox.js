(() => {
  "use strict";
  const active = new WeakSet();
  function open(button, image, url, name) {
    const { miniButton, previewDialog, showPreview, downloadButton } = window.fwThreadDocuments;
    const root = button.closest(".orch-entry, article, .fw-md") || button.parentNode;
    const items = [...root.querySelectorAll(".fw-media-thumb")].filter(b => b.fwMedia?.image.src);
    if (!items.includes(button)) items.push(button);
    let index = items.indexOf(button), scale, x, y;
    const pointers = new Map();
    const dialog = previewDialog("Image viewer");
    const bar = document.createElement("div"), stage = document.createElement("div");
    bar.className = "fw-card-tools";
    stage.className = "fw-lightbox-stage";
    const view = document.createElement("img");
    view.draggable = false;
    view.referrerPolicy = "no-referrer";
    stage.append(view);
    dialog.append(bar, stage);
    function action(label, fn) {
      const b = miniButton(label);
      b.addEventListener("click", fn);
      bar.append(b);
      return b;
    }
    const caption = document.createElement("strong");
    bar.append(caption);
    function transform(next) {
      scale = Math.max(.5, Math.min(4, next));
      view.style.transform = 'translate(' + x + 'px,' + y + 'px) scale(' + scale + ')';
      reset.textContent = Math.round(scale * 100) + "% · Fit";
    }
    function fit() { x = y = 0; pointers.clear(); transform(1); }
    function move(step) {
      active.delete(items[index]);
      index = (index + step + items.length) % items.length;
      active.add(items[index]);
      const item = items[index].fwMedia || { image, url, name };
      const title = item.name.split(/[\\/]/).pop();
      caption.textContent = title;
      view.alt = item.image.alt;
      view.onload = () => {
        caption.textContent = title + " · " + view.naturalWidth + " × " + view.naturalHeight;
      };
      view.src = item.image.src;
      const nextDownload = downloadButton(item.url, title, /\.[^.]+$/);
      download.replaceWith(nextDownload);
      download = nextDownload;
      copy.textContent = /\.svg$/i.test(title) ? "Copy SVG source" : "Copy image";
      fit();
    }
    if (items.length > 1) {
      action("← Previous", () => move(-1));
      action("Next →", () => move(1));
    }
    action("−", () => transform(scale - .25));
    const reset = action("Fit", fit);
    action("+", () => transform(scale + .25));
    action("1:1", () => { fit(); transform(view.naturalWidth / (view.clientWidth || 1) || 1); });
    const copy = action("Copy image", async () => {
      const item = items[index].fwMedia || { name, url };
      try {
        if (/\.svg$/i.test(item.name)) {
          const res = await window.fwPrivateFetch(item.url, { cache: "no-store" });
          if (!res.ok || !/^image\/svg\+xml(?:;|$)/i.test(res.headers.get("Content-Type"))) throw Error();
          await navigator.clipboard.writeText(await res.text());
        } else {
          const canvas = document.createElement("canvas");
          if (!view.naturalWidth || view.naturalWidth * view.naturalHeight > 32000000) throw Error();
          canvas.width = view.naturalWidth;
          canvas.height = view.naturalHeight;
          canvas.getContext("2d").drawImage(view, 0, 0);
          const png = await new Promise(resolve => canvas.toBlob(resolve, "image/png"));
          await navigator.clipboard.write([new ClipboardItem({ "image/png": png })]);
        }
        copy.textContent = "Copied";
      } catch { copy.textContent = "Retry copy"; }
    });
    let download = document.createElement("span");
    bar.append(download);
    stage.addEventListener("wheel", e => {
      e.preventDefault();
      transform(scale - Math.sign(e.deltaY) * .25);
    }, { passive: false });
    stage.ondblclick = () => scale === 1 ? transform(2) : fit();
    dialog.onclick = e => { if (e.target === dialog) dialog.close(); };
    function distance() {
      const [a, b] = pointers.values();
      return Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
    }
    stage.onpointerdown = e => {
      if (pointers.size >= 2) return;
      stage.setPointerCapture(e.pointerId);
      pointers.set(e.pointerId, e);
    };
    stage.onpointermove = e => {
      const last = pointers.get(e.pointerId);
      if (!last) return;
      const before = pointers.size === 2 && distance();
      pointers.set(e.pointerId, e);
      if (before) return transform(scale * distance() / before);
      x += e.clientX - last.clientX;
      y += e.clientY - last.clientY;
      transform(scale);
    };
    stage.onlostpointercapture = stage.onpointerup = stage.onpointercancel = e => pointers.delete(e.pointerId);
    dialog.onkeydown = e => {
      const fn = new Map([["ArrowLeft", () => move(-1)], ["ArrowRight", () => move(1)],
        ["=", () => transform(scale + .25)], ["+", () => transform(scale + .25)], ["-", () => transform(scale - .25)],
        ["0", fit], ["Escape", () => dialog.close()]]).get(e.key);
      if (fn) { e.preventDefault(); fn(); }
    };
    move(0);
    showPreview(button, dialog, () => { active.delete(items[index]); view.removeAttribute("src"); });
  }
  window.fwLightbox = { open, active: node => active.has(node) };
})();
