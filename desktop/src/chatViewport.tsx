// Chat viewport helpers: open at the bottom, keep a scrolled-up reader in place,
// mount only a bounded tail of long lists, and apply stream deltas once per frame.

import {
  Children, isValidElement, memo, useEffect, useLayoutEffect, useRef, useState,
  type HTMLAttributes, type ReactNode, type Ref, type RefObject,
} from "react";
import type { ParsedSseEvent } from "./daemonApi";

export const TAIL_SIZE = 40;
export const PAGE_SIZE = 30;
export const NEAR_BOTTOM_PX = 64;

const useDomLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;

/** Re-pins a bottom-following list after late layout: images loading or a hidden panel reopening. */
export function useRepin(ref: RefObject<HTMLElement>, atBottom: RefObject<boolean>) {
  // eslint-disable-next-line no-restricted-syntax -- DOM load/resize subscriptions on the list element
  useEffect(() => {
    const el = ref.current;
    if (!el) return undefined;
    const pin = () => { if (atBottom.current) el.scrollTop = el.scrollHeight; };
    el.addEventListener("load", pin, true);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(pin);
    observer?.observe(el);
    return () => { el.removeEventListener("load", pin, true); observer?.disconnect(); };
  }, [ref, atBottom]);
}

/** Starts at the bottom for each `scope` and each new `sendKey`; otherwise follows only near the bottom. */
export function useStickToBottom<T extends HTMLElement>(scope: string, signal: unknown, sendKey?: string) {
  const ref = useRef<T>(null);
  const atBottom = useRef(true);
  const seen = useRef({ scope, sendKey });
  useDomLayoutEffect(() => {
    if (seen.current.scope !== scope || seen.current.sendKey !== sendKey) atBottom.current = true;
    seen.current = { scope, sendKey };
    const el = ref.current;
    if (el && atBottom.current) el.scrollTop = el.scrollHeight;
  }, [scope, signal, sendKey]);
  useRepin(ref, atBottom);
  const onScroll = () => {
    const el = ref.current;
    if (el) atBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight <= NEAR_BOTTOM_PX;
  };
  return { ref, onScroll };
}

export interface TailListProps<T> extends Omit<HTMLAttributes<HTMLElement>, "children"> {
  as: "ol" | "div";
  listRef?: Ref<HTMLElement>;
  items: readonly T[];
  /** Stable identity across appends and prepends. */
  identity: (item: T) => string;
  /** Changing the scope (thread) returns the window to the tail. */
  scope: string;
  renderItem: (item: T) => ReactNode;
  empty?: ReactNode;
}

/** Scroll container that mounts the newest `TAIL_SIZE` items and reveals older ones on demand. */
export function TailList<T>({
  as, listRef, items, identity, scope, renderItem, empty, onScroll, ...rest
}: TailListProps<T>) {
  const own = useRef<HTMLElement | null>(null);
  const [pin, setPin] = useState<{ scope: string; anchor: string | null }>({ scope, anchor: null });
  const anchor = pin.scope === scope ? pin.anchor : null;
  const found = anchor === null ? -1 : items.findIndex((item) => identity(item) === anchor);
  const start = found >= 0 ? found : Math.max(0, items.length - TAIL_SIZE);
  const heightBefore = useRef<number | null>(null);
  const last = useRef<{ scope: string; first: string; start: number } | null>(null);
  const first = items.length ? identity(items[0]) : "";
  const wasNearBottom = useRef(true);

  const anchorAt = (index: number) => setPin({ scope, anchor: items[index] ? identity(items[index]) : null });

  useDomLayoutEffect(() => {
    const el = own.current;
    if (el && heightBefore.current !== null) el.scrollTop += el.scrollHeight - heightBefore.current;
    heightBefore.current = null;
  }, [start]);

  // A history page prepended by the host must show up, not land above the window:
  // reveal at least the prepended span and keep the reader's rows where they were.
  useDomLayoutEffect(() => {
    const prior = last.current;
    // The previous thread's scroll position must not release rows revealed in this one.
    if (prior && prior.scope !== scope) wasNearBottom.current = true;
    const shifted = prior && prior.scope === scope && prior.first && prior.first !== first
      ? items.findIndex((item) => identity(item) === prior.first) : -1;
    if (prior && shifted > 0) {
      const target = Math.min(start, Math.max(0, prior.start + shifted - Math.max(PAGE_SIZE, shifted)));
      if (target < start) heightBefore.current = own.current?.scrollHeight ?? null;
      anchorAt(target);
    }
    last.current = { scope, first, start };
  }, [scope, first, items.length, start]);

  const setRef = (el: HTMLElement | null) => {
    own.current = el;
    if (typeof listRef === "function") listRef(el);
    else if (listRef) (listRef as { current: HTMLElement | null }).current = el;
  };
  const older = () => {
    heightBefore.current = own.current?.scrollHeight ?? null;
    anchorAt(Math.max(0, start - PAGE_SIZE));
  };
  const Container = as as "div";
  const Row = (as === "ol" ? "li" : "div") as "div";

  return (
    <Container
      {...rest}
      ref={setRef}
      onScroll={(event) => {
        const el = event.currentTarget;
        // Freeze the window while the reader is scrolled up so arriving items do not shift it.
        // Only a return to the bottom releases it: scroll events while already there
        // (layout, a prepend adjustment) must not hide rows the host just revealed.
        const near = el.scrollHeight - el.scrollTop - el.clientHeight <= NEAR_BOTTOM_PX;
        if (!near && anchor === null) anchorAt(start);
        else if (near && !wasNearBottom.current && anchor !== null) setPin({ scope, anchor: null });
        wasNearBottom.current = near;
        onScroll?.(event);
      }}
    >
      {start > 0 && (
        <Row className="chat-window-bar">
          <button type="button" className="btn" data-action="load-older" onClick={older}>
            Load older messages ({start})
          </button>
        </Row>
      )}
      {items.length === 0 ? empty : items.slice(start).map(renderItem)}
    </Container>
  );
}

type WindowedListProps = HTMLAttributes<HTMLUListElement> & { step?: number; keep?: ReadonlySet<string> };

/** List that mounts `step` rows at a time; rows whose keys are in `keep` are always mounted. */
export function WindowedList({ children, step = TAIL_SIZE, keep, ...rest }: WindowedListProps) {
  // Short lists stay a plain hook-free <ul>, which the drawer's element-tree consumers rely on.
  if (Children.count(children) <= step) return <ul {...rest}>{children}</ul>;
  return <PagedList {...rest} step={step} keep={keep}>{children}</PagedList>;
}

/** Undoes `Children.toArray` key encoding: a ".$" prefix, "=" as "=0" and ":" as "=2". */
function rawKey(key: unknown) {
  return String(key).replace(/^\.\$/, "").replace(/=([02])/g, (_, code) => (code === "2" ? ":" : "="));
}

function PagedList({ children, step = TAIL_SIZE, keep, ...rest }: WindowedListProps) {
  const [limit, setLimit] = useState(step);
  const rows = Children.toArray(children);
  const shown = rows.filter((row, index) =>
    index < limit || (isValidElement(row) && keep?.has(rawKey(row.key))));
  const hidden = rows.length - shown.length;
  return (
    <ul {...rest}>
      {shown}
      {hidden > 0 && (
        <li className="chat-window-bar">
          <button type="button" className="btn" data-action="show-more" onClick={() => setLimit(limit + step)}>
            Show {Math.min(step, hidden)} more
          </button>
        </li>
      )}
    </ul>
  );
}

/** Skips re-rendering a panel that stays hidden; it catches up when shown again. */
export const SkipWhileHidden = memo(
  function SkipWhileHidden({ children }: { active: boolean; children: ReactNode }) { return <>{children}</>; },
  (prev, next) => !prev.active && !next.active,
);

/** Queues stream deltas and applies them in one commit per animation frame (paused while hidden). */
export function createDeltaBatcher(apply: (events: ParsedSseEvent[]) => void) {
  let queue: ParsedSseEvent[] = [];
  let frame: number | null = null;
  const framed = typeof requestAnimationFrame === "function";
  const flush = () => {
    if (frame !== null) (framed ? cancelAnimationFrame : clearTimeout)(frame);
    frame = null;
    if (!queue.length) return;
    const batch = queue;
    queue = [];
    apply(batch);
  };
  const push = (parsed: ParsedSseEvent) => {
    const prior = queue[queue.length - 1];
    const a = prior?.event;
    const b = parsed.event;
    if (a?.type === "thread_message_delta" && b.type === "thread_message_delta" &&
      a.thread_id === b.thread_id && a.message_id === b.message_id) {
      queue[queue.length - 1] = { ...parsed, event: { ...b, delta: a.delta + b.delta } };
    } else queue.push(parsed);
    if (frame === null) {
      frame = framed ? requestAnimationFrame(flush) : (setTimeout(flush, 16) as unknown as number);
    }
  };
  return { push, flush };
}
