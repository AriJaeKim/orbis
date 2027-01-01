import {
  useCallback,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from "react";
import "./masterDetailPane.css";

export const MIN_MASTER_PX = 240;
export const MAX_MASTER_PX = 520;
export const DEFAULT_MASTER_PX = 340;
export const DEFAULT_MASTER_WIDTH_STORAGE_KEY = "fw:master-detail-width";

const KEYBOARD_RESIZE_STEP_PX = 16;

export function clampMasterWidth(width: number): number {
  if (!Number.isFinite(width)) return DEFAULT_MASTER_PX;
  return Math.min(MAX_MASTER_PX, Math.max(MIN_MASTER_PX, Math.round(width)));
}

export function readPersistedMasterWidth(
  storageKey: string,
  fallbackWidth = DEFAULT_MASTER_PX,
): number {
  const fallback = clampMasterWidth(fallbackWidth);
  try {
    if (typeof window === "undefined" || !window.localStorage) return fallback;
    const raw = window.localStorage.getItem(storageKey);
    if (raw === null) return fallback;
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) return fallback;
    return clampMasterWidth(parsed);
  } catch {
    return fallback;
  }
}

export function writePersistedMasterWidth(storageKey: string, width: number): void {
  try {
    if (typeof window === "undefined" || !window.localStorage) return;
    window.localStorage.setItem(storageKey, String(clampMasterWidth(width)));
  } catch {
    // Ignore storage quota / privacy mode failures
  }
}

export interface MasterDetailPaneProps<T> {
  items: readonly T[];
  getKey: (item: T, index: number) => string;
  selectedKey?: string | null;
  onSelectKey?: (key: string | null, item: T | null) => void;
  renderMasterItem: (item: T, state: { selected: boolean; index: number }) => ReactNode;
  renderDetail: (item: T) => ReactNode;
  masterTitle?: string;
  masterHeaderActions?: ReactNode;
  detailTitle?: string | ((item: T) => string);
  detailOpen?: boolean;
  onCloseDetail?: () => void;
  storageKey?: string;
  defaultMasterWidth?: number;
  loading?: boolean;
  loadingRowCount?: number;
  emptyMessage?: string;
  detailEmptyMessage?: string;
  listAriaLabel?: string;
  detailAriaLabel?: string;
  className?: string;
}

export function MasterDetailPane<T>({
  items,
  getKey,
  selectedKey,
  onSelectKey,
  renderMasterItem,
  renderDetail,
  masterTitle,
  masterHeaderActions,
  detailTitle = "Inspector",
  detailOpen,
  onCloseDetail,
  storageKey = DEFAULT_MASTER_WIDTH_STORAGE_KEY,
  defaultMasterWidth = DEFAULT_MASTER_PX,
  loading = false,
  loadingRowCount = 4,
  emptyMessage = "No items",
  detailEmptyMessage = "Select an item to inspect",
  listAriaLabel = "Master list",
  detailAriaLabel = "Detail inspector",
  className = "",
}: MasterDetailPaneProps<T>) {
  const keyedItems = useMemo(
    () => items.map((item, index) => ({ item, index, key: getKey(item, index) })),
    [items, getKey],
  );

  const isControlledSelection = selectedKey !== undefined;
  const [internalSelectedKey, setInternalSelectedKey] = useState<string | null>(() =>
    keyedItems.length > 0 ? keyedItems[0].key : null,
  );

  const activeKey = isControlledSelection ? selectedKey : internalSelectedKey;

  const selectedEntry = useMemo(() => {
    if (activeKey === null || activeKey === undefined) return null;
    return keyedItems.find((entry) => entry.key === activeKey) ?? null;
  }, [keyedItems, activeKey]);

  const isControlledDetail = detailOpen !== undefined;
  const [internalDetailOpen, setInternalDetailOpen] = useState(true);
  const isDetailVisible = isControlledDetail ? detailOpen : internalDetailOpen;

  const [masterWidth, setMasterWidth] = useState<number>(() =>
    readPersistedMasterWidth(storageKey, defaultMasterWidth),
  );
  const [isDragging, setIsDragging] = useState(false);

  const masterWidthRef = useRef(masterWidth);
  masterWidthRef.current = masterWidth;

  const optionRefs = useRef<Map<string, HTMLDivElement>>(new Map());

  // A different storage key or default width means a different saved width.
  const [widthSource, setWidthSource] = useState({ storageKey, defaultMasterWidth });
  if (widthSource.storageKey !== storageKey || widthSource.defaultMasterWidth !== defaultMasterWidth) {
    setWidthSource({ storageKey, defaultMasterWidth });
    setMasterWidth(readPersistedMasterWidth(storageKey, defaultMasterWidth));
  }

  // When the selected item leaves the list, select the first one that remains.
  if (!isControlledSelection && !keyedItems.some((entry) => entry.key === internalSelectedKey)) {
    const fallbackKey = keyedItems.length > 0 ? keyedItems[0].key : null;
    if (fallbackKey !== internalSelectedKey) setInternalSelectedKey(fallbackKey);
  }

  const selectEntry = useCallback(
    (entry: { item: T; index: number; key: string } | null, options?: { openDetail?: boolean; focusOption?: boolean }) => {
      const nextKey = entry ? entry.key : null;
      if (!isControlledSelection) {
        setInternalSelectedKey(nextKey);
      }
      if (options?.openDetail && !isControlledDetail) {
        setInternalDetailOpen(true);
      }
      onSelectKey?.(nextKey, entry ? entry.item : null);
      if (options?.focusOption && nextKey !== null) {
        optionRefs.current.get(nextKey)?.focus();
      }
    },
    [isControlledSelection, isControlledDetail, onSelectKey],
  );

  const closeDetail = useCallback(() => {
    if (!isControlledDetail) {
      setInternalDetailOpen(false);
    }
    onCloseDetail?.();
  }, [isControlledDetail, onCloseDetail]);

  const handleContainerKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeDetail();
    }
  };

  const handleListKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeDetail();
      return;
    }

    if (keyedItems.length === 0) return;

    const currentIndex = selectedEntry ? selectedEntry.index : -1;

    if (e.key === "ArrowDown") {
      e.preventDefault();
      const nextIndex = currentIndex < 0 ? 0 : Math.min(currentIndex + 1, keyedItems.length - 1);
      selectEntry(keyedItems[nextIndex], { openDetail: true, focusOption: true });
      return;
    }

    if (e.key === "ArrowUp") {
      e.preventDefault();
      const nextIndex = currentIndex < 0 ? keyedItems.length - 1 : Math.max(currentIndex - 1, 0);
      selectEntry(keyedItems[nextIndex], { openDetail: true, focusOption: true });
      return;
    }

    if (e.key === "Home") {
      e.preventDefault();
      selectEntry(keyedItems[0], { openDetail: true, focusOption: true });
      return;
    }

    if (e.key === "End") {
      e.preventDefault();
      selectEntry(keyedItems[keyedItems.length - 1], { openDetail: true, focusOption: true });
      return;
    }

    if (e.key === "Enter" && selectedEntry) {
      e.preventDefault();
      selectEntry(selectedEntry, { openDetail: true });
    }
  };

  const handleDividerMouseDown = (e: ReactMouseEvent<HTMLDivElement>) => {
    e.preventDefault();
    const startX = e.clientX;
    const startWidth = masterWidthRef.current;
    setIsDragging(true);

    const handleMouseMove = (moveEvent: MouseEvent) => {
      const nextWidth = clampMasterWidth(startWidth + (moveEvent.clientX - startX));
      setMasterWidth(nextWidth);
      writePersistedMasterWidth(storageKey, nextWidth);
    };

    const handleMouseUp = (upEvent: MouseEvent) => {
      const finalWidth = clampMasterWidth(startWidth + (upEvent.clientX - startX));
      setMasterWidth(finalWidth);
      writePersistedMasterWidth(storageKey, finalWidth);
      setIsDragging(false);
      window.removeEventListener("mousemove", handleMouseMove);
      window.removeEventListener("mouseup", handleMouseUp);
    };

    window.addEventListener("mousemove", handleMouseMove);
    window.addEventListener("mouseup", handleMouseUp);
  };

  const handleDividerKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key === "ArrowLeft") {
      e.preventDefault();
      const nextWidth = clampMasterWidth(masterWidthRef.current - KEYBOARD_RESIZE_STEP_PX);
      setMasterWidth(nextWidth);
      writePersistedMasterWidth(storageKey, nextWidth);
      return;
    }
    if (e.key === "ArrowRight") {
      e.preventDefault();
      const nextWidth = clampMasterWidth(masterWidthRef.current + KEYBOARD_RESIZE_STEP_PX);
      setMasterWidth(nextWidth);
      writePersistedMasterWidth(storageKey, nextWidth);
    }
  };

  const resolvedDetailTitle =
    typeof detailTitle === "function"
      ? selectedEntry
        ? detailTitle(selectedEntry.item)
        : "Inspector"
      : detailTitle;

  const rootClassName = ["fw-master-detail", className].filter(Boolean).join(" ");
  const masterPaneClassName = [
    "fw-master-pane",
    !isDetailVisible ? "fw-master-pane--expanded" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div className={rootClassName} onKeyDown={handleContainerKeyDown}>
      <section
        className={masterPaneClassName}
        style={isDetailVisible ? { width: `${masterWidth}px`, flexBasis: `${masterWidth}px` } : undefined}
        aria-label={masterTitle ?? listAriaLabel}
      >
        {(masterTitle || masterHeaderActions) && (
          <header className="fw-master-header">
            {masterTitle ? <h2 className="fw-master-title">{masterTitle}</h2> : <span />}
            {masterHeaderActions ? (
              <div className="fw-master-header-actions">{masterHeaderActions}</div>
            ) : null}
          </header>
        )}

        <div
          className="fw-master-list"
          role="listbox"
          aria-label={listAriaLabel}
          tabIndex={keyedItems.length === 0 ? 0 : -1}
          onKeyDown={handleListKeyDown}
        >
          {loading ? (
            <div role="status" aria-label="Loading items">
              {Array.from({ length: loadingRowCount }).map((_, idx) => (
                <div key={idx} className="fw-master-skeleton-row" aria-hidden="true" />
              ))}
            </div>
          ) : keyedItems.length === 0 ? (
            <div className="fw-master-state" role="status">
              {emptyMessage}
            </div>
          ) : (
            keyedItems.map((entry, idx) => {
              const isSelected = selectedEntry?.key === entry.key;
              const isTabStop = selectedEntry ? isSelected : idx === 0;
              return (
                <div
                  key={entry.key}
                  ref={(el) => {
                    if (el) {
                      optionRefs.current.set(entry.key, el);
                    } else {
                      optionRefs.current.delete(entry.key);
                    }
                  }}
                  role="option"
                  aria-selected={isSelected}
                  tabIndex={isTabStop ? 0 : -1}
                  className="fw-master-item fw-hairline-row"
                  onClick={() => selectEntry(entry, { openDetail: true })}
                >
                  {renderMasterItem(entry.item, { selected: isSelected, index: entry.index })}
                </div>
              );
            })
          )}
        </div>
      </section>

      {isDetailVisible && (
        <>
          <div
            role="separator"
            aria-orientation="vertical"
            aria-label="Resize master pane"
            aria-valuemin={MIN_MASTER_PX}
            aria-valuemax={MAX_MASTER_PX}
            aria-valuenow={masterWidth}
            tabIndex={0}
            className={`fw-master-divider${isDragging ? " fw-master-divider--dragging" : ""}`}
            onMouseDown={handleDividerMouseDown}
            onKeyDown={handleDividerKeyDown}
          />

          <aside className="fw-detail-pane" aria-label={detailAriaLabel}>
            <header className="fw-detail-header">
              <h2 className="fw-detail-title">{resolvedDetailTitle}</h2>
              <button
                type="button"
                className="fw-detail-close"
                aria-label="Close detail pane"
                onClick={closeDetail}
              >
                <svg
                  width="14"
                  height="14"
                  viewBox="0 0 16 16"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.5"
                  aria-hidden="true"
                >
                  <path d="M4 4l8 8M12 4l-8 8" strokeLinecap="round" />
                </svg>
              </button>
            </header>

            <div className="fw-detail-body">
              {selectedEntry ? (
                renderDetail(selectedEntry.item)
              ) : (
                <div className="fw-master-state" role="status">
                  {detailEmptyMessage}
                </div>
              )}
            </div>
          </aside>
        </>
      )}
    </div>
  );
}
