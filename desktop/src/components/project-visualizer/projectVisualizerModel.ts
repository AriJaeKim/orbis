export type ProjectThread = { id?: string; title?: string; status?: string };
export type ProjectQueueItem = { id?: string; title?: string; status?: string };
export type ProjectVisualizerData = {
  name?: string;
  orchestrator?: string;
  threads?: readonly ProjectThread[];
  queue?: readonly ProjectQueueItem[];
};
export type OrbitKind = "core" | "thread" | "queue";
export type ProjectOrbitNode = {
  id: string; kind: OrbitKind; label: string; fullTitle: string; status: string;
  color: string; active: boolean; radius: number; x: number; y: number; z: number; scale: number;
  hitRadius: number;
};
export type ProjectOrbitView = { width: number; height: number; yaw: number; pitch: number; time?: number };

const MAX_RING_NODES = 10;
export function projectStatusColor(kind: OrbitKind, status = "") {
  if (kind === "core") return "#34d399";
  if (kind === "thread") return status === "working" ? "#34d399" : status === "waiting" ? "#60a5fa" : "#94a3b8";
  if (status === "done") return "#34d399";
  if (status === "in_progress") return "#f59e0b";
  if (status === "needs_review") return "#38bdf8";
  return "#a78bfa";
}

/** 2.5D perspective projection matching the live Orbis instrument. */
export function projectOrbitPoint(x: number, y: number, z: number, yaw: number, pitch: number, cx: number, cy: number) {
  const rx = x * Math.cos(yaw) - z * Math.sin(yaw);
  const rz0 = x * Math.sin(yaw) + z * Math.cos(yaw);
  const ry = y * Math.cos(pitch) - rz0 * Math.sin(pitch);
  const rz = y * Math.sin(pitch) + rz0 * Math.cos(pitch);
  const scale = 460 / (460 + rz + 140);
  return { x: cx + rx * scale, y: cy + ry * scale, z: rz, scale };
}

export function layoutProjectNodes(project: ProjectVisualizerData, view: ProjectOrbitView): ProjectOrbitNode[] {
  const { width, height, yaw, pitch, time = 0 } = view;
  if (!(width > 0 && height > 0)) return [];
  const cx = width * 0.5; const cy = height * 0.52; const minDim = Math.min(width, height);
  const innerR = minDim * 0.34; const outerR = minDim * 0.54;
  const projectPoint = (x: number, y: number, z: number) => projectOrbitPoint(x, y, z, yaw, pitch, cx, cy);
  const nodes: ProjectOrbitNode[] = [];
  const coreName = project.orchestrator || "Orchestrator";
  const core = projectPoint(0, 0, 0);
  nodes.push({ id: "core", kind: "core", label: coreName.slice(0, 14), fullTitle: coreName,
    status: project.name || "Core Orchestrator", color: projectStatusColor("core", "working"), active: true,
    radius: 14.5, ...core, hitRadius: 20 });
  const threads = (project.threads || []).slice(0, MAX_RING_NODES);
  threads.forEach((thread, index) => {
    const status = thread.status || "idle"; const angle = index / Math.max(1, threads.length) * Math.PI * 2 + time * 0.28;
    const point = projectPoint(Math.cos(angle) * innerR, Math.sin(time * 1.5 + index * 1.3) * 4, Math.sin(angle) * innerR);
    const title = thread.title || "Thread";
    nodes.push({ id: thread.id ? `th:${thread.id}` : `th:${index}`, kind: "thread", label: title.slice(0, 15), fullTitle: title,
      status: status.toUpperCase(), color: projectStatusColor("thread", status), active: status === "working",
      radius: status === "working" ? 7.8 : 6.4, ...point, hitRadius: Math.max(12, 6.4 * point.scale * 1.15 + 6) });
  });
  const queue = (project.queue || []).slice(0, MAX_RING_NODES);
  queue.forEach((item, index) => {
    const status = item.status || "queued"; const angle = index / Math.max(1, queue.length) * Math.PI * 2 - time * 0.16 + 0.45;
    const point = projectPoint(Math.cos(angle) * outerR, Math.cos(time * 1.2 + index * 1.1) * 5, Math.sin(angle) * outerR);
    const title = item.title || "Task";
    nodes.push({ id: item.id ? `q:${item.id}` : `q:${index}`, kind: "queue", label: title.slice(0, 14), fullTitle: title,
      status: status.replace("_", " ").toUpperCase(), color: projectStatusColor("queue", status), active: status === "in_progress",
      radius: status === "in_progress" ? 6.8 : 5.4, ...point, hitRadius: Math.max(12, 5.4 * point.scale * 1.15 + 6) });
  });
  return sortProjectNodesByDepth(nodes);
}

/** Back-to-front order, with the nearest node last for hit-testing. */
export function sortProjectNodesByDepth<T extends { z: number }>(nodes: readonly T[]): T[] {
  return [...nodes].sort((a, b) => b.z - a.z);
}

export function hitTestProjectNode(nodes: readonly ProjectOrbitNode[], x: number, y: number): ProjectOrbitNode | null {
  for (let index = nodes.length - 1; index >= 0; index -= 1) {
    const node = nodes[index];
    if ((x - node.x) ** 2 + (y - node.y) ** 2 <= node.hitRadius ** 2) return node;
  }
  return null;
}
