export interface GridChildElement {
  id: string;
  title: string;
}

export interface GridCardItem {
  id: string;
  title: string;
  colSpan?: 1 | 2;
  visible?: boolean;
  /** Optional nested elements inside this card that can be dragged out to another card or onto the main grid. */
  elements?: readonly GridChildElement[];
}

export type ElementPlacementMap = Record<string, string | null>;

export const LONG_PRESS_MS = 350;
export const GRID_ORDER_KEY = "fleet-watch.dashboard-grid.order";
export const GRID_ELEMENT_PLACEMENTS_KEY = "fleet-watch.dashboard-grid.element-placements";
export const GRID_ELEMENT_DRAG_MIME = "application/x-orbis-grid-element";
const MOVE_TOLERANCE_PX = 8;

export function resetOrder(cards: readonly GridCardItem[]): string[] {
  return cards.map(({ id }) => id);
}

export function restoreOrder(value: unknown, defaults: readonly string[]): string[] {
  const known = new Set(defaults);
  if (!Array.isArray(value) ||
      value.some(id => typeof id !== "string" || !known.has(id)) ||
      new Set(value).size !== value.length) {
    return [...defaults];
  }
  const saved = new Set(value);
  return [...value, ...defaults.filter(id => !saved.has(id))];
}

export function loadOrder(defaults: readonly string[], key = GRID_ORDER_KEY): string[] {
  try {
    return restoreOrder(JSON.parse(window.localStorage.getItem(key) ?? "null"), defaults);
  } catch {
    return [...defaults];
  }
}

export function saveOrder(order: readonly string[], key = GRID_ORDER_KEY): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(order));
  } catch {
    // Reordering remains available when storage is blocked.
  }
}

export function moveCard(order: readonly string[], id: string, targetIndex: number): string[] {
  const result = [...order];
  const index = result.indexOf(id);
  if (index >= 0 && Number.isInteger(targetIndex) && targetIndex >= 0 && targetIndex < result.length) {
    result.splice(index, 1);
    result.splice(targetIndex, 0, id);
  }
  return result;
}

export function moveCardUp(order: readonly string[], id: string): string[] {
  return moveCard(order, id, order.indexOf(id) - 1);
}

export function moveCardDown(order: readonly string[], id: string): string[] {
  return moveCard(order, id, order.indexOf(id) + 1);
}

/** Build the default map of child element ID -> original parent card ID. */
export function createDefaultElementPlacements(cards: readonly GridCardItem[]): ElementPlacementMap {
  const map: ElementPlacementMap = {};
  for (const card of cards) {
    if (!card.elements) continue;
    for (const element of card.elements) {
      map[element.id] = card.id;
    }
  }
  return map;
}

/** Validate untrusted stored element placements against current cards (null = detached onto main grid). */
export function restoreElementPlacements(
  value: unknown,
  cards: readonly GridCardItem[],
): ElementPlacementMap {
  const defaults = createDefaultElementPlacements(cards);
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return defaults;
  }
  const knownCards = new Set(cards.map((card) => card.id));
  const record = value as Record<string, unknown>;
  const restored: ElementPlacementMap = { ...defaults };
  for (const elementId of Object.keys(defaults)) {
    const rawParent = record[elementId];
    if (rawParent === null) {
      restored[elementId] = null;
    } else if (typeof rawParent === "string" && knownCards.has(rawParent)) {
      restored[elementId] = rawParent;
    }
  }
  return restored;
}

export function loadElementPlacements(
  cards: readonly GridCardItem[],
  key = GRID_ELEMENT_PLACEMENTS_KEY,
): ElementPlacementMap {
  try {
    return restoreElementPlacements(JSON.parse(window.localStorage.getItem(key) ?? "null"), cards);
  } catch {
    return createDefaultElementPlacements(cards);
  }
}

export function saveElementPlacements(
  placements: ElementPlacementMap,
  key = GRID_ELEMENT_PLACEMENTS_KEY,
): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(placements));
  } catch {
    // Reordering remains available when storage is blocked.
  }
}

/** Detach a child element OUT of its parent card onto the main dashboard grid. */
export function detachGridElement(
  placements: ElementPlacementMap,
  elementId: string,
): ElementPlacementMap {
  if (!(elementId in placements) || placements[elementId] === null) return placements;
  return { ...placements, [elementId]: null };
}

/** Move a child element into another card container (from another card or from the main grid). */
export function moveGridElementToCard(
  placements: ElementPlacementMap,
  elementId: string,
  targetCardId: string,
  cards: readonly GridCardItem[],
): ElementPlacementMap {
  if (!(elementId in placements)) return placements;
  if (!cards.some((card) => card.id === targetCardId)) return placements;
  if (placements[elementId] === targetCardId) return placements;
  return { ...placements, [elementId]: targetCardId };
}

/** Cleanly return a single moved/detached element back to its original parent card. */
export function returnGridElementToOrigin(
  placements: ElementPlacementMap,
  elementId: string,
  cards: readonly GridCardItem[],
): ElementPlacementMap {
  const defaults = createDefaultElementPlacements(cards);
  if (!(elementId in defaults) || placements[elementId] === defaults[elementId]) return placements;
  return { ...placements, [elementId]: defaults[elementId] };
}

export interface Point {
  x: number;
  y: number;
}

export interface GridDrag {
  id: string;
  targetIndex: number;
}

export class GridHold {
  private timer?: ReturnType<typeof setTimeout>;
  private origin?: Point;
  private drag: GridDrag | null = null;

  constructor(private readonly onChange: (drag: GridDrag | null) => void) {}

  pointerDown(id: string, index: number, point: Point): void {
    this.cancel();
    this.origin = point;
    this.timer = setTimeout(() => {
      this.timer = undefined;
      this.drag = { id, targetIndex: index };
      this.onChange(this.drag);
    }, LONG_PRESS_MS);
  }

  pointerMove(point: Point, targetIndex?: number): void {
    if (this.drag) {
      if (targetIndex !== undefined && targetIndex !== this.drag.targetIndex) {
        this.drag = { ...this.drag, targetIndex };
        this.onChange(this.drag);
      }
    } else if (this.origin &&
      Math.hypot(point.x - this.origin.x, point.y - this.origin.y) > MOVE_TOLERANCE_PX) {
      this.cancel();
    }
  }

  get dragging(): boolean {
    return this.drag !== null;
  }

  drop(): GridDrag | null {
    const drag = this.drag;
    this.cancel();
    return drag;
  }

  cancel(): void {
    clearTimeout(this.timer);
    this.timer = undefined;
    this.origin = undefined;
    if (this.drag) {
      this.drag = null;
      this.onChange(null);
    }
  }
}
