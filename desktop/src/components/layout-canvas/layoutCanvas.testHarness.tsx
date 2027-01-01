// Shared render harness for the layout-canvas tests. Import it first: it mocks react hooks with
// inspectable slots before DesktopLayoutCanvas loads.

import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, vi } from "vitest";
import { DesktopLayoutCanvas, type DesktopLayoutCanvasProps } from "./DesktopLayoutCanvas";
import {
  LAYOUT_MODULE_CATALOG,
  LAYOUT_STORAGE_VERSION,
  type LayoutCanvasState,
  type StorageLike,
} from "./layoutCanvasState";

type Cleanup = void | (() => void);
type Effect = () => Cleanup;
type StateSetter<T> = (update: T | ((previous: T) => T)) => void;

const hooks = vi.hoisted(() => ({
  state: [] as unknown[],
  refs: [] as { current: unknown }[],
  effects: [] as { deps?: readonly unknown[]; cleanup?: Cleanup }[],
  afterCommit: [] as (() => void)[],
  stateIndex: 0,
  refIndex: 0,
  effectIndex: 0,
  dirty: false,
  strictModeDoubleInvoke: false,
}));

// The desktop suite runs in Node with zero extra test dependencies. Render real
// markup while preserving stateful hooks so drag, resize, insert, minimize,
// remove, and reset flows can be exercised end-to-end.
vi.mock("react", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react")>()),
  useState<T>(initial?: T | (() => T)): [T, StateSetter<T>] {
    const slot = hooks.stateIndex++;
    if (!(slot in hooks.state)) {
      hooks.state[slot] = typeof initial === "function" ? (initial as () => T)() : initial;
    }
    const setState: StateSetter<T> = (update) => {
      const previous = hooks.state[slot] as T;
      let next: T;
      if (typeof update === "function") {
        const updater = update as (value: T) => T;
        if (hooks.strictModeDoubleInvoke) {
          updater(previous);
        }
        next = updater(previous);
      } else {
        next = update;
      }
      if (Object.is(previous, next)) return;
      hooks.state[slot] = next;
      hooks.dirty = true;
    };
    return [hooks.state[slot] as T, setState];
  },
  useRef<T>(initial: T): { current: T } {
    const slot = hooks.refIndex++;
    if (!(slot in hooks.refs)) {
      hooks.refs[slot] = { current: initial };
    }
    return hooks.refs[slot] as { current: T };
  },
  useEffect(effect: Effect, deps?: readonly unknown[]) {
    const slot = hooks.effectIndex++;
    const previous = hooks.effects[slot];
    if (
      deps &&
      previous?.deps?.length === deps.length &&
      deps.every((dep, index) => Object.is(dep, previous.deps?.[index]))
    ) {
      return;
    }
    hooks.afterCommit.push(() => {
      previous?.cleanup?.();
      hooks.effects[slot] = { deps, cleanup: effect() };
    });
  },
}));

export function createMemoryStorage(): StorageLike & { store: Map<string, string>; writes: string[] } {
  const store = new Map<string, string>();
  const writes: string[] = [];
  return {
    store,
    writes,
    getItem: (key) => store.get(key) ?? null,
    setItem: (key, value) => {
      writes.push(key);
      store.set(key, value);
    },
  };
}

export function restartCanvasHarness(): void {
  hooks.state.length = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.afterCommit.length = 0;
}

export function makeTwelveTileLayout(preset: LayoutCanvasState["preset"], suffix: string): LayoutCanvasState {
  const modules = LAYOUT_MODULE_CATALOG;
  return {
    version: LAYOUT_STORAGE_VERSION,
    preset,
    tiles: Array.from({ length: 12 }, (_, index) => {
      const spec = modules[index % modules.length];
      return {
        id: `${spec.id}-${suffix}-${index}`,
        moduleId: spec.id,
        colSpan: spec.defaultColSpan,
        rowSpan: spec.defaultRowSpan,
        order: 11 - index,
        ...(index % 2 === 0 ? { minimized: true } : {}),
      };
    }),
  };
}

export function expand(node: ReactNode): ReactElement<Record<string, unknown>>[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") {
    return expand((el.type as (p: unknown) => ReactNode)(el.props));
  }
  return [el, ...expand(el.props.children as ReactNode)];
}

export function renderCanvas(
  props: DesktopLayoutCanvasProps,
  attachRefs?: (tree: ReactElement<Record<string, unknown>>[]) => void,
): { html: string; tree: ReactElement<Record<string, unknown>>[] } {
  for (let pass = 0; pass < 10; pass += 1) {
    hooks.stateIndex = 0;
    hooks.refIndex = 0;
    hooks.effectIndex = 0;
    hooks.dirty = false;
    const viewEl = DesktopLayoutCanvas(props);
    const html = renderToStaticMarkup(viewEl);
    const tree = expand(viewEl);
    attachRefs?.(tree);
    for (const effect of hooks.afterCommit.splice(0)) effect();
    if (!hooks.dirty) {
      return { html, tree };
    }
  }
  throw new Error("DesktopLayoutCanvas did not settle after flushing effects");
}

export function findOne(
  tree: ReactElement<Record<string, unknown>>[],
  predicate: (el: ReactElement<Record<string, unknown>>) => boolean,
  description: string,
): ReactElement<Record<string, unknown>> {
  const match = tree.find(predicate);
  if (!match) throw new Error(`Expected element not found: ${description}`);
  return match;
}

export function tileOrderFromTree(tree: ReactElement<Record<string, unknown>>[]): string[] {
  return tree
    .filter((el) => el.type === "article" && typeof el.props["data-tile-id"] === "string")
    .map((el) => el.props["data-tile-id"] as string);
}

export function invokeHandler(
  el: ReactElement<Record<string, unknown>>,
  handlerName: string,
  event: Record<string, unknown> = {},
): void {
  const fn = el.props[handlerName] as ((ev: Record<string, unknown>) => void) | undefined;
  if (typeof fn !== "function") {
    throw new Error(`Handler ${handlerName} missing on <${String(el.type)}>`);
  }
  fn({
    preventDefault: () => undefined,
    stopPropagation: () => undefined,
    ...event,
  });
}

beforeEach(() => {
  hooks.state.length = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.afterCommit.length = 0;
  hooks.strictModeDoubleInvoke = false;
});

export { hooks };
