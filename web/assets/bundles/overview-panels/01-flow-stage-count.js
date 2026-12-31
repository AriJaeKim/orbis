/* ORBIS PM FLOWCHART MODULE (flowchart.js) */
/* Load as a classic script, then call renderOrbisFlowchart(container, snapshot, isDemo)
 * on the host's existing poll. Pass null on a fetch failure to retain the last view.
 */
(function () {
  "use strict";

  const FLOW_STAGE_COUNT = 5;
  // Keep in sync with the module stylesheet. The host tab strip switches at 600px.
  const FLOW_PHONE_BP = 720;
  const FLOW_PULSE_MS = 750;
  const FLOW_MAX_NODES_PER_STAGE = 20;
  // One period of the travelling-light dashes; the stylesheet reads it from --flow-stream-period.
  const FLOW_STREAM_MS = 1150;
  // Seconds for one pulse dot to cross a wire, and the offset between neighbouring dots.
  const FLOW_DOT_SECONDS = 2.8;
  const FLOW_DOT_STAGGER_SECONDS = 0.45;
  // Caps animated dots so very large graphs stay smooth.
  const FLOW_MAX_DOTS = 48;
  // Vertical gap between a PR -> gate wire and its quiet return wire.
  const FLOW_RETURN_OFFSET = 7;
  // The staggered entrance plays on first render and when the view becomes visible again.
  const FLOW_ENTRANCE_MS = 1400;
  const FLOW_ENTRANCE_SETTLE_MS = 900;
  const FLOW_STAGGER_CAP = 8;
  // Redraw once more after a host reveals the mount, so layout from display:none settles first.
  const FLOW_REDRAW_SETTLE_MS = 120;
  // Arrowheads are drawn in user space so they stay crisp at any stroke width.
  const FLOW_ARROW_SIZE = 10;
  const FLOW_DOT_RADIUS = 4;
  // Clearance between a stage-spine arrow and the heading text it points at.
  const FLOW_SPINE_GAP = 10;
  // Logical card-to-card wires (lanes with no reported foreign key): at most this many per source card,
  // so adjacent populated lanes read as cards flowing into cards without spaghetti.
  const FLOW_LOGICAL_PER_CARD = 2;
  // Keep these tone tables in sync with desktop orbisFlowchartState.ts.
  const TONES = ["active", "route", "pace", "hold", "off", "unknown"];
  const TONE_BY_STATUS = {
    up: "active", running: "active", mergeable: "active", clean: "active", passed: "active", pass: "active",
    merged: "active", ready: "active", ok: "active", success: "active",
    routed: "route", routing: "route", streaming: "route",
    queued: "pace", staged: "pace", pending: "pace", review: "pace", waiting: "pace", behind: "pace", unstable: "pace",
    down: "hold", conflicting: "hold", held: "hold", hold: "hold", failed: "hold", blocked: "hold", error: "hold",
    off: "off", disabled: "off",
  };
  // Edge tone by the stage the wire enters: routing, work, gate, shipped.
  const TONE_BY_TARGET_STAGE = { 1: "route", 2: "route", 3: "pace", 4: "active" };
  const ICON_PATHS = {
    backlog: "M5 21V4m0 0h11l-2 4 2 4H5",
    services: "M4 12h5l4-6h7M13 18h7M9 12l4 6m4-15 3 3-3 3m0 6 3 3-3 3",
    providers: "M13 2 4 14h7l-1 8 9-12h-7z",
    open_prs: "M6 3.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 1 0 0-5zM6 8.5V21m12-5.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 1 0 0-5zm0 0V9a3 3 0 0 0-3-3h-4m2-2-2 2 2 2",
    gate_queue: "M12 3l7 3v6c0 4.5-3 7.5-7 9-4-1.5-7-4.5-7-9V6zM9 12l2 2 4-4",
    team_gate: "M4 16a8 8 0 1 1 16 0M12 16l4-4",
    merged: "M12 3a9 9 0 1 0 0 18 9 9 0 1 0 0-18zM8 12.5l2.5 2.5L16 9.5",
  };
  const MARKERS = [...TONES, "forward", "reverse", "return"];
  const STAGES = [
    ["Intake / Goals", "No To-Do items reported"],
    ["Orchestrator & Routing", "No routing or provider data reported"],
    ["Active Workstreams / PRs", "No workstreams reported"],
    ["Review & CORE Gate", "No active gate entries reported"],
    ["Merged / Shipped", "Not reported"],
  ];
  const ROUTING_SERVICES = /(?:rout(?:er|ing)|orchestrat|dispatcher|^bonsai$|^t3_code$)/i;
  const SVG = "http://www.w3.org/2000/svg";
  const views = new WeakMap();
  let viewId = 0;

  const list = (value) => Array.isArray(value) ? value.filter((item) => item && typeof item === "object") : [];
  const records = (value) => Object.entries(value || {}).filter(([, item]) => item && typeof item === "object");
  const ownerOf = (item) => item?.routed_owner || item?.owner || item?.provider || "";
  const fullSha = (value) => typeof value === "string" && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(value)
    ? value.toLowerCase() : "";
  const samePr = (gate, pr) => gate.pr == null || String(gate.pr) === String(pr.number);
  const matchesHead = (gate, pr) => Boolean(fullSha(gate.head))
    && fullSha(gate.head) === fullSha(pr.headRefOid) && samePr(gate, pr);
  const edgeKey = (from, to) => JSON.stringify([from.id, to.id]);
  const lower = (value) => String(value || "").trim().toLowerCase();
  // Unreported statuses stay "unknown" so they never read as healthy or as off.
  const nodeTone = (node) => node.blockers?.length ? "hold"
    : TONE_BY_STATUS[String(node.status || "").toLowerCase()] || "unknown";
  function edgeTone({ from, to }) {
    const ends = [nodeTone(from), nodeTone(to)];
    if (ends.includes("off")) return "off";
    if (ends.includes("hold")) return "hold";
    if (to.stage === 3 && ends[1] === "active") return "active";
    return TONE_BY_TARGET_STAGE[to.stage] || "unknown";
  }

  function buildGraph(data) {
    const stages = Array.from({ length: FLOW_STAGE_COUNT }, () => []);
    const nodes = new Map();
    const edges = [];
    const routingOwners = new Map();
    const routesByBranch = new Map();
    const workByBranch = new Map();
    const backlog = data.backlog || {};
    const queue = data.gate_queue || {};
    const providers = data.providers || {};
    const prs = list(data.open_prs?.items);
    const merged = data.merged_prs ?? data.merged_recent ?? data.merged;
    const mergedItems = merged?.items ?? merged;
    const completed = list(queue.recent_completed);
    const active = [
      ...list(queue.running).map((raw) => ({ raw, status: "running" })),
      ...list(queue.queued).map((raw, index) => ({ raw, status: "queued", position: index + 1 })),
    ];

    function add(stage, key, source, title, raw, options = {}) {
      const base = JSON.stringify([source, key]);
      let id = base;
      for (let duplicate = 2; nodes.has(id); duplicate++) id = base + "/" + duplicate;
      const node = { id, stage, source, title, raw, owner: ownerOf(raw), ...options };
      stages[stage].push(node);
      nodes.set(id, node);
      return node;
    }

    function link(from, to) {
      if (!from || !to) return;
      const key = edgeKey(from, to);
      if (!edges.some((edge) => edge.key === key)) edges.push({ from, to, key });
    }
    const hasIncoming = (node) => edges.some((edge) => edge.to === node);

    for (const [name, raw] of records(data.services)) {
      if (!ROUTING_SERVICES.test(name) && !ROUTING_SERVICES.test(raw.role || "")) continue;
      const node = add(1, name, "services", name.replace(/_/g, " "), raw, {
        status: raw.up === true ? "up" : raw.up === false ? "down" : "unknown",
      });
      if (node.owner) routingOwners.set(node.owner, node);
    }

    for (const [name, raw] of records(providers)) {
      const unknown = raw.ok === false || typeof raw.status !== "string" || !raw.status
        || raw.status.toLowerCase() === "unknown";
      const usage = (pct) => !unknown && Number.isFinite(pct) && pct >= 0 && pct <= 100 ? pct + "%" : "unknown";
      const node = add(1, name, "providers", name, raw, {
        owner: name,
        status: unknown ? "unknown" : raw.status,
        summary: "Session " + usage(raw.session_pct) + " · Weekly " + usage(raw.weekly_pct),
      });
      routingOwners.set(name, node);
    }

    for (const raw of list(backlog.queued ?? backlog.queue_items)) {
      const node = add(0, ["todo", raw.id ?? raw.title, raw.tag], "backlog", raw.title || "Untitled To-Do", raw, {
        status: raw.status || "queued",
        summary: raw.tag,
      });
      if (!node.owner) continue;
      if (!routingOwners.has(node.owner)) {
        routingOwners.set(node.owner, add(1, ["owner", node.owner], "backlog", node.owner, raw, {
          status: "routed",
        }));
      }
      link(node, routingOwners.get(node.owner));
    }

    for (const raw of list(backlog.branches ?? backlog.staged_branches)) {
      const branch = raw.branch || raw.name;
      if (branch && prs.some((pr) => pr.headRefName === branch)) {
        if (!routesByBranch.has(branch)) {
          routesByBranch.set(branch, add(1, ["route", branch], "backlog", branch, raw, {
            status: "routed",
          }));
        }
      } else {
        const node = add(2, ["local", branch || raw.subject], "backlog", raw.subject || branch || "Local branch", raw, {
          status: "staged",
          head: raw.sha,
          summary: branch,
        });
        if (branch) workByBranch.set(branch, node);
      }
    }

    const prNodes = prs.map((pr) => {
      const route = routesByBranch.get(pr.headRefName);
      const matched = active.filter(({ raw }) => matchesHead(raw, pr));
      const status = String(pr.mergeable || "UNKNOWN").toUpperCase();
      const blockers = [];
      if (pr.isDraft) blockers.push("draft");
      if (status === "CONFLICTING") blockers.push("conflict");
      if (matched.some(({ raw }) => raw.blocked === true || raw.state === "failed")
          || completed.some((raw) => raw.state === "failed" && matchesHead(raw, pr) && matched.length)) {
        blockers.push("blocked");
      }
      const node = add(2, pr.number ?? pr.headRefName, "open_prs",
        (pr.number == null ? "" : "#" + pr.number + " ") + (pr.title || "Untitled PR"), pr, {
          owner: matched.map(({ raw }) => ownerOf(raw)).find(Boolean) || route?.owner || ownerOf(pr),
          status: status === "CONFLICTING" ? "conflicting" : status.toLowerCase(),
          blockers,
          head: pr.headRefOid,
          summary: "Review " + (pr.reviewDecision || "unknown") + " · CI " + (pr.ci_state || "unknown"),
          history: pr.number == null ? [] : completed.filter((raw) => String(raw.pr) === String(pr.number)),
        });
      link(route, node);
      return node;
    });

    // Exact owner links: a work card with no branch route enters from the routing card of its owner.
    for (const node of stages[2]) {
      if (!hasIncoming(node) && node.owner) link(routingOwners.get(node.owner), node);
    }

    for (const { raw, status, position } of active) {
      const node = add(3, raw.id ?? [raw.pr, raw.head, raw.slot], "gate_queue",
        (raw.pr == null ? "CORE gate" : "CORE gate · PR #" + raw.pr), raw, {
          status,
          head: raw.head,
          blockers: raw.blocked === true || raw.state === "failed" ? ["blocked"] : [],
          summary: [raw.slot, position && "Queue #" + position].filter(Boolean).join(" · "),
          history: raw.pr == null ? [] : completed.filter((entry) => String(entry.pr) === String(raw.pr)),
        });
      for (const pr of prNodes) {
        if (matchesHead(raw, pr.raw)) link(pr, node);
      }
    }

    for (const raw of list(data.team_gate?.pools)) {
      const pool = add(3, raw.name, "team_gate", raw.name || "Team gate pool", raw, {
        status: raw.state || "unknown",
        summary: raw.reason,
      });
      // Exact pool links: work owned by this pool's provider, or a gate entry naming the pool.
      const keys = [raw.name, raw.pool, raw.provider, raw.owner].map(lower).filter(Boolean);
      for (const work of stages[2]) {
        if (keys.includes(lower(work.owner)) || keys.includes(lower(work.raw.pool))) link(work, pool);
      }
    }

    for (const raw of list(mergedItems)) {
      const shippedTitle = (raw.number != null ? "#" + raw.number + " " : "") + String(raw.title || (raw.headRefOid ? String(raw.headRefOid).slice(0, 7) : "")).trim();
      const shippedTags = window.fwUxW2 && typeof window.fwUxW2.shippedTags === "function" ? window.fwUxW2.shippedTags(raw) : null;
      const node = add(4, raw.number ?? raw.headRefOid, "merged", shippedTitle, raw, { status: "merged", head: raw.headRefOid, goal: shippedTags ? shippedTags.goal : "", feature:
        shippedTags ? shippedTags.feature : "" });
      for (const gate of stages[3]) {
        if (gate.source === "gate_queue" && matchesHead(gate.raw, raw)) link(gate, node);
      }
    }

    return {
      stages, nodes, edges, completed, workByBranch, routesByBranch,
      generatedAt: data.generated_at,
      mergedCount: Array.isArray(mergedItems) ? mergedItems.length : null,
      gateCount: active.length,
      prCount: prs.length,
    };
  }

  function diffGraphs(previous, graph) {
    const forward = new Set();
    const reverse = [];
    let shipped = false;
    if (!previous?.generatedAt || !graph.generatedAt || previous.generatedAt === graph.generatedAt) {
      return { forward, reverse, shipped };
    }

    const oldEdges = new Set(previous.edges.map(({ key }) => key));
    for (const { from, to, key } of graph.edges) {
      if (oldEdges.has(key)) continue;
      const earlierBranch = previous.workByBranch.has(to.raw.headRefName)
        || previous.routesByBranch.has(to.raw.headRefName);
      if (previous.nodes.has(from.id) || (to.source === "open_prs" && earlierBranch)) forward.add(key);
    }
    shipped = graph.stages[4].some((node) => !previous.nodes.has(node.id)
      && previous.stages[3].some((gate) => gate.source === "gate_queue"
        && !graph.nodes.has(gate.id) && matchesHead(gate.raw, node.raw)));
    const oldFailures = new Set(previous.completed.filter((entry) => entry.state === "failed")
      .map((entry) => JSON.stringify([entry.id, entry.pr, entry.head || entry.head_short, entry.finished_at])));
    for (const { from, to } of previous.edges) {
      if (from.source !== "open_prs" || to.source !== "gate_queue") continue;
      const pr = graph.nodes.get(from.id);
      if (!pr) continue;
      const headChanged = fullSha(pr.head) && fullSha(pr.head) !== fullSha(from.head);
      const gate = graph.nodes.get(to.id);
      const gateFailed = gate?.raw.state === "failed" && to.raw.state !== "failed";
      const completedFailure = graph.completed.some((entry) => {
        if (entry.state !== "failed" || !samePr(entry, from.raw)) return false;
        const failureKey = JSON.stringify([entry.id, entry.pr, entry.head || entry.head_short, entry.finished_at]);
        if (oldFailures.has(failureKey)) return false;
        if (entry.head) return matchesHead(entry, from.raw);
        // The live history omits full SHAs. Correlate the prior exact edge by gate ID.
        return entry.id != null && entry.id === to.raw.id
          && (!entry.head_short || fullSha(from.head).startsWith(String(entry.head_short).toLowerCase()));
      });
      if (headChanged || gateFailed || completedFailure) reverse.push({ from: to, to: pr });
    }
    return { forward, reverse, shipped };
  }

  function headingText(index, graph) {
    if (index === 2) return graph.prCount + " PRs · " + (graph.stages[2].length - graph.prCount) + " staged";
    if (index === 3) return graph.gateCount + " active";
    if (index === 4) return graph.mergedCount === null ? "" : String(graph.mergedCount);
    return String(graph.stages[index].length);
  }

