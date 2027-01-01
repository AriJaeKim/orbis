// Compact header mode switcher ("Mode: New / Vibe Coder / Pro") with dropdown menu and onboarding trigger.
import { useEffect, useRef, useState, type RefObject } from "react";
import { EXPERIENCE_MODES, MODE_LABELS, MODE_META, type ExperienceMode } from "./shellState";

export interface ModeSwitcherProps {
  mode: ExperienceMode;
  onSelectMode: (mode: ExperienceMode) => void;
  onOpenOnboarding: () => void;
  onOnboardingIntent?: () => void;
  initialOpen?: boolean;
  triggerRef?: RefObject<HTMLButtonElement>;
}

export function ModeSwitcher(props: ModeSwitcherProps) {
  const { mode, onSelectMode, onOpenOnboarding, onOnboardingIntent, initialOpen = false, triggerRef } = props;
  const [open, setOpen] = useState(initialOpen);
  const wrapRef = useRef<HTMLDivElement | null>(null);

  // eslint-disable-next-line no-restricted-syntax -- document click and Escape listeners while the menu is open.
  useEffect(() => {
    if (!open || typeof document === "undefined") return undefined;
    const onDocClick = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); setOpen(false); }
    };
    document.addEventListener("mousedown", onDocClick);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("mousedown", onDocClick);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open]);

  return (
    <div className="mode-switcher" ref={wrapRef}>
      <button
        ref={triggerRef}
        type="button"
        className="mode-switcher-btn"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls="header-mode-menu"
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className="mode-led" aria-hidden="true" />
        <span className="mode-prefix">Mode:</span>
        <span className="mode-label">{MODE_LABELS[mode]}</span>
        <span className="mode-caret" aria-hidden="true">{"\u25be"}</span>
      </button>

      {open && (
        <div className="mode-menu" id="header-mode-menu" role="menu" aria-label="Experience mode">
          <div className="mode-menu-head">Experience Mode</div>
          {EXPERIENCE_MODES.map((m) => {
            const active = m === mode;
            const meta = MODE_META[m];
            return (
              <button
                key={m}
                type="button"
                role="menuitemradio"
                aria-checked={active}
                className={`mode-menu-item${active ? " is-active" : ""}`}
                onClick={() => {
                  onSelectMode(m);
                  setOpen(false);
                }}
              >
                <span className="mode-menu-item-main">
                  <span className="mode-menu-item-title">{meta.label}</span>
                  <span className="mode-menu-item-sub">{meta.shortDesc}</span>
                </span>
                <span className="mode-menu-check" aria-hidden="true">{active ? "\u2713" : ""}</span>
              </button>
            );
          })}
          <div className="mode-menu-div" />
          <button
            type="button"
            role="menuitem"
            className="mode-menu-onboard-btn"
            onMouseEnter={onOnboardingIntent}
            onFocus={onOnboardingIntent}
            onClick={() => {
              setOpen(false);
              onOpenOnboarding();
            }}
          >
            <span>Change Mode / Onboarding</span>
            <span aria-hidden="true">{"\u2192"}</span>
          </button>
        </div>
      )}
    </div>
  );
}
