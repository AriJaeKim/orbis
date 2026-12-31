    return Object.freeze({
      zoomIn,
      zoomOut,
      fitAll,
      reset,
      setTransform,
      getTransform,
      destroy() {
        if (destroyed) return;
        destroyed = true;
        clearGestureState();
        touchPointers.clear();
        svgOrWrapEl.classList.remove("fw-vp-pz-host");
        svgOrWrapEl.removeEventListener("pointerdown", onPointerDown);
        svgOrWrapEl.removeEventListener("pointermove", onPointerMove);
        svgOrWrapEl.removeEventListener("pointerup", onPointerUpOrCancel);
        svgOrWrapEl.removeEventListener("pointercancel", onPointerUpOrCancel);
        svgOrWrapEl.removeEventListener("wheel", onWheel);
        svgOrWrapEl.removeEventListener("dblclick", onDblClick);
      }
    });
  }

  // =========================================================================
  // 3. RAG Server Directory Explorer
  // =========================================================================

  function makeIcon(kind) {
    if (kind === "chevron") {
      const svg = svgEl("svg", { viewBox: "0 0 16 16", fill: "none", class: "fw-vp-rag-chevron", "aria-hidden": "true" });
      svg.appendChild(svgEl("path", {
        d: "M6 3.5L10.5 8L6 12.5",
        stroke: "currentColor",
        "stroke-width": "1.6",
        "stroke-linecap": "round",
        "stroke-linejoin": "round"
      }));
      return svg;
    }
    if (kind === "folder") {
      const svg = svgEl("svg", { viewBox: "0 0 16 16", fill: "none", class: "fw-vp-rag-ico fw-vp-rag-ico-folder", "aria-hidden": "true" });
      svg.appendChild(svgEl("path", {
        d: "M2 4.25C2 3.56 2.56 3 3.25 3H6.1c.36 0 .7.16.93.43l.82.97c.23.27.57.43.93.43h3.97c.69 0 1.25.56 1.25 1.25v5.67c0 .69-.56 1.25-1.25 1.25H3.25C2.56 13 2 12.44 2 11.75V4.25Z",
        stroke: "currentColor",
        "stroke-width": "1.35",
        fill: "rgba(56, 189, 248, 0.14)"
      }));
      return svg;
    }
    if (kind === "search") {
      const svg = svgEl("svg", { viewBox: "0 0 16 16", fill: "none", class: "fw-vp-rag-search-ico", "aria-hidden": "true" });
      svg.appendChild(svgEl("circle", { cx: "7.2", cy: "7.2", r: "4.4", stroke: "currentColor", "stroke-width": "1.4" }));
      svg.appendChild(svgEl("path", { d: "M10.7 10.7L13.8 13.8", stroke: "currentColor", "stroke-width": "1.5", "stroke-linecap": "round" }));
      return svg;
    }
    const svg = svgEl("svg", { viewBox: "0 0 16 16", fill: "none", class: "fw-vp-rag-ico fw-vp-rag-ico-file", "aria-hidden": "true" });
    svg.appendChild(svgEl("path", {
      d: "M4 2.5h5.2L12.5 5.8v7.7a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-10a1 1 0 0 1 1-1Z",
      stroke: "currentColor",
      "stroke-width": "1.25"
    }));
    svg.appendChild(svgEl("path", {
      d: "M9 2.6v3.2h3.2",
      stroke: "currentColor",
      "stroke-width": "1.25",
      "stroke-linejoin": "round"
    }));
    return svg;
  }

  function normalizeFileEntry(rawFile, folderPath) {
    if (typeof rawFile === "string") {
      const clean = sanitizeRelativePath(rawFile);
      const base = clean.includes("/") ? clean.slice(clean.lastIndexOf("/") + 1) : clean;
      return { name: base || "(unnamed)", path: clean || base, chunks: null };
    }
    if (!rawFile || typeof rawFile !== "object") return null;
    const rawPath = rawFile.path ?? rawFile.rel_path ?? rawFile.file ?? rawFile.name ?? "";
    const cleanPath = sanitizeRelativePath(String(rawPath));
    let displayName = typeof rawFile.name === "string" && rawFile.name.trim()
      ? sanitizeRelativePath(rawFile.name)
      : cleanPath;
    if (folderPath && displayName.startsWith(folderPath + "/")) {
      displayName = displayName.slice(folderPath.length + 1);
    } else if (displayName.includes("/")) {
      displayName = displayName.slice(displayName.lastIndexOf("/") + 1);
    }
    const chunks = nonNegativeNumber(rawFile.chunks ?? rawFile.chunk_count ?? rawFile.chunkCount ?? rawFile.symbols);
    return {
      name: displayName || "(unnamed)",
      path: cleanPath || (folderPath ? folderPath + "/" + displayName : displayName),
      chunks
    };
  }

  function normalizeDirectory(rawDirectory) {
    if (rawDirectory === null || rawDirectory === undefined) return null;

    const folders = [];

    function pushFolder(pathRaw, docsRaw, chunksRaw, filesRaw) {
      const path = sanitizeRelativePath(String(pathRaw || "")) || ".";
      const files = Array.isArray(filesRaw)
        ? filesRaw.map((f) => normalizeFileEntry(f, path === "." ? "" : path)).filter(Boolean)
        : [];
      let docs = nonNegativeNumber(docsRaw);
      if (docs === null && Array.isArray(filesRaw)) docs = files.length;
      let chunks = nonNegativeNumber(chunksRaw);
      if (chunks === null && files.length > 0 && files.every((f) => f.chunks !== null)) {
        chunks = files.reduce((sum, f) => sum + f.chunks, 0);
      }
      files.sort((a, b) => a.name.localeCompare(b.name));
      folders.push({ path, docs, chunks, files });
    }

    function walkTreeNode(node, prefix) {
      if (!node || typeof node !== "object") return;
      const ownPath = sanitizeRelativePath(String(node.path ?? node.dir ?? node.folder ?? node.name ?? prefix ?? ""));
      const fullPath = ownPath || prefix || ".";
      const ownFiles = Array.isArray(node.files) ? node.files : [];
      const children = Array.isArray(node.children) ? node.children : [];
      if (ownFiles.length > 0 || children.length === 0) {
        pushFolder(
          fullPath,
          node.docs ?? node.doc_count ?? node.docCount ?? node.file_count,
          node.chunks ?? node.chunk_count ?? node.chunkCount,
          ownFiles
        );
      }
      for (let i = 0; i < children.length; i += 1) {
        const child = children[i];
        if (!child || typeof child !== "object") continue;
        const childName = sanitizeRelativePath(String(child.path ?? child.name ?? ""));
        const nextPrefix = childName.includes("/") || fullPath === "."
          ? childName
          : (fullPath ? fullPath + "/" + childName : childName);
        walkTreeNode(child, nextPrefix);
      }
    }

    if (Array.isArray(rawDirectory)) {
      // Detect whether array contains folder objects or flat file objects
      const looksLikeFolders = rawDirectory.some(
        (item) => item && typeof item === "object" &&
          (Array.isArray(item.files) || Array.isArray(item.children) ||
            item.docs !== undefined || item.doc_count !== undefined || item.docCount !== undefined ||
            item.folder !== undefined || item.dir !== undefined)
      );
      if (looksLikeFolders) {
        for (let i = 0; i < rawDirectory.length; i += 1) {
          const item = rawDirectory[i];
          if (!item || typeof item !== "object") continue;
          if (Array.isArray(item.children) && item.children.length > 0) {
            walkTreeNode(item, "");
          } else {
            pushFolder(
              item.path ?? item.dir ?? item.folder ?? item.name ?? ".",
              item.docs ?? item.doc_count ?? item.docCount ?? item.file_count,
              item.chunks ?? item.chunk_count ?? item.chunkCount,
              item.files ?? item.items
            );
          }
        }
      } else {
        // Group flat file entries by parent directory
        const byDir = new Map();
        for (let i = 0; i < rawDirectory.length; i += 1) {
          const entry = normalizeFileEntry(rawDirectory[i], "");
          if (!entry) continue;
          const slashIdx = entry.path.lastIndexOf("/");
          const dir = slashIdx > 0 ? entry.path.slice(0, slashIdx) : ".";
          if (!byDir.has(dir)) byDir.set(dir, []);
          byDir.get(dir).push(entry);
        }
        byDir.forEach((fileList, dir) => {
          pushFolder(dir, fileList.length, null, fileList);
        });
      }
    } else if (typeof rawDirectory === "object") {
      if (Array.isArray(rawDirectory.folders)) {
        return normalizeDirectory(rawDirectory.folders);
      }
      if (Array.isArray(rawDirectory.children) || Array.isArray(rawDirectory.files)) {
        walkTreeNode(rawDirectory, "");
      } else {
        const entries = Object.entries(rawDirectory);
        for (let i = 0; i < entries.length; i += 1) {
          const [key, val] = entries[i];
          if (Array.isArray(val)) {
            pushFolder(key, val.length, null, val);
          } else if (val && typeof val === "object") {
            pushFolder(
              val.path ?? key,
              val.docs ?? val.doc_count ?? val.docCount ?? val.file_count,
              val.chunks ?? val.chunk_count ?? val.chunkCount,
              val.files ?? val.items
            );
          }
        }
      }
    } else {
      return null;
    }

    folders.sort((a, b) => a.path.localeCompare(b.path));
    return folders;
  }

  function mountRagDirectory(container, ragData) {
    if (!container || container.nodeType !== 1) return null;
    injectStyles();

    const root = el("section", "fw-vp-rag-root");
    root.setAttribute("aria-label", "RAG Server Directory Explorer");

    const header = el("header", "fw-vp-rag-header");
    const toolbar = el("div", "fw-vp-rag-toolbar");
    const searchWrap = el("div", "fw-vp-rag-search-wrap");
    const searchInput = document.createElement("input");
    searchInput.type = "search";
    searchInput.className = "fw-vp-rag-search";
    searchInput.placeholder = "Filter folders and files...";
    searchInput.setAttribute("aria-label", "Filter RAG directory");

    const clearBtn = el("button", "fw-vp-rag-clear", "\u00d7");
    clearBtn.type = "button";
    clearBtn.title = "Clear filter";
    clearBtn.setAttribute("aria-label", "Clear filter");
    clearBtn.hidden = true;

    searchWrap.appendChild(makeIcon("search"));
    searchWrap.appendChild(searchInput);
    searchWrap.appendChild(clearBtn);

    const expandAllBtn = el("button", "fw-vp-rag-btn", "Expand all");
    expandAllBtn.type = "button";
    const collapseAllBtn = el("button", "fw-vp-rag-btn", "Collapse all");
    collapseAllBtn.type = "button";

    toolbar.appendChild(searchWrap);
    toolbar.appendChild(expandAllBtn);
    toolbar.appendChild(collapseAllBtn);

    const treeWrap = el("div", "fw-vp-rag-tree");
    treeWrap.setAttribute("role", "tree");

    root.appendChild(header);
    root.appendChild(toolbar);
    root.appendChild(treeWrap);
    container.replaceChildren(root);

    let currentData = ragData || null;
    let normalizedFolders = null;
    let filterQuery = "";
    const openFolders = new Set();

    function renderHeader() {
      header.replaceChildren();
      const validStatuses = new Set(["online", "idle", "degraded", "offline"]);
      const rawStatus = currentData && typeof currentData.status === "string"
        ? currentData.status.trim().toLowerCase()
        : "";
      const hasStatus = validStatuses.has(rawStatus);
      const statusPill = el("span", "fw-vp-rag-status", hasStatus ? rawStatus : "Unavailable");
      statusPill.dataset.status = hasStatus ? rawStatus : "unavailable";
      header.appendChild(statusPill);

      const backendText = currentData && typeof currentData.backend === "string" && currentData.backend.trim()
        ? currentData.backend.trim()
        : "\u2014";
      const docsText = formatCount(currentData ? (currentData.indexed_docs ?? currentData.total_docs ?? currentData.docs) : null);
      const chunksText = formatCount(currentData ? (currentData.indexed_chunks ?? currentData.total_chunks ?? currentData.chunks) : null);
      const updatedText = formatTimestamp(
        currentData ? (currentData.corpus_updated_at ?? currentData.updated_at ?? currentData.last_updated) : null
      );

      const stats = [
        ["Backend", backendText],
        ["Docs", docsText],
        ["Chunks", chunksText],
        ["Updated", updatedText]
      ];
      for (let i = 0; i < stats.length; i += 1) {
        const item = el("span", "fw-vp-rag-stat");
        item.appendChild(el("span", "fw-vp-rag-stat-k", stats[i][0] + ":"));
        item.appendChild(el("span", "fw-vp-rag-stat-v", stats[i][1]));
        header.appendChild(item);
      }
    }

    function renderTree() {
      treeWrap.replaceChildren();
      clearBtn.hidden = !filterQuery;

      if (!currentData) {
        treeWrap.appendChild(el("div", "fw-vp-rag-empty", "RAG server telemetry unavailable."));
        return;
      }
      if (normalizedFolders === null) {
        treeWrap.appendChild(el("div", "fw-vp-rag-empty", "Directory index unavailable."));
        return;
      }
      if (normalizedFolders.length === 0) {
        treeWrap.appendChild(el("div", "fw-vp-rag-empty", "No indexed folders."));
        return;
      }

      const needle = filterQuery.trim().toLowerCase();
      let renderedCount = 0;

      for (let i = 0; i < normalizedFolders.length; i += 1) {
        const folder = normalizedFolders[i];
        const folderMatches = !needle || folder.path.toLowerCase().includes(needle);
        const visibleFiles = !needle || folderMatches
          ? folder.files
          : folder.files.filter((f) => f.name.toLowerCase().includes(needle) || f.path.toLowerCase().includes(needle));

        if (needle && !folderMatches && visibleFiles.length === 0) continue;
        renderedCount += 1;

        const isOpen = needle ? true : openFolders.has(folder.path);
        const folderNode = el("div", "fw-vp-rag-folder");
        folderNode.setAttribute("role", "treeitem");
        folderNode.setAttribute("aria-expanded", String(isOpen));
        folderNode.dataset.open = isOpen ? "1" : "0";

        const btn = el("button", "fw-vp-rag-folder-btn");
        btn.type = "button";
        btn.appendChild(makeIcon("chevron"));
        btn.appendChild(makeIcon("folder"));

        const pathLabel = el("span", "fw-vp-rag-path", folder.path);
        pathLabel.title = folder.path;
        btn.appendChild(pathLabel);

        const pills = el("span", "fw-vp-rag-pills");
        const docCountTxt = formatCount(folder.docs);
        const chunkCountTxt = formatCount(folder.chunks);
        pills.appendChild(el("span", "fw-vp-rag-pill", docCountTxt === "\u2014" ? "\u2014 docs" : docCountTxt + (folder.docs === 1 ? " doc" : " docs")));
        pills.appendChild(el("span", "fw-vp-rag-pill fw-vp-rag-pill-chunks", chunkCountTxt === "\u2014" ? "\u2014 chunks" : chunkCountTxt + (folder.chunks === 1 ? " chunk" : " chunks")));
        btn.appendChild(pills);

        btn.addEventListener("click", () => {
          if (openFolders.has(folder.path)) openFolders.delete(folder.path);
          else openFolders.add(folder.path);
          renderTree();
        });

        folderNode.appendChild(btn);

        if (isOpen) {
          const filesList = el("div", "fw-vp-rag-files");
          filesList.setAttribute("role", "group");
          if (visibleFiles.length === 0) {
            filesList.appendChild(el("div", "fw-vp-rag-file-name", "No indexed file details"));
          } else {
            for (let fIdx = 0; fIdx < visibleFiles.length; fIdx += 1) {
              const file = visibleFiles[fIdx];
              const row = el("div", "fw-vp-rag-file");
              row.appendChild(makeIcon("file"));
              const fileLabel = el("span", "fw-vp-rag-file-name", file.name);
              fileLabel.title = file.path;
              row.appendChild(fileLabel);
              const fChunks = formatCount(file.chunks);
              row.appendChild(el(
                "span",
                "fw-vp-rag-pill fw-vp-rag-pill-chunks",
                fChunks === "\u2014" ? "\u2014" : fChunks + (file.chunks === 1 ? " chunk" : " chunks")
              ));
              filesList.appendChild(row);
            }
          }
          folderNode.appendChild(filesList);
        }

        treeWrap.appendChild(folderNode);
      }

      if (renderedCount === 0) {
        treeWrap.appendChild(el("div", "fw-vp-rag-empty", "No folders or files match \"" + filterQuery.trim() + "\"."));
      }
    }

    function update(nextRagData) {
      currentData = nextRagData && typeof nextRagData === "object" ? nextRagData : null;
      normalizedFolders = currentData ? normalizeDirectory(currentData.directory) : null;
      renderHeader();
      renderTree();
    }

    function setFilter(nextQuery) {
      filterQuery = typeof nextQuery === "string" ? nextQuery : "";
      if (searchInput.value !== filterQuery) searchInput.value = filterQuery;
      renderTree();
    }

    function expandAll() {
      if (!normalizedFolders) return;
      for (let i = 0; i < normalizedFolders.length; i += 1) {
        openFolders.add(normalizedFolders[i].path);
      }
      renderTree();
    }

    function collapseAll() {
      openFolders.clear();
      renderTree();
    }

    searchInput.addEventListener("input", () => {
      filterQuery = searchInput.value;
      renderTree();
    });
    clearBtn.addEventListener("click", () => {
      setFilter("");
      searchInput.focus();
    });
    expandAllBtn.addEventListener("click", expandAll);
    collapseAllBtn.addEventListener("click", collapseAll);

    update(ragData);

    return Object.freeze({
      update,
      setFilter,
      expandAll,
      collapseAll,
      destroy() {
        if (root.parentElement) root.remove();
      }
    });
  }

  const api = Object.freeze({
    mountAbstractPulse,
    attachObsidianPanZoom,
    mountRagDirectory
  });

  if (typeof window !== "undefined") {
    window.FW_VISUALIZERS_PRO = api;
  }
})();
