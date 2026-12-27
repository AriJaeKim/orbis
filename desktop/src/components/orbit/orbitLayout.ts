// Pure 2D orbital layout geometry, route Bezier math, and screen-space label collision avoidance.

import { projectOrbitPoint } from "../project-visualizer/projectVisualizerModel";
import {
  formatUtilization,
  type OrbitLabelMode,
  type OrbitNode,
  type OrbitNodeRole,
  type OrbitRoute,
} from "./types";

export const ORBIT_CANVAS_W = 640;
export const ORBIT_CANVAS_H = 560;
export const ORBIT_CX = ORBIT_CANVAS_W / 2;
export const ORBIT_CY = ORBIT_CANVAS_H / 2;

export const MIN_ZOOM = 0.6;
export const MAX_ZOOM = 2.4;
export const ZOOM_STEP = 0.2;

export const RING_RADII: readonly number[] = [0, 104, 178, 238];

export const ROLE_DEFAULT_RING: Record<OrbitNodeRole, number> = {
  hub: 0,
  provider: 1,
  machine: 2,
  harness: 3,
  safety: 3,
};

export const ROLE_RADIUS: Record<OrbitNodeRole, number> = {
  hub: 22,
  provider: 16,
  machine: 14,
  harness: 12,
  safety: 13,
};

export interface PlacedOrbitNode {
  node: OrbitNode;
  x: number;
  y: number;
  r: number;
  ring: number;
  angleRad: number;
}

export interface PlacedOrbitRoute {
  route: OrbitRoute;
  pathD: string;
  startX: number;
  startY: number;
  controlX: number;
  controlY: number;
  endX: number;
  endY: number;
}

export interface OrbitLayout {
  width: number;
  height: number;
  cx: number;
  cy: number;
  rings: readonly number[];
  placedNodes: PlacedOrbitNode[];
  placedRoutes: PlacedOrbitRoute[];
}

export interface ScreenBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ResolvedOrbitLabel {
  nodeId: string;
  text: string;
  /** SVG coordinates for the label anchor center (text-anchor="middle"). */
  x: number;
  y: number;
  /** Screen-space bounding box used for collision avoidance. */
  screenBox: ScreenBox;
  visible: boolean;
  nudged: boolean;
  suppressed: boolean;
  priority: number;
}

// The camera looks down on the orbital plane. Project rings and nodes together
// so route trimming, label placement and hit targets share screen coordinates.
function orbitPoint(radius: number, angle: number, yaw?: number) {
  const x = radius * Math.cos(angle);
  const z = radius * Math.sin(angle);
  if (yaw === undefined) return { x: ORBIT_CX + x, y: ORBIT_CY + z, scale: 1 };
  return projectOrbitPoint(x, 0, z, yaw, Math.PI / 4, ORBIT_CX, ORBIT_CY);
}

export function projectedRing(radius: number, yaw: number): string {
  const segments = 96;
  return Array.from({ length: segments }, (_, i) => {
    const { x, y } = orbitPoint(radius, 2 * Math.PI * i / segments, yaw);
    return x.toFixed(2) + "," + y.toFixed(2);
  }).join(" ");
}

export function clampZoom(zoom: number): number {
  if (!Number.isFinite(zoom)) return 1;
  return Math.round(Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, zoom)) * 100) / 100;
}

/**
 * Deterministic concentric orbital placement for all Fleet node roles.
 */
export function layoutOrbitConstellation(
  nodes: readonly OrbitNode[],
  routes: readonly OrbitRoute[],
  yaw?: number,
): OrbitLayout {
  const byRing = new Map<number, OrbitNode[]>();
  for (const node of nodes) {
    const ring = node.ringIndex ?? ROLE_DEFAULT_RING[node.role];
    const list = byRing.get(ring) ?? [];
    list.push(node);
    byRing.set(ring, list);
  }

  const placedNodes: PlacedOrbitNode[] = [];
  const nodeMap = new Map<string, PlacedOrbitNode>();

  for (const [ring, group] of Array.from(byRing.entries()).sort((a, b) => a[0] - b[0])) {
    const baseRadius = RING_RADII[ring] ?? RING_RADII[RING_RADII.length - 1];
    // Deterministic ordering within a ring: safety nodes grouped together on the upper-right arc if mixed with harness.
    const sorted = [...group].sort((a, b) => {
      if (a.role !== b.role) return a.role.localeCompare(b.role);
      return a.id.localeCompare(b.id);
    });

    const count = sorted.length;
    const angleOffset = ring === 1 ? -Math.PI / 2 : ring === 2 ? -Math.PI / 2 + Math.PI / 8 : -Math.PI / 2 + Math.PI / 12;

    sorted.forEach((node, idx) => {
      const r = ROLE_RADIUS[node.role];
      let angleRad: number;
      if (typeof node.angleDeg === "number" && Number.isFinite(node.angleDeg)) {
        angleRad = ((node.angleDeg - 90) * Math.PI) / 180;
      } else {
        angleRad = angleOffset + (count > 0 ? (2 * Math.PI * idx) / count : 0);
      }

      // If multiple hubs exist, place them in a tight inner formation so they don't overlap.
      const effectiveRadius = ring === 0 ? (count === 1 ? 0 : 28) : baseRadius;
      const point = orbitPoint(effectiveRadius, angleRad, yaw);
      const x = Math.round(point.x * 10) / 10;
      const y = Math.round(point.y * 10) / 10;
      const placed: PlacedOrbitNode = { node, x, y, r: r * point.scale, ring, angleRad };
      placedNodes.push(placed);
      nodeMap.set(node.id, placed);
    });
  }

  if (yaw !== undefined) placedNodes.sort((a, b) => a.y - b.y);
  const placedRoutes: PlacedOrbitRoute[] = [];
  routes.forEach((route, idx) => {
    const from = nodeMap.get(route.from);
    const to = nodeMap.get(route.to);
    if (!from || !to || from.node.id === to.node.id) return;

    const dx = to.x - from.x;
    const dy = to.y - from.y;
    const dist = Math.hypot(dx, dy);
    if (dist < 1) return;

    const ux = dx / dist;
    const uy = dy / dist;

    // Trim endpoints so paths start at source perimeter and arrowheads land cleanly at target perimeter.
    const startPad = from.r + 3;
    const endPad = to.r + 7;
    const startX = Math.round((from.x + ux * startPad) * 10) / 10;
    const startY = Math.round((from.y + uy * startPad) * 10) / 10;
    const endX = Math.round((to.x - ux * endPad) * 10) / 10;
    const endY = Math.round((to.y - uy * endPad) * 10) / 10;

    // Gentle quadratic curve perpendicular to the chord so bi-directional or adjacent routes separate cleanly.
    const midX = (startX + endX) / 2;
    const midY = (startY + endY) / 2;
    const curveSign = idx % 2 === 0 ? 1 : -1;
    const curveMag = Math.min(26, dist * 0.14) * curveSign;
    const controlX = Math.round((midX - uy * curveMag) * 10) / 10;
    const controlY = Math.round((midY + ux * curveMag) * 10) / 10;

    const pathD = `M ${startX} ${startY} Q ${controlX} ${controlY} ${endX} ${endY}`;
    placedRoutes.push({ route, pathD, startX, startY, controlX, controlY, endX, endY });
  });

  return {
    width: ORBIT_CANVAS_W,
    height: ORBIT_CANVAS_H,
    cx: ORBIT_CX,
    cy: ORBIT_CY,
    rings: RING_RADII.slice(1),
    placedNodes,
    placedRoutes,
  };
}

export function formatNodeLabelText(node: OrbitNode, mode: OrbitLabelMode): string {
  if (mode === "off") return "";
  if (mode === "compact") {
    const base = node.shortLabel ?? node.label;
    return base.length > 12 ? `${base.slice(0, 11)}…` : base;
  }
  const util = node.utilizationPct !== undefined ? ` · ${formatUtilization(node.utilizationPct)}` : "";
  return `${node.label}${util}`;
}

export function labelPriority(
  node: OrbitNode,
  selectedId: string | null,
  activeNodeIds: ReadonlySet<string>,
): number {
  if (node.id === selectedId) return 100;
  if (node.status === "active" || activeNodeIds.has(node.id)) {
    if (node.role === "hub") return 92;
    if (node.role === "provider") return 88;
    return 80;
  }
  if (node.role === "hub") return 70;
  if (node.role === "provider") return 60;
  if (node.role === "machine") return 40;
  if (node.role === "safety") return 35;
  return 30; // harness
}

export function boxesOverlap(a: ScreenBox, b: ScreenBox, gapPx = 4): boolean {
  return !(
    a.x + a.width + gapPx <= b.x ||
    b.x + b.width + gapPx <= a.x ||
    a.y + a.height + gapPx <= b.y ||
    b.y + b.height + gapPx <= a.y
  );
}

export interface ResolveOrbitLabelsOptions {
  placedNodes: readonly PlacedOrbitNode[];
  labelMode: OrbitLabelMode;
  selectedId: string | null;
  activeNodeIds: ReadonlySet<string>;
  /** Rendered viewport width in CSS pixels (e.g. 360–430 on mobile, 640+ on desktop). */
  viewportWidth: number;
  zoom?: number;
  canvasWidth?: number;
  canvasHeight?: number;
}

/**
 * Screen-space bounding-box collision avoidance for orbital node labels.
 *
 * Priority order: selected -> active -> hub/providers -> machines/workers.
 * Tries candidate slots around each node (default below, then nudged positions);
 * suppresses any remaining lower-priority label that cannot fit without overlapping.
 * Guarantee: ZERO visible labels overlap on 360px–430px (or any) viewports.
 */
export function resolveOrbitLabels({
  placedNodes,
  labelMode,
  selectedId,
  activeNodeIds,
  viewportWidth,
  zoom = 1,
  canvasWidth = ORBIT_CANVAS_W,
  canvasHeight = ORBIT_CANVAS_H,
}: ResolveOrbitLabelsOptions): ResolvedOrbitLabel[] {
  if (labelMode === "off") {
    return placedNodes.map(({ node, x, y }) => ({
      nodeId: node.id,
      text: "",
      x,
      y,
      screenBox: { x: 0, y: 0, width: 0, height: 0 },
      visible: false,
      nudged: false,
      suppressed: false,
      priority: labelPriority(node, selectedId, activeNodeIds),
    }));
  }

  const safeViewport = Math.max(240, viewportWidth);
  const scale = (safeViewport / canvasWidth) * clampZoom(zoom);
  const screenW = safeViewport;
  const screenH = (canvasHeight / canvasWidth) * safeViewport;

  // Approximate character width & pill height in CSS pixels (fixed readable minimum).
  const charPx = labelMode === "full" ? 6.6 : 6.2;
  const pillH = labelMode === "full" ? 20 : 18;
  const padX = 10;
  const gapPx = 4;

  const ranked = placedNodes
    .map((placed) => ({
      placed,
      priority: labelPriority(placed.node, selectedId, activeNodeIds),
    }))
    .sort((a, b) => {
      if (b.priority !== a.priority) return b.priority - a.priority;
      return a.placed.node.id.localeCompare(b.placed.node.id);
    });

  const acceptedBoxes: ScreenBox[] = [];
  const results = new Map<string, ResolvedOrbitLabel>();

  for (const { placed, priority } of ranked) {
    const { node, x, y, r } = placed;
    const text = formatNodeLabelText(node, labelMode);
    const boxW = Math.max(36, Math.ceil(text.length * charPx + padX * 2));
    const boxH = pillH;

    // Candidate offsets in SVG units relative to node center (default slot first: below node).
    const dyBase = r + 15;
    const dxSide = r + Math.ceil((boxW / 2) / Math.max(scale, 0.35)) + 6;
    const candidates: Array<{ dx: number; dy: number; nudged: boolean }> = [
      { dx: 0, dy: dyBase, nudged: false },
      { dx: 0, dy: -(r + 12), nudged: true },
      { dx: dxSide, dy: 4, nudged: true },
      { dx: -dxSide, dy: 4, nudged: true },
      { dx: dxSide * 0.75, dy: dyBase + 10, nudged: true },
      { dx: -dxSide * 0.75, dy: dyBase + 10, nudged: true },
      { dx: dxSide * 0.75, dy: -(r + 20), nudged: true },
      { dx: -dxSide * 0.75, dy: -(r + 20), nudged: true },
      { dx: 0, dy: dyBase + 22, nudged: true },
      { dx: 0, dy: -(r + 32), nudged: true },
    ];

    let placedLabel: ResolvedOrbitLabel | null = null;

    for (const cand of candidates) {
      const lx = Math.round((x + cand.dx) * 10) / 10;
      const ly = Math.round((y + cand.dy) * 10) / 10;
      const sx = lx * scale - boxW / 2;
      const sy = ly * scale - boxH / 2;
      const box: ScreenBox = {
        x: Math.round(sx * 10) / 10,
        y: Math.round(sy * 10) / 10,
        width: boxW,
        height: boxH,
      };

      // Keep inside viewport bounds with 2px margin.
      const inBounds =
        box.x >= 2 &&
        box.y >= 2 &&
        box.x + box.width <= screenW - 2 &&
        box.y + box.height <= screenH - 2;
      if (!inBounds) continue;

      const collides = acceptedBoxes.some((existing) => boxesOverlap(box, existing, gapPx));
      if (!collides) {
        acceptedBoxes.push(box);
        placedLabel = {
          nodeId: node.id,
          text,
          x: lx,
          y: ly,
          screenBox: box,
          visible: true,
          nudged: cand.nudged,
          suppressed: false,
          priority,
        };
        break;
      }
    }

    if (placedLabel) {
      results.set(node.id, placedLabel);
    } else {
      results.set(node.id, {
        nodeId: node.id,
        text,
        x,
        y: y + dyBase,
        screenBox: { x: 0, y: 0, width: boxW, height: boxH },
        visible: false,
        nudged: false,
        suppressed: true,
        priority,
      });
    }
  }

  return placedNodes.map(({ node }) => results.get(node.id)!);
}
