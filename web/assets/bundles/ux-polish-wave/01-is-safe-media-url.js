(function () {
  // 0. T3-style safe DOM Markdown renderer (paragraphs, bold, italic, inline code, images, thread chips, links, lists, fenced code, sandboxed HTML visuals)
  function isSafeMediaUrl(raw) {
    const u = String(raw || "").trim();
    if (!u || /[\s"'<>`\\\u0000-\u001f]/.test(u)) return false;
    const uploadMatch = /^\/(?:api|v1)\/uploads\/(.+)$/.exec(u);
    if (uploadMatch) {
      return /^att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp|svg|mp4|webm|mov|mp3|wav|ogg|oga|opus|m4a|pdf)$/i.test(uploadMatch[1]);
    }
    const localMatch = /^\/v1\/media\/local\?(.+)$/.exec(u);
    if (localMatch) {
      const m = /^path=([^&#]+)$/.exec(localMatch[1]);
      if (!m) return false;
      let mediaPath = "";
      try { mediaPath = decodeURIComponent(m[1].replace(/\+/g, " ")); } catch (_) { return false; }
      if (!mediaPath || /[\u0000-\u001f]/.test(mediaPath)) return false;
      const norm = mediaPath.replace(/\\/g, "/");
      if (norm.startsWith("//") || norm.split("/").includes("..")) return false;
      return /\.(?:png|jpe?g|gif|webp|svg)$/i.test(norm);
    }
    if (/^data:image\/(?:png|jpeg|jpg|gif|webp);base64,[A-Za-z0-9+/=]+$/i.test(u)) {
      return true;
    }
    return false;
  }

  function isValidThreadLinkId(id) {
    return /^[A-Za-z0-9][A-Za-z0-9._:-]{0,95}$/.test(String(id || ""));
  }

  function createThreadChipEl(label, tid) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "fw-md-thread-chip";
    btn.dataset.fwThreadId = tid;
    btn.title = "Open thread " + tid;
    btn.textContent = label || ("thread:" + tid);
    return btn;
  }

  const PREVIEW_MIN_HEIGHT_PX = 160;
  const PREVIEW_MAX_HEIGHT_PX = 720;

  function clampVisualHeight(raw) {
    const n = Number(raw);
    if (!Number.isFinite(n)) return null;
    return Math.max(PREVIEW_MIN_HEIGHT_PX, Math.min(PREVIEW_MAX_HEIGHT_PX, Math.round(n)));
  }

  function extractVisualSpec(lang, bodyText) {
    const low = String(lang || "").trim().toLowerCase();
    const raw = String(bodyText || "");
    if (
      low === "html-preview" ||
      low === "html-render" ||
      low === "orbis-visual" ||
      low === "orbis_html_preview" ||
      low === "orbis_html_render"
    ) {
      return { html: raw, title: low === "orbis-visual" ? "Orbis Visual" : "HTML Preview", height: null };
    }
    if (low === "html" && /<!--\s*orbis_html_(?:preview|render)\s*-->/i.test(raw)) {
      return { html: raw, title: "HTML Preview", height: null };
    }
    if ((low === "json" || low === "") && (raw.includes("orbis_html_preview") || raw.includes("orbis_html_render"))) {
      try {
        const parsed = JSON.parse(raw.trim());
        if (
          parsed &&
          typeof parsed === "object" &&
          (parsed.orbis_html_preview === true ||
            parsed.type === "orbis_html_preview" ||
            parsed.type === "orbis_html_render") &&
          typeof parsed.html === "string"
        ) {
          return {
            html: parsed.html,
            title: typeof parsed.title === "string" && parsed.title.trim()
              ? parsed.title.trim().slice(0, 80)
              : "HTML Preview",
            height: clampVisualHeight(parsed.height)
          };
        }
      } catch (_) {}
    }
    return null;
  }

  const PREVIEW_HTTP_PAYLOAD_TOO_LARGE = 413;
  const PREVIEW_MAX_INLINE_BYTES = 512 * 1024;
  const PREVIEW_MARKER_PREFIX_RE = /^\s*(?:\uFEFF)?(?:<!--\s*orbis_html_(?:preview|render)\s*-->\s*)+/i;
  const PREVIEW_FULL_DOC_RE = /^\s*(?:\uFEFF)?(?:<!doctype\s+html\b|<html\b)/i;
  const PREVIEW_FRAGMENT_TAG_RE = /^<[a-z][a-z0-9-]*(?:[\s/>]|$)/i;
  const PREVIEW_CSP_META_RE = /<meta\b[^>]*http-equiv\s*=\s*["']?content-security-policy["']?[^>]*>/gi;

  function buildSandboxedSrcdoc(rawHtml) {
    const sandboxCsp =
      "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; " +
      "img-src data:; font-src data:; connect-src 'none'; frame-src 'none'; " +
      "object-src 'none'; base-uri 'none'; form-action 'none';";
    const cspMeta = '<meta http-equiv="Content-Security-Policy" content="' + sandboxCsp + '">';
    const cleaned = String(rawHtml || "").replace(PREVIEW_MARKER_PREFIX_RE, "");
    if (PREVIEW_FULL_DOC_RE.test(cleaned)) {
      if (typeof DOMParser === "function") {
        const doc = new DOMParser().parseFromString(cleaned, "text/html");
        doc.querySelectorAll('base,meta[http-equiv="Content-Security-Policy" i]').forEach((m) => m.remove());
        const meta = doc.createElement("meta");
        meta.setAttribute("http-equiv", "Content-Security-Policy");
        meta.setAttribute("content", sandboxCsp);
        (doc.head || doc.documentElement).prepend(meta);
        return "<!doctype html>" + doc.documentElement.outerHTML;
      }
      return "<!doctype html><html><head>" + cspMeta + "</head><body></body></html>";
    }
    const safeFragment = cleaned.replace(PREVIEW_CSP_META_RE, "").replace(/<base\b[^>]*>/gi, "");
    return (
      "<!doctype html><html><head><meta charset=\"utf-8\">" +
      cspMeta +
      "<style>" +
      "html,body{margin:0;padding:12px;box-sizing:border-box;color-scheme:dark;" +
      "background:#0b1020;color:#e2e8f0;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;font-size:13.5px;line-height:1.45;}" +
      "*{box-sizing:border-box;max-width:100%;}" +
      "</style></head><body>" +
      safeFragment +
      "</body></html>"
    );
  }

  function preparePreviewHtmlForValidation(rawHtml) {
    const cleaned = String(rawHtml || "").replace(PREVIEW_MARKER_PREFIX_RE, "");
    if (PREVIEW_FULL_DOC_RE.test(cleaned)) {
      return cleaned;
    }
    if (PREVIEW_FRAGMENT_TAG_RE.test(cleaned.trim())) {
      return buildSandboxedSrcdoc(cleaned);
    }
    return String(rawHtml || "");
  }

  async function loadSandboxedVisual(card) {
    const iframe = card.querySelector(".fw-visual-iframe");
    const source = card.querySelector(".fw-visual-source code");
    const status = card.querySelector(".fw-visual-status");
    const rawHtml = source.textContent;
    const rawBytes = typeof TextEncoder === "function" ? new TextEncoder().encode(rawHtml).length : rawHtml.length;
    if (rawBytes > PREVIEW_MAX_INLINE_BYTES) {
      status.textContent = "HTML preview exceeds the size limit.";
      return;
    }
    const candidateHtml = preparePreviewHtmlForValidation(rawHtml);
    try {
      let response;
      if (window.fwPrivateFetch) {
        if (!window.fwHtmlPreview) await import("/assets/html_preview_card.js");
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        response = await window.fwPrivateFetch(V1_ROUTES.postPreviewHtmlPrepare, {
          method: "POST", headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ html: candidateHtml, title: card.querySelector(".fw-visual-title").textContent })
        });
      }
      const validateOnly = !response || response.status === 404 || response.status === 501;
      if (validateOnly) {
        const path = "/v1/preview/html/validate";
        const init = {
          method: "POST", credentials: "same-origin",
          headers: { "Content-Type": "text/plain; charset=utf-8" }, body: candidateHtml
        };
        response = window.fwPrivateFetch ? await window.fwPrivateFetch(path, init) : await fetch(path, init);
      }
      const result = await response.json();
      if (response.ok && result.ok === true) {
        if (validateOnly) {
          iframe.srcdoc = window.fwHtmlPreview
            ? window.fwHtmlPreview.buildSandboxedSrcdoc(candidateHtml)
            : buildSandboxedSrcdoc(rawHtml);
        } else if (result.sandbox === "allow-scripts" && window.fwHtmlPreview.locked(result)) {
          iframe.srcdoc = result.srcdoc;
        } else {
          status.textContent = "HTML preview could not be validated.";
          return;
        }
        iframe.hidden = !source.parentElement.hidden;
        status.hidden = true;
        return;
      }
      status.textContent = result.message || (response.status === PREVIEW_HTTP_PAYLOAD_TOO_LARGE
        ? "HTML preview exceeds the size limit."
        : "HTML preview could not be validated.");
    } catch (_) {
      status.textContent = "HTML preview validation is unavailable.";
    }
  }

  function createSandboxedVisualCardEl(spec) {
    const card = document.createElement("div");
    card.className = "fw-visual-card";
    if (window.fwHtmlPreview) window.fwHtmlPreview.render(card, spec);
    else {
      card.textContent = "Loading preview…";
      import("/assets/html_preview_card.js").then(() => window.fwHtmlPreview.render(card, spec))
        .catch(() => { card.textContent = "Preview unavailable."; });
    }
    return card;
  }

  window.__fwIsSafeMediaUrl = isSafeMediaUrl;
  window.__fwIsValidThreadLinkId = isValidThreadLinkId;
  window.__fwExtractVisualSpec = extractVisualSpec;
  window.__fwCreateSandboxedVisualCardEl = createSandboxedVisualCardEl;

  function appendInlineRich(parent, text) {
    const src = String(text || "");
    const localPathSrc = /workspace:\/\/[^)\n]+|/.source + (window.fwRichMarkdown?.LOCAL_PATH_LINK_SOURCE ||
      /(?:file:\/\/\/|[A-Za-z]:[\\/]|%[A-Za-z_][A-Za-z0-9_]*%[\\/]|~[\\/]|\$HOME[\\/]|\.{1,2}[\\/]|\/(?!\/))[^)\n]+/.source);
    const pattern = new RegExp("(" + [
      /`[^`\n]+?`|!\[([^\]\n]*)\]\(([^)\n]+)\)/.source,
      "\\[([^\\]\\n]+)\\]\\((orbis-thread:\\/\\/([A-Za-z0-9][\\w.:-]{0,95})|https?:\\/\\/[^\\s)]+|" + localPathSrc + ")\\)",
      /\*\*[^*\n]+?\*\*|\*[^*\n]+?\*|\bthread:([A-Za-z0-9][\w.:-]{1,95})/.source
    ].join("|") + ")", "g");
    let last = 0, match;
    while ((match = pattern.exec(src)) !== null) {
      if (match.index > last) parent.appendChild(document.createTextNode(src.slice(last, match.index)));
      const token = match[0];
      if (token.startsWith("`") && token.endsWith("`")) {
        const inner = token.slice(1, -1);
        if (window.fwThreadMedia?.standalone(parent, inner)) { last = pattern.lastIndex; continue; }
        const code = document.createElement("code");
        code.textContent = inner;
        parent.appendChild(code);
      } else if (token.startsWith("![")) {
        const alt = match[2] || "";
        const imgUrl = match[3] || "";
        if (window.fwThreadMedia?.append(parent, imgUrl, alt)) { last = pattern.lastIndex; continue; }
        // Daemon media URLs must never bypass authenticated media handling; only inline data: images use raw <img>.
        if (/^data:image\//i.test(imgUrl.trim()) && isSafeMediaUrl(imgUrl)) {
          const fig = document.createElement("span");
          fig.className = "fw-md-media";
          const img = document.createElement("img");
          img.className = "fw-md-img";
          img.src = imgUrl.trim();
          img.alt = alt;
          img.loading = "eager";
          img.decoding = "async";
          img.referrerPolicy = "no-referrer";
          fig.appendChild(img);
          parent.appendChild(fig);
        } else {
          parent.appendChild(document.createTextNode(alt ? ("[image: " + alt + "]") : token));
        }
      } else if (token.startsWith("[") && match[4] && match[5]) {
        const label = match[4];
        const href = match[5];
        if (match[6] && isValidThreadLinkId(match[6])) {
          parent.appendChild(createThreadChipEl(label, match[6]));
        } else if (/^https?:\/\//i.test(href)) {
          const a = document.createElement("a");
          a.href = href;
          a.target = "_blank";
          a.rel = "noopener noreferrer";
          a.textContent = label;
          parent.appendChild(a);
        } else {
          if (window.fwThreadMedia?.append(parent, href, label)) { last = pattern.lastIndex; continue; }
          if (window.fwThreadMedia?.documentLink?.(parent, href, label)) { last = pattern.lastIndex; continue; }
          if (window.fwRichMarkdown?.createPathChipEl) {
            parent.appendChild(window.fwRichMarkdown.createPathChipEl(document, label, href));
          } else {
            const path = document.createElement("code");
            path.className = "fw-md-path-chip";
            path.textContent = label; path.title = href;
            parent.appendChild(path);
          }
        }
      } else if (token.startsWith("**") && token.endsWith("**")) {
        const strong = document.createElement("strong");
        appendInlineRich(strong, token.slice(2, -2));
        parent.appendChild(strong);
      } else if (token.startsWith("*") && token.endsWith("*")) {
        const em = document.createElement("em");
        em.textContent = token.slice(1, -1);
        parent.appendChild(em);
      } else if (match[7]) {
        const rawTid = match[7].replace(/[.,;:!?]+$/, "");
        const trailing = match[7].slice(rawTid.length);
        if (isValidThreadLinkId(rawTid)) {
          parent.appendChild(createThreadChipEl("thread:" + rawTid, rawTid));
          if (trailing) parent.appendChild(document.createTextNode(trailing));
        } else {
          parent.appendChild(document.createTextNode(token));
        }
      } else {
        parent.appendChild(document.createTextNode(token));
      }
      last = pattern.lastIndex;
    }
    if (last < src.length) parent.appendChild(document.createTextNode(src.slice(last)));
  }

  // The lightweight Markdown renderer and the no-asset fallback use plain img tags.
  // Upload links name managed files. Only the media handler serves their bytes.
  function mediaImageSource(url) {
    const upload = /^\/(?:api|v1)\/uploads\/(att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp|svg|mp4|webm|mov|mp3|wav|ogg|oga|opus|m4a|pdf))$/i.exec(url);
    if (!upload) return url;
    const apiVersion = "/v1";
    const path = apiVersion + "/uploads/" + upload[1];
    return window.fwThreadMedia?.localMediaUrl?.(path)
      ?? apiVersion + "/media/local?path=" + encodeURIComponent(path);
  }
  window.__fwMediaImageSource = mediaImageSource;

  function appendChatLine(parent, line, outputPaths) {
    if (outputPaths) line = outputPaths(line);
    if (!window.fwThreadMedia?.standalone(parent, line)) appendInlineRich(parent, line);
  }

  window.fwRenderRichText = function fwRenderRichText(container, rawText) {
    if (!container) return;
    container.replaceChildren();
    const trimmedRaw = String(rawText || "").trim();
    if (trimmedRaw.startsWith("{") && trimmedRaw.endsWith("}") && (trimmedRaw.includes("orbis_html_preview") || trimmedRaw.includes("orbis_html_render"))) {
      const topSpec = extractVisualSpec("json", trimmedRaw);
      if (topSpec) {
        container.appendChild(createSandboxedVisualCardEl(topSpec));
        return;
      }
    }
    const lines = String(rawText || "").replace(/\r\n/g, "\n").split("\n");
    const outputPaths = window.fwThreadMedia?.outputPaths?.();
    let i = 0;
    while (i < lines.length) {
      const line = lines[i];
      if (!line.trim()) { i++; continue; }
      if (line.trim().startsWith("```")) {
        outputPaths?.(null);
        const fenceLang = line.trim().slice(3).trim().split(/\s+/)[0] || "";
        i++;
        const codeLines = [];
        while (i < lines.length && !lines[i].trim().startsWith("```")) {
          codeLines.push(lines[i]);
          i++;
        }
        if (i < lines.length) i++;
        const blockBody = codeLines.join("\n");
        const visualSpec = extractVisualSpec(fenceLang, blockBody);
        if (visualSpec) {
          container.appendChild(createSandboxedVisualCardEl(visualSpec));
        } else if (/^(?:diff|patch|csv|tsv|json|md|markdown)$/i.test(fenceLang) && (window.fwThreadDocuments?.rich || window.fwArtifacts)) {
          window.fwThreadDocuments.mountCard(container, node => {
            if (window.fwArtifacts) window.fwArtifacts.inline(node, fenceLang.toLowerCase(), blockBody);
            else {
              const pre = document.createElement("pre");
              pre.append(Object.assign(document.createElement("code"), { textContent: blockBody }));
              node.append(pre);
            }
          });
        } else {
          const pre = document.createElement("pre");
          const code = document.createElement("code");
          code.textContent = blockBody;
          pre.appendChild(code);
          container.appendChild(pre);
        }
        continue;
      }
      const heading = /^(#{1,3})\s+(.+)$/.exec(line.trim());
      if (heading) {
        outputPaths?.(null);
        const h = document.createElement("h" + heading[1].length);
        appendInlineRich(h, heading[2]);
        container.appendChild(h);
        i++;
        continue;
      }
      if (window.fwRichMarkdown?.isTableStart(lines, i)) {
        const tbl = window.fwRichMarkdown.renderMarkdownTable(lines, i, document, appendInlineRich);
        container.appendChild(tbl.element);
        i = tbl.nextIndex;
        continue;
      }
      if (/^\s*[-*•]\s+/.test(line)) {
        const ul = document.createElement("ul");
        while (i < lines.length && /^\s*[-*•]\s+/.test(lines[i])) {
          const li = document.createElement("li");
          appendChatLine(li, lines[i].replace(/^\s*[-*•]\s+/, ""), outputPaths);
          ul.appendChild(li);
          i++;
        }
        container.appendChild(ul);
        continue;
      }
      if (/^\s*\d+\.\s+/.test(line)) {
        const ol = document.createElement("ol");
        while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
          const li = document.createElement("li");
          appendChatLine(li, lines[i].replace(/^\s*\d+\.\s+/, ""), outputPaths);
          ol.appendChild(li);
          i++;
        }
        container.appendChild(ol);
        continue;
      }
      const paraLines = [];
      while (
        i < lines.length &&
        lines[i].trim() &&
        !lines[i].trim().startsWith("```") &&
        !/^(#{1,3})\s+/.test(lines[i].trim()) &&
        !/^\s*[-*•]\s+/.test(lines[i]) &&
        !/^\s*\d+\.\s+/.test(lines[i]) &&
        !(window.fwRichMarkdown?.isTableStart(lines, i))
      ) {
        paraLines.push(lines[i]);
        i++;
      }
      const p = document.createElement("p");
      paraLines.forEach((pl, idx) => {
        if (idx > 0) p.appendChild(document.createElement("br"));
        appendChatLine(p, pl, outputPaths);
      });
      container.appendChild(p);
    }
  };

  // 1. Delegated interaction handlers for clickable thread chips
  document.addEventListener?.("click", (ev) => {
    // Static cards emitted by renderVisualCardHtml have no module-bound controls.
    const toggle = ev.target?.closest?.(".fw-visual-header .fw-visual-toggle-btn");
    if (toggle) {
      const card = toggle.closest(".fw-visual-card");
      const source = card.querySelector(".fw-visual-source"), frame = card.querySelector("iframe");
      source.hidden = !source.hidden;
      toggle.setAttribute("aria-pressed", String(!source.hidden));
      toggle.textContent = source.hidden ? "View source" : "Show preview";
      frame.hidden = !source.hidden || !frame.hasAttribute("srcdoc");
      if (source.hidden && frame.hidden) loadSandboxedVisual(card);
      return;
    }
    const threadChip = ev.target?.closest?.(".fw-md-thread-chip[data-fw-thread-id]");
    if (threadChip) {
      const tid = String(threadChip.getAttribute("data-fw-thread-id") || "").trim();
      if (!tid || (typeof window.__fwIsValidThreadLinkId === "function" && !window.__fwIsValidThreadLinkId(tid))) return;
      ev.preventDefault();
      if (typeof window.__fwLoadChatThread === "function") window.__fwLoadChatThread(tid);
    }
  });

  // 1. Compact Auto pill: tap on mobile toggles explanation; hover on desktop works via CSS
  const autoWrap = document.getElementById("composerAutoWrap");
  const autoPill = document.getElementById("composerAutoPill");
  if (autoWrap && autoPill) {
    autoPill.addEventListener("click", (e) => {
      e.stopPropagation();
      const next = !autoWrap.classList.contains("is-open");
      autoWrap.classList.toggle("is-open", next);
      autoPill.setAttribute("aria-expanded", String(next));
    });
    document.addEventListener("click", (e) => {
      if (!autoWrap.contains(e.target)) {
        autoWrap.classList.remove("is-open");
        autoPill.setAttribute("aria-expanded", "false");
      }
    });
  }

  // 2. Dismissible Guide button after opening it + always reachable in Settings -> About
  const GUIDE_OPENED_KEY = "fw.guideOpenedOnce";
  const GUIDE_DISMISSED_KEY = "fw.guideBtnDismissed";
  const guideWrap = document.getElementById("headerGuideWrap");
  const guideBtn = document.getElementById("openGlossaryBtn");
  const guideDismissBtn = document.getElementById("dismissGuideHeaderBtn");
  const aboutOpenGuideBtn = document.getElementById("aboutOpenGuideBtn");
  const aboutRestoreGuideBtn = document.getElementById("aboutRestoreGuideBtn");

