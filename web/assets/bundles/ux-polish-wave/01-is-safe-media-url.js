(function () {
  // 0. T3-style safe DOM Markdown renderer (paragraphs, bold, italic, inline code, images, thread chips, links, lists, fenced code, sandboxed HTML visuals)
  function isSafeMediaUrl(raw) {
    const u = String(raw || "").trim();
    if (!u || /[\s"'<>`\\\u0000-\u001f]/.test(u)) return false;
    const uploadMatch = /^\/(?:api|v1)\/uploads\/(.+)$/.exec(u);
    if (uploadMatch) {
      return /^att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp)$/i.test(uploadMatch[1]);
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
    const localPathSrc = window.fwRichMarkdown?.LOCAL_PATH_LINK_SOURCE || /(?:file:\/\/\/|[A-Za-z]:[\\/]|%[A-Za-z_][A-Za-z0-9_]*%[\\/]|~[\\/]|\$HOME[\\/]|\.{1,2}[\\/]|\/(?!\/))[^)\n]+/.source;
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
    const upload = /^\/(?:api|v1)\/uploads\/(att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp))$/i.exec(url);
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
        } else if (/^(?:diff|patch|csv|tsv|json|md|markdown)$/i.test(fenceLang) && window.fwThreadDocuments) {
          window.fwThreadDocuments.mountCard(container, node =>
            window.fwArtifacts.inline(node, fenceLang.toLowerCase(), blockBody));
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

