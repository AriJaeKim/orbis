// Main navigation as an ARIA tablist with roving focus: one tab is in the Tab order; arrow keys, Home and End move
// between tabs and select the one they land on (automatic activation).
import { useRef, type KeyboardEvent } from "react";

export interface NavTab<T extends string> {
  id: T;
  label: string;
}

/// Keys that move between tabs. Up/Down are accepted too, since the rail is vertical on wide screens.
const PREV_KEYS = new Set(["ArrowLeft", "ArrowUp"]);
const NEXT_KEYS = new Set(["ArrowRight", "ArrowDown"]);

/// Index the tablist should move to for `key`, wrapping at both ends; null when the key is not a navigation key.
export function nextTabIndex(key: string, current: number, count: number): number | null {
  if (count <= 0) return null;
  if (key === "Home") return 0;
  if (key === "End") return count - 1;
  const from = current >= 0 && current < count ? current : 0;
  if (PREV_KEYS.has(key)) return (from - 1 + count) % count;
  if (NEXT_KEYS.has(key)) return (from + 1) % count;
  return null;
}

export const tabId = (id: string): string => `tab-${id}`;
export const panelId = (id: string): string => `panel-${id}`;

export function NavTabs<T extends string>(props: {
  tabs: readonly NavTab<T>[];
  active: T;
  onSelect: (id: T) => void;
  onIntent?: (id: T) => void;
  label: string;
  orientation?: "horizontal" | "vertical";
}) {
  const { tabs, active, onSelect, onIntent, label, orientation = "horizontal" } = props;
  const refs = useRef<(HTMLButtonElement | null)[]>([]);
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const current = tabs.findIndex((t) => t.id === active);
    const next = nextTabIndex(e.key, current, tabs.length);
    if (next === null) return;
    e.preventDefault();
    onSelect(tabs[next].id);
    refs.current[next]?.focus();
  };
  return (
    <div className="tabs" role="tablist" aria-label={label} aria-orientation={orientation} onKeyDown={onKeyDown}>
      {tabs.map((t, i) => {
        const selected = t.id === active;
        return (
          <button
            key={t.id}
            ref={(el) => { refs.current[i] = el; }}
            type="button"
            role="tab"
            id={tabId(t.id)}
            aria-selected={selected}
            aria-controls={panelId(t.id)}
            tabIndex={selected ? 0 : -1}
            className={`nav-item${selected ? " active" : ""}`}
            onClick={() => onSelect(t.id)}
            onMouseEnter={() => onIntent?.(t.id)}
            onFocus={() => onIntent?.(t.id)}
          >
            {t.label}
          </button>
        );
      })}
    </div>
  );
}
