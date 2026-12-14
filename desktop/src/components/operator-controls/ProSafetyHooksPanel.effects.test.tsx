import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { ProSafetyHooksPanel, type ProSafetyHooksPanelProps } from "./ProSafetyHooksPanel";
import type { ProSafetyConfig } from "./proSafetyState";
import type { StorageLike } from "./storage";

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
}));

// The desktop suite runs in Node. Render real markup while flushing state, ref,
// and effect slots so async host authorization flows can be exercised end-to-end.
vi.mock("react", async (importOriginal) => ({
  ...await importOriginal<typeof import("react")>(),
  useId: () => "pro-safety-test-id",
  useState<T>(initial?: T | (() => T)): [T, StateSetter<T>] {
    const slot = hooks.stateIndex++;
    if (!(slot in hooks.state)) {
      hooks.state[slot] = typeof initial === "function" ? (initial as () => T)() : initial;
    }
    const setState: StateSetter<T> = (update) => {
      const previous = hooks.state[slot] as T;
      const next = typeof update === "function" ? (update as (value: T) => T)(previous) : update;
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
    if (deps && previous?.deps?.length === deps.length &&
      deps.every((dep, index) => Object.is(dep, previous.deps?.[index]))) return;
    hooks.afterCommit.push(() => {
      previous?.cleanup?.();
      hooks.effects[slot] = { deps, cleanup: effect() };
    });
  },
}));

function createMemoryStorage(): StorageLike {
  const store = new Map<string, string>();
  return {
    getItem: (key) => store.get(key) ?? null,
    setItem: (key, value) => {
      store.set(key, value);
    },
  };
}

function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") return expand((el.type as (p: unknown) => ReactNode)(el.props));
  return [el, ...expand(el.props.children as ReactNode)];
}

function renderPanel(props: ProSafetyHooksPanelProps): { html: string; tree: ReactElement[] } {
  for (let pass = 0; pass < 10; pass++) {
    hooks.stateIndex = 0;
    hooks.refIndex = 0;
    hooks.effectIndex = 0;
    hooks.dirty = false;
    const viewEl = ProSafetyHooksPanel(props);
    const html = renderToStaticMarkup(viewEl);
    for (const effect of hooks.afterCommit.splice(0)) effect();
    if (!hooks.dirty) {
      return { html, tree: expand(viewEl) };
    }
  }
  throw new Error("ProSafetyHooksPanel did not settle after flushing effects");
}

function findButtonByText(tree: ReactElement[], text: string): ReactElement<Record<string, unknown>> {
  const button = tree.find((el) => el.type === "button" && el.props.children === text);
  if (!button) throw new Error(`Button "${text}" not found`);
  return button;
}

function findByAriaLabel(tree: ReactElement[], label: string): ReactElement<Record<string, unknown>> {
  const found = tree.find((el) => el.props["aria-label"] === label);
  if (!found) throw new Error(`Element with aria-label="${label}" not found`);
  return found;
}

beforeEach(() => {
  hooks.state.length = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.afterCommit.length = 0;
});

describe("ProSafetyHooksPanel host confirmation lifecycle", () => {
  it("preserves the confirmed bypass warning while a re-arm request is pending or refused and surfaces the refusal error", async () => {
    const storage = createMemoryStorage();
    let resolvePending: ((value: ProSafetyConfig | null) => void) | undefined;
    let rejectPending: ((reason?: unknown) => void) | undefined;
    let attempt = 0;

    const onAuthorizeSafetyChange = vi.fn((draft: ProSafetyConfig): Promise<ProSafetyConfig | null> => {
      attempt += 1;
      if (attempt === 1) {
        // Confirm Master Disable Hooks ON
        return Promise.resolve({
          masterDisableHooks: draft.masterDisableHooks,
          enabledById: { ...draft.enabledById },
        });
      }
      if (attempt === 2) {
        // Pending re-arm request that the host refuses with null
        return new Promise<ProSafetyConfig | null>((resolve) => {
          resolvePending = resolve;
        });
      }
      if (attempt === 3) {
        // Second re-arm attempt that throws/rejects
        return new Promise<ProSafetyConfig | null>((_resolve, reject) => {
          rejectPending = reject;
        });
      }
      // Final re-arm succeeds with verified host state
      return Promise.resolve({
        masterDisableHooks: draft.masterDisableHooks,
        enabledById: { ...draft.enabledById },
      });
    });

    const props: ProSafetyHooksPanelProps = { storage, onAuthorizeSafetyChange };

    // 1. Toggle Master Disable ON and confirm with the host.
    let rendered = renderPanel(props);
    (findByAriaLabel(rendered.tree, "Master Disable All Hooks").props.onClick as () => void)();
    rendered = renderPanel(props);
    expect(rendered.html).not.toContain('data-testid="hooks-disabled-warning"');

    await (findButtonByText(rendered.tree, "Request host authorization").props.onClick as () => Promise<void>)();
    rendered = renderPanel(props);
    expect(rendered.html).toContain("Host confirmed");
    expect(rendered.html).toContain('data-testid="hooks-disabled-warning"');
    expect(rendered.html).toContain("Master setting off");
    expect(rendered.html).toContain("The host saved the master disable setting");

    // 2. Toggle Master Disable OFF to draft a re-arm, then start authorization.
    (findByAriaLabel(rendered.tree, "Master Disable All Hooks").props.onClick as () => void)();
    rendered = renderPanel(props);
    expect(rendered.html).toContain("Draft · Pending host confirmation");
    expect(rendered.html).toContain('data-testid="hooks-disabled-warning"');

    const refusedNullRequest = (
      findButtonByText(rendered.tree, "Request host authorization").props.onClick as () => Promise<void>
    )();

    // While waiting for host response, last confirmed bypass warning MUST remain visible.
    rendered = renderPanel(props);
    expect(rendered.html).toContain("Waiting for host…");
    expect(rendered.html).toContain('data-testid="hooks-disabled-warning"');
    expect(rendered.html).toContain("Master setting off");
    expect(rendered.html).toContain("The host saved the master disable setting");
    expect(rendered.html).not.toContain("Host status unknown");

    // 3. Host refuses by returning null: warning persists and refusal alert is surfaced.
    resolvePending?.(null);
    await refusedNullRequest;
    rendered = renderPanel(props);
    expect(rendered.html).toContain('data-testid="hooks-disabled-warning"');
    expect(rendered.html).toContain("Master setting off");
    expect(rendered.html).toContain("The host saved the master disable setting");
    expect(rendered.html).toContain("Draft · Pending host confirmation");
    expect(rendered.html).toContain("The host did not confirm this safety change.");
    expect(findButtonByText(rendered.tree, "Request host authorization").props.disabled).toBe(false);

    // 4. Host refuses by rejecting: warning still persists and refusal alert is surfaced.
    const refusedRejectRequest = (
      findButtonByText(rendered.tree, "Request host authorization").props.onClick as () => Promise<void>
    )();
    rejectPending?.(new Error("Host authorization denied"));
    await refusedRejectRequest;
    rendered = renderPanel(props);
    expect(rendered.html).toContain('data-testid="hooks-disabled-warning"');
    expect(rendered.html).toContain("Master setting off");
    expect(rendered.html).toContain("The host did not confirm this safety change.");

    // 5. Once the host returns a verified re-armed config, warning and error clear cleanly.
    await (findButtonByText(rendered.tree, "Request host authorization").props.onClick as () => Promise<void>)();
    rendered = renderPanel(props);
    expect(rendered.html).toContain("Host confirmed");
    expect(rendered.html).toContain("5/5 hooks selected");
    expect(rendered.html).toContain("enforcement are unverified");
    expect(rendered.html).not.toMatch(/Hooks Active|>Active<|>Bypassed</);
    expect(rendered.html).not.toContain('data-testid="hooks-disabled-warning"');
    expect(rendered.html).not.toContain("The host did not confirm this safety change.");
  });
});
