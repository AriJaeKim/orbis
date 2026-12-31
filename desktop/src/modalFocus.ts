export const FOCUSABLE_SELECTOR =
  'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

export interface FocusableElementLike {
  focus: () => void;
  isConnected?: boolean;
}

export interface ModalContainerLike extends FocusableElementLike {
  querySelectorAll(selector: string): Iterable<FocusableElementLike> | ArrayLike<FocusableElementLike>;
  contains?(node: unknown): boolean;
}

export function getFocusableElements(container: ModalContainerLike | null): FocusableElementLike[] {
  if (!container) return [];
  return Array.from(container.querySelectorAll(FOCUSABLE_SELECTOR));
}

export function focusModalOnOpen(container: ModalContainerLike | null): FocusableElementLike | null {
  if (!container) return null;
  const focusables = getFocusableElements(container);
  const target = focusables[0] ?? container;
  target.focus();
  return target;
}

export function restoreModalFocus(
  returnFocusEl: FocusableElementLike | null,
  fallbackEl: FocusableElementLike | null,
): FocusableElementLike | null {
  const target = returnFocusEl && returnFocusEl.isConnected !== false
    ? returnFocusEl
    : fallbackEl && fallbackEl.isConnected !== false
      ? fallbackEl
      : null;
  if (target) target.focus();
  return target;
}

export function handleModalKeyDown(
  e: { key: string; shiftKey?: boolean; preventDefault: () => void },
  container: ModalContainerLike | null,
  activeElement: unknown,
  onClose: () => void,
): "escape" | "trap" | "none" {
  if (e.key === "Escape") {
    e.preventDefault();
    onClose();
    return "escape";
  }
  if (e.key !== "Tab" || !container) return "none";
  const focusables = getFocusableElements(container);
  if (focusables.length === 0) {
    e.preventDefault();
    container.focus();
    return "trap";
  }
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  const inside = container.contains
    ? container.contains(activeElement)
    : focusables.includes(activeElement as FocusableElementLike);
  if (e.shiftKey) {
    if (!inside || activeElement === first) {
      e.preventDefault();
      last.focus();
      return "trap";
    }
  } else if (!inside || activeElement === last) {
    e.preventDefault();
    first.focus();
    return "trap";
  }
  return "none";
}
