export type Point = { x: number; y: number };
export type Viewport = { width: number; height: number };
export type Bounds = Point & Viewport;
export type Transform = { tx: number; ty: number; scale: number };

export const MIN_SCALE = 0.2;
export const MAX_SCALE = 2;
export const INITIAL_TRANSFORM: Transform = { tx: 0, ty: 0, scale: 1 };

function clampScale(scale: number): number {
  return Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale));
}

function isFinitePoint(point: Point): boolean {
  return Number.isFinite(point.x) && Number.isFinite(point.y);
}

function isValidTransform({ tx, ty, scale }: Transform): boolean {
  return Number.isFinite(tx) && Number.isFinite(ty) && Number.isFinite(scale) && scale > 0;
}

export function pan(transform: Transform, delta: Point): Transform {
  if (!isValidTransform(transform) || !isFinitePoint(delta)) return transform;
  return { ...transform, tx: transform.tx + delta.x, ty: transform.ty + delta.y };
}

export function zoomAt(transform: Transform, anchor: Point, factor: number): Transform {
  if (!isValidTransform(transform) || !isFinitePoint(anchor) || !Number.isFinite(factor) || factor <= 0) {
    return transform;
  }
  const scale = clampScale(transform.scale * factor);
  const ratio = scale / transform.scale;
  return {
    tx: anchor.x - (anchor.x - transform.tx) * ratio,
    ty: anchor.y - (anchor.y - transform.ty) * ratio,
    scale,
  };
}

export function pinch(transform: Transform, before: Point[], after: Point[]): Transform {
  if (!isValidTransform(transform) || before.length < 2 || after.length < 2 ||
      !before.every(isFinitePoint) || !after.every(isFinitePoint)) return transform;

  const center = ([a, b]: Point[]) => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 });
  const distance = ([a, b]: Point[]) => Math.hypot(a.x - b.x, a.y - b.y);
  const start = center(before);
  const end = center(after);
  const startDistance = distance(before);
  const endDistance = distance(after);
  const factor = startDistance && endDistance ? endDistance / startDistance : 1;
  return pan(zoomAt(transform, start, factor), { x: end.x - start.x, y: end.y - start.y });
}

export function fitAll(viewport: Viewport, contentBounds: Bounds): Transform {
  if (!isFinitePoint(contentBounds) ||
      ![viewport.width, viewport.height, contentBounds.width, contentBounds.height]
        .every(value => Number.isFinite(value) && value > 0)) return INITIAL_TRANSFORM;

  const padding = Math.min(24, viewport.width / 8, viewport.height / 8);
  const scale = clampScale(Math.min(
    (viewport.width - 2 * padding) / contentBounds.width,
    (viewport.height - 2 * padding) / contentBounds.height,
  ));
  return {
    tx: viewport.width / 2 - (contentBounds.x + contentBounds.width / 2) * scale,
    ty: viewport.height / 2 - (contentBounds.y + contentBounds.height / 2) * scale,
    scale,
  };
}

export const DEFAULT_STAGES = ["Intake", "Planning", "Implementation", "Review", "Delivery"] as const;
export const STAGE_WIDTH = 164;
export const STAGE_HEIGHT = 60;
export const STAGE_GAP = 44;
export const CONTENT_BOUNDS: Bounds = {
  x: 0,
  y: 0,
  width: DEFAULT_STAGES.length * (STAGE_WIDTH + STAGE_GAP) - STAGE_GAP,
  height: STAGE_HEIGHT,
};
