// Small layout primitives shared by the Settings views. They only carry structure and class names; all spacing,
// radii and colors live in settingsLayout.css so Dark and Light themes both follow the live theme tokens.
import { useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { nextTabIndex } from "./NavTabs";
import "./settingsLayout.css";

/// Page wrapper: applies the settings rhythm (24px between groups, 16px cards) to everything inside it.
export function SettingsPage({ children, className = "" }: { children: ReactNode; className?: string }) {
  return <div className={`fw-settings${className ? ` ${className}` : ""}`}>{children}</div>;
}

/// Top-level header for a consolidated Settings view.
export function SettingsHeader({
  title,
  description,
  actions,
}: {
  title: string;
  description: string;
  actions?: ReactNode;
}) {
  return (
    <header className="fw-settings-header">
      <div className="fw-settings-header-text">
        <h1 className="fw-settings-title">{title}</h1>
        <p className="fw-settings-subtitle">{description}</p>
      </div>
      {actions && <div className="fw-settings-header-actions">{actions}</div>}
    </header>
  );
}

export interface SettingsSectionItem<T extends string = string> {
  id: T;
  label: string;
  advanced?: boolean;
}

/// Keyboard-accessible section filter/jump bar for consolidated Settings views.
export function SettingsSectionNav<T extends string>({
  sections,
  active,
  onSelect,
  label,
}: {
  sections: readonly SettingsSectionItem<T>[];
  active: T;
  onSelect: (id: T) => void;
  label: string;
}) {
  const refs = useRef<(HTMLButtonElement | null)[]>([]);
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const current = sections.findIndex((s) => s.id === active);
    const next = nextTabIndex(e.key, current, sections.length);
    if (next === null) return;
    e.preventDefault();
    onSelect(sections[next].id);
    refs.current[next]?.focus();
  };
  return (
    <div className="fw-settings-nav" role="tablist" aria-label={label} onKeyDown={onKeyDown}>
      {sections.map((section, index) => {
        const selected = section.id === active;
        return (
          <button
            key={section.id}
            ref={(el) => { refs.current[index] = el; }}
            type="button"
            role="tab"
            aria-selected={selected}
            tabIndex={selected ? 0 : -1}
            className={`fw-settings-nav-btn${selected ? " is-active" : ""}${section.advanced ? " is-advanced" : ""}`}
            data-settings-tab={section.id}
            onClick={() => onSelect(section.id)}
          >
            <span>{section.label}</span>
            {section.advanced && <span className="fw-settings-badge fw-settings-badge-adv">Advanced</span>}
          </button>
        );
      })}
    </div>
  );
}

/// A titled group of related cards. `id` names the heading for assistive tech.
export function SettingsGroup({
  id,
  title,
  description,
  tier,
  children,
}: {
  id: string;
  title: string;
  description?: string;
  tier?: "everyday" | "advanced";
  children: ReactNode;
}) {
  const headingId = `settings-group-${id}`;
  return (
    <div
      className={`fw-settings-group${tier === "advanced" ? " fw-settings-group-advanced" : ""}`}
      role="group"
      aria-labelledby={headingId}
      data-settings-group={id}
      data-settings-tier={tier}
    >
      <div className="fw-settings-group-head">
        <div className="fw-settings-group-title-row">
          <h2 className="fw-settings-group-title" id={headingId}>{title}</h2>
          {tier === "advanced" && <span className="fw-settings-badge fw-settings-badge-adv">Advanced</span>}
        </div>
        {description && <p className="fw-settings-group-desc">{description}</p>}
      </div>
      {children}
    </div>
  );
}

/// Collapsible subsection for advanced or developer controls, visually separated from everyday settings.
export function SettingsAdvancedSection({
  id,
  title,
  description,
  defaultOpen = false,
  children,
}: {
  id: string;
  title: string;
  description?: string;
  defaultOpen?: boolean;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const panelId = `settings-adv-${id}`;
  return (
    <section
      className={`fw-settings-advanced${open ? " is-open" : ""}`}
      aria-label={title}
      data-settings-advanced={id}
    >
      <button
        type="button"
        className="fw-settings-advanced-toggle"
        aria-expanded={open}
        aria-controls={panelId}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className="fw-settings-advanced-text">
          <span className="fw-settings-advanced-title-row">
            <span className="fw-settings-advanced-title">{title}</span>
            <span className="fw-settings-badge fw-settings-badge-adv">Advanced</span>
          </span>
          {description && <span className="fw-settings-advanced-desc">{description}</span>}
        </span>
        <span className="fw-settings-advanced-chevron" aria-hidden="true">{open ? "\u2212" : "+"}</span>
      </button>
      {open && (
        <div className="fw-settings-advanced-body" id={panelId}>
          {children}
        </div>
      )}
    </section>
  );
}

/// One setting: label and optional description on the left, the control right-aligned (stacked on narrow windows).
export function SettingRow({ label, description, htmlFor, wide = false, children }: {
  label: string;
  description?: string;
  /// Id of the control the label names; omit when the control carries its own aria-label.
  htmlFor?: string;
  /// Full-width control under the label (long text inputs).
  wide?: boolean;
  children: ReactNode;
}) {
  const Label = htmlFor ? "label" : "span";
  return (
    <div className={`fw-setting-row${wide ? " fw-setting-row-wide" : ""}`}>
      <div className="fw-setting-text">
        <Label className="fw-setting-label" {...(htmlFor ? { htmlFor } : {})}>{label}</Label>
        {description && <span className="fw-setting-desc">{description}</span>}
      </div>
      <div className="fw-setting-control">{children}</div>
    </div>
  );
}
