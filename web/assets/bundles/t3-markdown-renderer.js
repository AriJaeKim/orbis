
(function () {
  "use strict";
  function escHtml(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }

  // The string renderer cannot attach private thumbnail handlers until the
  // returned markup is mounted. Reconnecting a saved row keeps its image.
  if (window.customElements && !window.customElements.get("fw-local-image")) {
    window.customElements.define("fw-local-image", class extends window.HTMLElement {
      connectedCallback() {
        if (this.querySelector(".fw-media-thumb, .fw-media-retry")) return;
        const path = this.dataset.path;
        if (window.fwThreadMedia?.isT3Attachment?.(path)) {
          const t3Id = path.slice(path.lastIndexOf("/") + 1);
          const scope = this.closest?.(".fw-md, .orch-entry");
          if (scope && Array.from(scope.querySelectorAll("[data-fw-t3-id]")).some(n => n.dataset?.fwT3Id === t3Id)) {
            this.textContent = "";
            return;
          }
        }
        const alt = this.textContent;
        this.textContent = "";
        if (!window.fwThreadMedia?.append(this, path, alt)) this.textContent = alt;
      }
    });
  }

  function renderInline(raw) {
    // Finished markup waits here so that no later pass can read a URL, an
    // attribute or code as Markdown. NUL marks a token, so input may not hold one.
    // Each token also keeps its plain text. Attributes may only use that, never the markup.
    const tokens = [];
    const stash = (html, plain) => "\u0000T" + (tokens.push({ html, plain }) - 1) + "\u0000";
    const expand = (text, form) => text.replace(/\u0000T(\d+)\u0000/g, (_, i) => tokens[Number(i)][form]);
    // Single pass: a label is restored before it is stashed, so stashed markup holds no token.
    const restore = (text) => expand(text, "html");
    const plainText = (text) => expand(text, "plain");
    const hasToken = (text) => text.includes("\u0000");
    const unescHtml = (text) => String(text)
      .replace(/&quot;/g, '"').replace(/&#39;/g, "'")
      .replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");
    const emphasis = (text) => text
      .replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>")
      .replace(/(^|[^*])\*([^*\n]+)\*(?!\*)/g, "$1<em>$2</em>");
    let s = escHtml(raw).replace(/\u0000/g, "")
      .replace(/`([^`\n]+)`/g, (_, code) => stash('<code class="fw-md-code">' + code + '</code>', code));
    // Safe markdown images: allow only /api/uploads/..., https://, and raster data:image/
    s = s.replace(/!\[([^\]]*)\]\(([^)\s]+)\)/g, (whole, rawAlt, url) => {
      if (hasToken(url)) return whole;
      const alt = plainText(rawAlt);
      const unescUrl = unescHtml(url);
      const canPrivate = window.fwThreadMedia?.canRender?.(unescUrl);
      const safeData = /^data:image\/(?:png|jpeg|jpg|gif|webp);base64,[A-Za-z0-9+/=]+$/i.test(unescUrl);
      const ok = canPrivate || safeData || (typeof window.__fwIsSafeMediaUrl === "function" && window.__fwIsSafeMediaUrl(unescUrl));
      if (!ok) return alt ? stash('[image: ' + alt + ']', alt) : '';
      if (!safeData) {
        return stash('<fw-local-image data-path="' + escHtml(unescUrl) + '">' + alt + '</fw-local-image>', alt);
      }
      return stash('<span class="fw-md-media"><img class="fw-md-img" src="' + escHtml(unescUrl) + '" alt="' + alt + '" loading="lazy" referrerpolicy="no-referrer"></span>', alt);
    });
    // Markdown links: orbis-thread:// chips, file:// pills, and https links
    s = s.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (whole, label, href) => {
      // A code span or image inside the target is markup, so this is not a link.
      if (hasToken(href)) return whole;
      const rawHref = unescHtml(href);
      const safeHref = escHtml(rawHref);
      if (window.fwThreadMedia?.isT3Attachment?.(rawHref)) {
        return stash('<fw-local-image data-path="' + safeHref + '">' + restore(label) + '</fw-local-image>', plainText(label));
      }
      const link = (tag, attrs) => stash('<' + tag + ' ' + attrs + '>' + restore(emphasis(label)) + '</' + tag + '>', plainText(label));
      const threadMatch = /^orbis-thread:\/\/([A-Za-z0-9][A-Za-z0-9._:-]{0,95})$/.exec(rawHref);
      if (threadMatch) {
        const tid = threadMatch[1];
        return link('button', 'type="button" class="fw-md-thread-chip" data-fw-thread-id="' + escHtml(tid) + '" title="Open thread ' + escHtml(tid) + '"');
      }
      if (window.fwThreadMedia?.parseDocument?.(rawHref)) {
        return link('button', 'type="button" class="fw-md-file-chip" data-fw-doc="' + safeHref + '"');
      }
      if (/^file:\/\//i.test(rawHref)) {
        return link('span', 'class="fw-md-file-chip" title="' + safeHref + '"');
      }
      if (/^https?:\/\//i.test(rawHref)) {
        return link('a', 'class="fw-md-link" href="' + safeHref + '" target="_blank" rel="noopener noreferrer"');
      }
      return link('span', 'class="fw-md-file-chip"');
    });
    // Bare inline thread:<id> clickable chips. Links and images are tokens by now.
    s = s.replace(/\bthread:([A-Za-z0-9][A-Za-z0-9._:-]{1,95})/g, (whole, rawTid) => {
      const tid = rawTid.replace(/[.,;:!?]+$/, "");
      const trail = rawTid.slice(tid.length);
      if (!tid) return whole;
      const chip = '<button type="button" class="fw-md-thread-chip" data-fw-thread-id="' + escHtml(tid) +
        '" title="Open thread ' + escHtml(tid) + '">thread:' + escHtml(tid) + '</button>';
      return stash(chip, "thread:" + tid) + trail;
    });
    return restore(emphasis(s));
  }

  function renderVisualCardHtml(spec) {
    const title = escHtml(spec.title || "HTML Preview");
    const heightNum = Number(spec.height);
    const heightAttr = Number.isFinite(heightNum)
      ? ' style="height:' + Math.max(160, Math.min(720, Math.round(heightNum))) + 'px"'
      : "";
    return (
      '<div class="fw-visual-card">' +
      '<div class="fw-visual-header">' +
      '<div class="fw-visual-header-left"><span class="fw-visual-title">' + title + '</span><span class="fw-visual-badge">Sandboxed</span></div>' +
      '<button type="button" class="fw-visual-toggle-btn" aria-pressed="false">View source</button>' +
      '</div>' +
      '<p class="fw-visual-status" role="status">Checking HTML preview...</p>' +
      '<iframe class="fw-visual-iframe" sandbox="allow-scripts" referrerpolicy="no-referrer" loading="lazy" title="' + title + '"' + heightAttr + ' hidden></iframe>' +
      '<pre class="fw-visual-source" hidden><code>' + escHtml(spec.html || "") + '</code></pre>' +
      '</div>'
    );
  }

  function renderFwMarkdown(text) {
    const src = String(text == null ? "" : text).replace(/\r\n/g, "\n");
    const trimmed = src.trim();
    if (trimmed.startsWith("{") && trimmed.endsWith("}") && (trimmed.includes("orbis_html_preview") || trimmed.includes("orbis_html_render")) && typeof window.__fwExtractVisualSpec === "function") {
      const topSpec = window.__fwExtractVisualSpec("json", trimmed);
      if (topSpec) return renderVisualCardHtml(topSpec);
    }
    const blocks = [];
    const fenceRe = /```([a-zA-Z0-9_-]*)\n([\s\S]*?)```/g;
    let lastIdx = 0;
    let match;
    while ((match = fenceRe.exec(src)) !== null) {
      if (match.index > lastIdx) blocks.push({ type: "md", text: src.slice(lastIdx, match.index) });
      blocks.push({ type: "code", lang: match[1] || "", text: match[2] });
      lastIdx = fenceRe.lastIndex;
    }
    if (lastIdx < src.length) blocks.push({ type: "md", text: src.slice(lastIdx) });

    return blocks.map((blk) => {
      if (blk.type === "code") {
        const bodyText = blk.text.replace(/\n$/, "");
        const spec = typeof window.__fwExtractVisualSpec === "function"
          ? window.__fwExtractVisualSpec(blk.lang, bodyText)
          : null;
        if (spec) return renderVisualCardHtml(spec);
        return '<pre class="fw-md-pre"><code>' + escHtml(bodyText) + '</code></pre>';
      }
      const lines = blk.text.split("\n");
      const out = [];
      let listTag = null;
      let para = [];

      function flushPara() {
        if (!para.length) return;
        out.push("<p>" + para.map(renderInline).join("<br>") + "</p>");
        para = [];
      }
      function closeList() {
        if (!listTag) return;
        out.push("</" + listTag + ">");
        listTag = null;
      }

      for (const rawLine of lines) {
        const line = rawLine.trim();
        if (!line) {
          flushPara();
          closeList();
          continue;
        }
        const hm = line.match(/^(#{1,3})\s+(.+)$/);
        if (hm) {
          flushPara();
          closeList();
          const lvl = hm[1].length;
          out.push("<h" + lvl + ">" + renderInline(hm[2]) + "</h" + lvl + ">");
          continue;
        }
        const ulm = line.match(/^[-*•]\s+(.+)$/);
        if (ulm) {
          flushPara();
          if (listTag !== "ul") { closeList(); out.push("<ul>"); listTag = "ul"; }
          out.push("<li>" + renderInline(ulm[1]) + "</li>");
          continue;
        }
        const olm = line.match(/^\d+[.)]\s+(.+)$/);
        if (olm) {
          flushPara();
          if (listTag !== "ol") { closeList(); out.push("<ol>"); listTag = "ol"; }
          out.push("<li>" + renderInline(olm[1]) + "</li>");
          continue;
        }
        closeList();
        para.push(line);
      }
      flushPara();
      closeList();
      return out.join("");
    }).join("");
  }

  window.renderFwMarkdown = renderFwMarkdown;
})();
