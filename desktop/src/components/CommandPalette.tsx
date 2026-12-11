import { useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import "./commandPalette.css";

export interface CommandPaletteAction {
  id: string;
  label: string;
  category?: string;
  keywords?: readonly string[];
  shortcut?: string;
  disabled?: boolean;
  onSelect: () => void;
}

export interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  actions: readonly CommandPaletteAction[];
  placeholder?: string;
}

/**
 * Compute a deterministic fuzzy match score (higher is better), or null when `query` does not match `text`.
 * Substring matches outrank scattered subsequence matches; word-boundary hits add a small bonus.
 */
export function fuzzyMatchScore(query: string, text: string): number | null {
  const q = query.trim().toLowerCase();
  if (!q) return 0;
  const target = text.toLowerCase();
  const exactIdx = target.indexOf(q);
  if (exactIdx !== -1) {
    return 1000 - exactIdx * 2 + (exactIdx === 0 ? 50 : 0);
  }

  let qi = 0;
  let score = 0;
  let consecutive = 0;
  for (let ti = 0; ti < target.length && qi < q.length; ti += 1) {
    if (target[ti] === q[qi]) {
      consecutive += 1;
      const atBoundary = ti === 0 || target[ti - 1] === " " || target[ti - 1] === "/" || target[ti - 1] === "-";
      score += 10 + consecutive * 6 + (atBoundary ? 8 : 0);
      qi += 1;
    } else {
      consecutive = 0;
    }
  }
  return qi === q.length ? score : null;
}

export function filterCommandActions(
  actions: readonly CommandPaletteAction[],
  query: string,
): CommandPaletteAction[] {
  const q = query.trim();
  if (!q) return [...actions];

  const scored: { action: CommandPaletteAction; score: number; index: number }[] = [];
  for (let i = 0; i < actions.length; i += 1) {
    const action = actions[i];
    const haystack = [action.label, action.category ?? "", ...(action.keywords ?? [])].join(" ");
    const labelScore = fuzzyMatchScore(q, action.label);
    const fullScore = fuzzyMatchScore(q, haystack);
    const best = labelScore !== null
      ? labelScore + 100
      : fullScore;
    if (best !== null) {
      scored.push({ action, score: best, index: i });
    }
  }

  scored.sort((a, b) => b.score - a.score || a.index - b.index);
  return scored.map((entry) => entry.action);
}

export function useCommandPaletteShortcut(toggle: () => void) {
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const { ctrlKey, metaKey, altKey, key } = event;
      // Printable keys follow the browser's normal input path. Escape is handled by the dialog.
      if (!ctrlKey && !metaKey && !altKey &&
          (key.length === 1 || (key.length === 2 && (key.codePointAt(0) ?? 0) > 0xffff))) return;
      if ((ctrlKey || metaKey) && !altKey && key.toLowerCase() === "k") {
        event.preventDefault();
        toggle();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [toggle]);
}

export function CommandPalette({
  open,
  onClose,
  actions,
  placeholder = "Type a command or jump to view…",
}: CommandPaletteProps) {
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  const filtered = useMemo(() => filterCommandActions(actions, query), [actions, query]);

  useEffect(() => {
    if (!open) return;
    setQuery("");
    setActiveIndex(0);
    inputRef.current?.focus();
  }, [open]);

  useEffect(() => {
    setActiveIndex((prev) => {
      if (filtered.length === 0) return 0;
      return prev >= filtered.length ? 0 : prev;
    });
  }, [filtered.length]);

  if (!open) return null;

  const activeAction = filtered[activeIndex] ?? null;

  const executeAction = (action: CommandPaletteAction | null) => {
    if (!action || action.disabled) return;
    action.onSelect();
    onClose();
  };

  const handleKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (filtered.length === 0) return;
      setActiveIndex((prev) => (prev + 1) % filtered.length);
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      if (filtered.length === 0) return;
      setActiveIndex((prev) => (prev - 1 + filtered.length) % filtered.length);
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      executeAction(activeAction);
    }
  };

  return (
    <div
      className="fw-cmdk-backdrop"
      role="presentation"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="fw-cmdk-dialog"
        role="dialog"
        aria-modal="true"
        aria-label="Command palette"
        onKeyDown={handleKeyDown}
      >
        <div className="fw-cmdk-input-row">
          <svg
            className="fw-cmdk-icon"
            width="14"
            height="14"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            aria-hidden="true"
          >
            <circle cx="7" cy="7" r="4.75" />
            <path d="M10.75 10.75L14 14" strokeLinecap="round" />
          </svg>
          <input
            ref={inputRef}
            type="text"
            className="fw-cmdk-input"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setActiveIndex(0);
            }}
            placeholder={placeholder}
            aria-label="Command search"
            role="combobox"
            aria-expanded="true"
            aria-controls="fw-cmdk-listbox"
            aria-activedescendant={activeAction ? `fw-cmdk-opt-${activeAction.id}` : undefined}
            autoComplete="off"
            spellCheck={false}
          />
          <span className="fw-mono-meta fw-cmdk-kbd">⌘K</span>
        </div>

        {filtered.length === 0 ? (
          <div className="fw-cmdk-empty" role="status">
            No matching commands
          </div>
        ) : (
          <ul className="fw-cmdk-list" id="fw-cmdk-listbox" role="listbox" aria-label="Commands">
            {filtered.map((action, index) => {
              const isActive = index === activeIndex;
              return (
                <li
                  key={action.id}
                  id={`fw-cmdk-opt-${action.id}`}
                  role="option"
                  aria-selected={isActive}
                  aria-disabled={action.disabled || undefined}
                  className={`fw-cmdk-item${isActive ? " is-active" : ""}`}
                  onMouseEnter={() => setActiveIndex(index)}
                  onClick={() => executeAction(action)}
                >
                  <span className="fw-cmdk-item-main">
                    {action.category && <span className="fw-cmdk-category">{action.category}</span>}
                    <span className="fw-cmdk-label">{action.label}</span>
                  </span>
                  {action.shortcut && (
                    <span className="fw-mono-meta fw-cmdk-kbd">{action.shortcut}</span>
                  )}
                </li>
              );
            })}
          </ul>
        )}

        <div className="fw-cmdk-foot">
          <div className="fw-cmdk-hints">
            <span className="fw-cmdk-hint fw-mono-meta">
              <kbd className="fw-cmdk-kbd">↑/↓</kbd> navigate
            </span>
            <span className="fw-cmdk-hint fw-mono-meta">
              <kbd className="fw-cmdk-kbd">Enter</kbd> execute
            </span>
            <span className="fw-cmdk-hint fw-mono-meta">
              <kbd className="fw-cmdk-kbd">Esc</kbd> close
            </span>
          </div>
          <span className="fw-mono-meta">
            {filtered.length} {filtered.length === 1 ? "action" : "actions"}
          </span>
        </div>
      </div>
    </div>
  );
}
