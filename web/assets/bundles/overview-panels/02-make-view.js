  function makeView(container) {
    const doc = container.ownerDocument;
    const win = doc.defaultView;
    const make = (tag, className, content) => {
      const el = doc.createElement(tag);
      if (className) el.className = className;
      if (content != null) el.textContent = content;
      return el;
    };
    const svg = (tag, attrs) => {
      const el = doc.createElementNS(SVG, tag);
      for (const [name, value] of Object.entries(attrs)) el.setAttribute(name, value);
      return el;
    };
    const id = "orbis-flow-" + ++viewId;
    const root = make("div", "orbis-flow");
    root.style.setProperty("--flow-pulse-duration", FLOW_PULSE_MS + "ms");
    root.style.setProperty("--flow-stream-period", FLOW_STREAM_MS + "ms");
    const demoBadge = make("span", "orbis-flow__demo", "Demo data");
    const stale = make("p", "orbis-flow__stale");
    stale.setAttribute("role", "status");
    const meta = make("div", "orbis-flow__meta");
    meta.append(demoBadge, stale);
    const grid = make("div", "orbis-flow__grid");
    grid.setAttribute("aria-label", "Orbis PM Flowchart");
    const arrows = svg("svg", { class: "orbis-flow__arrows", "aria-hidden": "true" });
    const defs = svg("defs", {});
    for (const name of MARKERS) {
      const marker = svg("marker", {
        id: id + "-" + name, viewBox: "0 0 10 10", refX: 9, refY: 5,
        markerWidth: FLOW_ARROW_SIZE, markerHeight: FLOW_ARROW_SIZE, orient: "auto", markerUnits: "userSpaceOnUse",
      });
      marker.append(svg("path", { d: "M 0 0 L 10 5 L 0 10 L 2.5 5 Z", class: "orbis-flow__arrowhead", "data-tone": name }));
      defs.append(marker);
    }
    const icon = (source) => {
      const tile = make("span", "orbis-flow__icon");
      tile.setAttribute("aria-hidden", "true");
      const glyph = svg("svg", { viewBox: "0 0 24 24", focusable: "false" });
      glyph.append(svg("path", { d: ICON_PATHS[source] || ICON_PATHS.merged }));
      tile.append(glyph);
      return tile;
    };
    const paths = svg("g", {});
    arrows.append(defs, paths);

    const drawer = make("dialog", "orbis-flow__drawer");
    drawer.setAttribute("aria-labelledby", id + "-title");
    const title = make("h2", "", "");
    title.id = id + "-title";
    const close = make("button", "orbis-flow__close", "Close");
    close.type = "button";
    const header = make("div", "orbis-flow__drawer-header");
    header.append(title, close);
    const details = make("div", "orbis-flow__details");
    drawer.append(header, details);
    root.append(meta, grid, drawer);
    container.replaceChildren(root);

    let graph;
    let selected;
    let demo;
    let staleTimer;
    let pulseTimer;
    let staleSince;
    let entranceTimer;
    let settleTimer;
    let lastWidth;
    let links = [];
    const anchors = [];
    const headings = [];
    const buttons = new Map();
    const expanded = new Set();
    const phone = win.matchMedia("(max-width: " + FLOW_PHONE_BP + "px)");

    function renderDetails(node) {
      title.textContent = node.title;
      const content = [make("p", "", "Source · " + node.source)];
      if (node.head) content.push(make("p", "orbis-flow__sha", "SHA · " + node.head));
      if (typeof node.raw.url === "string") {
        try {
          const url = new URL(node.raw.url);
          if (url.protocol === "https:" || url.protocol === "http:") {
            const link = make("a", "", "Open source");
            link.href = url.href;
            link.target = "_blank";
            link.rel = "noopener noreferrer";
            content.push(link);
          }
        } catch {
          // An invalid URL remains visible in the raw record.
        }
      }
      if (node.source !== "providers" && node.owner && graph.nodes.has(JSON.stringify(["providers", node.owner]))) {
        const provider = graph.nodes.get(JSON.stringify(["providers", node.owner])).raw;
        content.push(make("p", "", "Provider " + node.owner + " · ok " + (provider.ok ?? "unknown")
          + " · status " + (provider.status || "unknown")));
      }
      if (node.history) {
        content.push(make("h3", "", "Recent gate history for this PR"));
        content.push(node.history.length ? make("pre", "", JSON.stringify(node.history, null, 2))
          : make("p", "", "No recent results reported"));
      }
      content.push(make("h3", "", "Raw fields"), make("pre", "", JSON.stringify(node.raw, null, 2)));
      const focusedLink = details.contains(doc.activeElement);
      details.replaceChildren(...content);
      if (focusedLink) (details.querySelector("a") || close).focus({ preventScroll: true });
    }

    close.addEventListener("click", () => drawer.close());
    drawer.addEventListener("close", () => {
      buttons.get(selected)?.focus({ preventScroll: true });
      selected = undefined;
    });

    function drawEdges() {
      const bounds = grid.getBoundingClientRect();
      const width = grid.offsetWidth;
      const height = grid.offsetHeight;
      if (!width || !height || !bounds.width || !bounds.height) return;
      const scaleX = width / bounds.width;
      const scaleY = height / bounds.height;
      const vertical = phone.matches;

      function point(el, outgoing) {
        const rect = el.getBoundingClientRect();
        const x = vertical || outgoing ? rect.right : rect.left;
        const y = rect.top + rect.height / 2;
        return [(x - bounds.left) * scaleX, (y - bounds.top) * scaleY];
      }

      function curve(start, end) {
        if (vertical) {
          const lane = (Math.max(start[0], end[0]) + width) / 2;
          return "M " + start.join(" ") + " H " + lane + " V " + end[1] + " H " + end[0];
        }
        const midpoint = (start[0] + end[0]) / 2;
        return "M " + start.join(" ") + " C " + [midpoint, start[1], midpoint, end[1]].join(" ") + " " + end.join(" ");
      }
      const shift = ([x, y]) => [x, y + FLOW_RETURN_OFFSET];

      for (const { paths: parts, motion, back, from, to, direction, spine } of links) {
        const reverse = direction === "reverse";
        const start = point(from, !reverse);
        const end = point(to, reverse);
        if (spine) {
          start[0] += FLOW_SPINE_GAP;
          end[0] += vertical ? FLOW_SPINE_GAP : -FLOW_SPINE_GAP;
        }
        const d = curve(start, end);
        for (const part of parts) part.setAttribute("d", d);
        motion?.setAttribute("path", d);
        if (back) {
          back.style.display = vertical ? "none" : "";
          if (!vertical) back.setAttribute("d", curve(shift(point(to, false)), shift(point(from, true))));
        }
      }
    }

    // Replays the staggered entrance; CSS only animates while this class is present.
    function playEntrance() {
      root.classList.remove("orbis-flow--enter");
      void root.offsetWidth;
      root.classList.add("orbis-flow--enter");
      win.clearTimeout(entranceTimer);
      win.clearTimeout(settleTimer);
      entranceTimer = win.setTimeout(() => root.classList.remove("orbis-flow--enter"), FLOW_ENTRANCE_MS);
      settleTimer = win.setTimeout(drawEdges, FLOW_ENTRANCE_SETTLE_MS);
    }

    // drawEdges measures the live layout; a host that just unhid the mount may not have laid it out yet,
    // so draw now, on the next frame, and once more after the layout settles.
    let drawFrame;
    let drawTimer;
    function scheduleDraw() {
      drawEdges();
      win.cancelAnimationFrame?.(drawFrame);
      win.clearTimeout(drawTimer);
      drawFrame = win.requestAnimationFrame?.(drawEdges);
      drawTimer = win.setTimeout(drawEdges, FLOW_REDRAW_SETTLE_MS);
    }

    function onResize() {
      const width = grid.offsetWidth;
      // A host that hides the Flowchart tab collapses the grid; replay the entrance when it returns.
      if (lastWidth === 0 && width > 0 && graph) playEntrance();
      lastWidth = width;
      scheduleDraw();
    }
    const observer = win.ResizeObserver ? new win.ResizeObserver(onResize) : null;
    observer?.observe(grid);
    observer?.observe(container);

    function renderGraph(pulses) {
      const active = grid.contains(doc.activeElement) ? doc.activeElement : null;
      const focused = active?.dataset.orbisNode;
      const moreStage = active?.classList.contains("orbis-flow__more")
        ? [...grid.children].indexOf(active.closest("section")) : -1;
      buttons.clear();
      const fragment = doc.createDocumentFragment();
      for (let index = 0; index < FLOW_STAGE_COUNT; index++) {
        const section = make("section", "orbis-flow__stage");
        section.style.setProperty("--lane", index);
        const heading = make("h2", "orbis-flow__heading");
        const step = make("span", "orbis-flow__step", String(index + 1).padStart(2, "0"));
        step.setAttribute("aria-hidden", "true");
        heading.append(step, make("span", "orbis-flow__heading-title", STAGES[index][0]));
        const count = headingText(index, graph);
        if (count && index !== 4) heading.append(make("span", "orbis-flow__count", count));
        heading.id = id + "-stage-" + index;
        section.setAttribute("aria-labelledby", heading.id);
        section.append(heading);
        anchors[index] = heading;
        headings[index] = heading;

        const stage = graph.stages[index];
        if (index === 4) {
          // Reported zero shows "0 merged"; an absent feed stays "Not reported".
          const terminal = make("div", "orbis-flow__terminal");
          terminal.dataset.tone = graph.mergedCount === null ? "unknown" : "active";
          terminal.append(icon("merged"));
          if (graph.mergedCount === null) {
            terminal.append(make("p", "orbis-flow__empty", STAGES[index][1]));
          } else {
            const total = make("span", "orbis-flow__terminal-count");
            total.append(make("strong", "", String(graph.mergedCount)), " merged");
            terminal.append(total);
          }
          section.append(terminal);
          anchors[index] = terminal;
        } else if (stage.length === 0) {
          section.append(make("p", "orbis-flow__empty", STAGES[index][1]));
        }
        if (index !== 4 || stage.length) {
          const visible = expanded.has(index) ? stage : stage.slice(0, FLOW_MAX_NODES_PER_STAGE);
          visible.forEach((node, nodeIndex) => {
            const button = make("button", "orbis-flow__card");
            button.type = "button";
            button.dataset.orbisNode = node.id;
            button.dataset.tone = nodeTone(node);
            button.style.setProperty("--i", Math.min(nodeIndex, FLOW_STAGGER_CAP));
            button.setAttribute("aria-haspopup", "dialog");
            const head = make("span", "orbis-flow__card-head");
            head.append(icon(node.source), make("span", "orbis-flow__card-title", node.title));
            button.append(head);
            if (node.summary) button.append(make("span", "orbis-flow__summary orbis-flow__metric", node.summary));
            const badges = make("span", "orbis-flow__badges");
            if (node.status) {
              const status = make("span", "orbis-flow__badge orbis-flow__status", node.status);
              status.dataset.state = node.status.toLowerCase();
              badges.append(status);
            }
            if (node.source === "merged" && (node.goal || node.feature)) {
              button.dataset.fwxShipped = "1";
              if (node.goal) { const goal = make("span", "orbis-flow__badge orbis-flow__goal", "\u25CE " + node.goal); goal.title = "Goal / milestone"; badges.append(goal); }
              if (node.feature) { const feature = make("span", "orbis-flow__badge orbis-flow__feature", node.feature); feature.title = "Feature / area"; badges.append(feature); }
            } else {
              badges.append(make("span", "orbis-flow__badge", node.owner || "unassigned"));
            }
            if (node.source === "backlog") badges.append(make("span", "orbis-flow__badge", node.source));
            for (const blocker of node.blockers || []) {
              badges.append(make("span", "orbis-flow__badge orbis-flow__blocker", blocker));
            }
            button.append(badges);
            buttons.set(node.id, button);
            button.addEventListener("click", () => {
              selected = node.id;
              renderDetails(node);
              drawer.showModal();
            });
            section.append(button);
          });
          if (stage.length > FLOW_MAX_NODES_PER_STAGE) {
            const show = make("button", "orbis-flow__more", expanded.has(index)
              ? "Show fewer" : "Show " + (stage.length - FLOW_MAX_NODES_PER_STAGE) + " more");
            show.type = "button";
            show.setAttribute("aria-expanded", String(expanded.has(index)));
            show.addEventListener("click", () => {
              if (!expanded.delete(index)) expanded.add(index);
              renderGraph({ forward: new Set(), reverse: [] });
              grid.querySelectorAll("section")[index].querySelector(".orbis-flow__more").focus();
            });
            section.append(show);
          }
        }
        fragment.append(section);
      }
      fragment.append(arrows);
      grid.replaceChildren(fragment);
      if (focused) buttons.get(focused)?.focus({ preventScroll: true });
      if (moreStage >= 0) grid.children[moreStage]?.querySelector(".orbis-flow__more")?.focus({ preventScroll: true });

      links = [];
      paths.replaceChildren();
      let dots = 0;
      // Keep the travelling dashes in phase across poll re-renders.
      const streamPhase = -(win.performance.now() % FLOW_STREAM_MS) + "ms";
      function addPath(from, to, direction) {
        if (!from || !to) return;
        const path = svg("path", {
          class: "orbis-flow__edge orbis-flow__edge--" + direction,
          "marker-end": "url(#" + id + "-" + direction + ")",
        });
        links.push({ paths: [path], from, to, direction });
        paths.append(path);
      }
      const ACTIVE_FLOW_STATUSES = new Set(["running", "streaming", "routing", "working"]);
      const nodeHasLiveTraffic = (node) => Boolean(node && ACTIVE_FLOW_STATUSES.has(lower(node.status)));
      const promptOrSubRunning = () => Boolean(win.__fwOrchPromptActive)
        || Boolean(win.__fwOrchSubagents && win.__fwOrchSubagents.runningCount > 0);
      function addWire(from, to, tone, returnWire, spine, kind, isActiveFlow) {
        if (!from || !to) return;
        const wire = svg("g", {
          class: "orbis-flow__wire" + (spine ? " orbis-flow__wire--spine" : ""),
          "data-tone": tone,
          "data-link": spine ? "spine" : kind || "exact",
          "data-active-flow": isActiveFlow ? "1" : "0",
        });
        const link = { paths: [], from, to, direction: "base", spine: Boolean(spine) };
        if (returnWire && tone !== "off") {
          link.back = svg("path", { class: "orbis-flow__return", "marker-end": "url(#" + id + "-return)" });
          wire.append(link.back);
        }
        const base = svg("path", {
          class: "orbis-flow__edge orbis-flow__edge--base", "marker-end": "url(#" + id + "-" + tone + ")",
        });
        wire.append(base);
        link.paths.push(base);
        // Only animate travelling dashes/particles when real active traffic is flowing on this edge.
        if (isActiveFlow && tone !== "off") {
          const stream = svg("path", { class: "orbis-flow__stream" });
          stream.style.animationDelay = streamPhase;
          wire.append(stream);
          link.paths.push(stream);
          if (dots < FLOW_MAX_DOTS) {
            const dot = svg("circle", { class: "orbis-flow__dot", r: FLOW_DOT_RADIUS });
            link.motion = svg("animateMotion", {
              dur: FLOW_DOT_SECONDS + "s", repeatCount: "indefinite",
              begin: -((dots * FLOW_DOT_STAGGER_SECONDS) % FLOW_DOT_SECONDS) + "s",
              keyPoints: "0;1", keyTimes: "0;1", calcMode: "spline", keySplines: "0.45 0 0.55 1",
            });
            dot.append(link.motion);
            wire.append(dot);
            dots++;
          }
        }
        links.push(link);
        paths.append(wire);
      }
      // Card-to-card wires: each runs from a card's right port to the next card's left port.
      // A stage pair a card wire spans needs no heading spine, which keeps the canvas uncluttered.
      const covered = new Array(FLOW_STAGE_COUNT - 1).fill(false);
      const cover = (fromStage, toStage) => {
        for (let index = fromStage; index < toStage; index++) covered[index] = true;
      };
      const outgoing = new Map();
      const incoming = new Map();
      const bump = (map, key) => map.set(key, (map.get(key) || 0) + 1);
      const drawn = new Set();
      for (const edge of graph.edges) {
        const from = buttons.get(edge.from.id);
        const to = edge.to.stage === 4 ? (buttons.get(edge.to.id) || anchors[4]) : buttons.get(edge.to.id);
        if (!from || !to) continue;
        const activeEdge = pulses.forward.has(edge.key) || nodeHasLiveTraffic(edge.from) || nodeHasLiveTraffic(edge.to);
        addWire(from, to, edgeTone(edge), edge.to.stage === 3, false, "exact", activeEdge);
        if (pulses.forward.has(edge.key)) addPath(from, to, "forward");
        const toKey = edge.to.stage === 4 && !buttons.has(edge.to.id) ? "terminal" : edge.to.id;
        drawn.add(edge.from.id + ">" + toKey);
        bump(outgoing, edge.from.id);
        bump(incoming, toKey);
        if (edge.from.stage < edge.to.stage) cover(edge.from.stage, edge.to.stage);
      }
      // Logical flow: where the feed reports no foreign key, draw calm structural wires;
      // only animate if an endpoint is genuinely actively running right now.
      const terminal = { id: "terminal", stage: 4, status: graph.mergedCount === null ? "" : "merged" };
      const lanes = graph.stages.map((stage) => stage.filter((node) => buttons.has(node.id)));
      const pick = (items, index, total) => items[total > 1 ? Math.round(index * (items.length - 1) / (total - 1)) : 0];
      const logical = new Map();
      function addLogical(from, to) {
        const pair = from.id + ">" + to.id;
        if (drawn.has(pair) || (logical.get(from.id) || 0) >= FLOW_LOGICAL_PER_CARD) return;
        drawn.add(pair);
        const activeLogical = nodeHasLiveTraffic(from) || nodeHasLiveTraffic(to);
        addWire(buttons.get(from.id), to === terminal ? anchors[4] : buttons.get(to.id),
          edgeTone({ from, to }), false, false, "logical", activeLogical);
        bump(logical, from.id);
        bump(outgoing, from.id);
        bump(incoming, to.id);
        cover(from.stage, to.stage);
      }
      for (let index = 0; index < FLOW_STAGE_COUNT - 1; index++) {
        const sources = lanes[index];
        if (!sources.length) continue;
        let next = index + 1;
        while (next < FLOW_STAGE_COUNT - 1 && !lanes[next].length) next++;
        const targets = next === FLOW_STAGE_COUNT - 1 ? (lanes[next].length ? lanes[next] : [terminal]) : lanes[next];
        sources.forEach((node, nodeIndex) => {
          if (!outgoing.get(node.id)) addLogical(node, pick(targets, nodeIndex, sources.length));
        });
        targets.forEach((node, nodeIndex) => {
          if (!incoming.get(node.id)) addLogical(pick(sources, nodeIndex, targets.length), node);
        });
      }
      // Stage spine: always draw the pipeline order (intake -> routing -> work -> gate -> shipped)
      // heading to heading; animate only when that stage transition has real active work.
      const stageHasRunning = graph.stages.map((st) => st.some((n) => nodeHasLiveTraffic(n)));
      for (let index = 0; index < FLOW_STAGE_COUNT - 1; index++) {
        const targetStage = index + 1;
        const spineActive = (targetStage === 1 && (promptOrSubRunning() || stageHasRunning[1]))
          || (targetStage === 2 && (promptOrSubRunning() || stageHasRunning[2]))
          || (targetStage === 3 && stageHasRunning[3])
          || (targetStage === 4 && Boolean(pulses.shipped));
        addWire(headings[index], headings[targetStage], TONE_BY_TARGET_STAGE[targetStage] || "unknown", false, true, "spine", spineActive);
      }
      if (pulses.shipped) addPath(anchors[3], anchors[4], "forward");
      for (const edge of pulses.reverse) {
        addPath(buttons.get(edge.from.id) || anchors[3], buttons.get(edge.to.id), "reverse");
      }
      scheduleDraw();
      win.clearTimeout(pulseTimer);
      if (links.some(({ direction }) => direction !== "base")) {
        pulseTimer = win.setTimeout(() => {
          for (const link of links) if (link.direction !== "base") for (const part of link.paths) part.remove();
          links = links.filter(({ direction }) => direction === "base");
        }, FLOW_PULSE_MS);
      }
    }

