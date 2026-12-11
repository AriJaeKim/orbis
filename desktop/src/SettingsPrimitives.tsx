// Small layout primitives shared by the Settings views. They only carry structure and class names; all spacing,
// radii and colors live in settingsLayout.css so Dark and Light themes both follow the live theme tokens.
import type { ReactNode } from "react";
import "./settingsLayout.css";

/// Page wrapper: applies the settings rhythm (24px between groups, 16px cards) to everything inside it.
export function SettingsPage({ children, className = "" }: { children: ReactNode; className?: string }) {
  return <div className={`fw-settings${className ? ` ${className}` : ""}`}>{children}</div>;
}

/// A titled group of related cards. `id` names the heading for assistive tech.
export function SettingsGroup({ id, title, description, children }: { id: string; title: string; description?: string; children: ReactNode }) {
  const headingId = `settings-group-${id}`;
  return (
    <div className="fw-settings-group" role="group" aria-labelledby={headingId} data-settings-group={id}>
      <div className="fw-settings-group-head">
        <h2 className="fw-settings-group-title" id={headingId}>{title}</h2>
        {description && <p className="fw-settings-group-desc">{description}</p>}
      </div>
      {children}
    </div>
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
