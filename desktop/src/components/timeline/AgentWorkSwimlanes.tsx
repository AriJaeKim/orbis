import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import type {
  AgentWorkSwimlanesProps,
  SwimlaneAxisTick,
  SwimlaneResetMarker,
  SwimlaneTask,
} from "./types";
import { assignSwimlaneRows, resolveTickCollisions } from "./timelineEta";

export const DEFAULT_NOW_PCT = 33.3;
export const MIN_SWIMLANE_ZOOM = 0.5;
export const MAX_SWIMLANE_ZOOM = 6.0;
export const DEFAULT_SWIMLANE_ZOOM = 1.0;

export const SWIMLANE_ZOOM_STEPS = [0.5, 0.75, 1, 1.25, 1.5, 2, 2.5, 3, 4, 5, 6] as const;

export type SwimlaneZoomPresetId = "1h" | "6h" | "8h" | "12h";

export interface SwimlaneZoomPreset {
  id: SwimlaneZoomPresetId;
  label: string;
  zoom: number;
  title: string;
}

export const SWIMLANE_ZOOM_PRESETS: readonly SwimlaneZoomPreset[] = [
  { id: "1h", label: "1h", zoom: 6.0, title: "1-hour focus (600%)" },
  { id: "6h", label: "6h", zoom: 1.0, title: "6-hour default window (100%)" },
  { id: "8h", label: "8h", zoom: 0.75, title: "8-hour context (75%)" },
  { id: "12h", label: "12h", zoom: 0.5, title: "12-hour overview (50%)" },
];

export interface SwimlaneViewportState {
  /** Horizontal scale factor in [0.5, 6.0]. */
  zoom: number;
  /** Horizontal offset of the scaled timeline canvas in viewport-width percent. */
  panPct: number;
}

export interface SwimlaneRectLike {
  left: number;
  width: number;
}

export interface SwimlanePointerEventLike {
  pointerId: number;
  clientX: number;
  clientY: number;
  button?: number;
  buttons?: number;
  pointerType?: string;
  currentTarget?: {
    getBoundingClientRect?: () => SwimlaneRectLike;
    setPointerCapture?: (pointerId: number) => void;
  } | null;
  preventDefault?: () => void;
}

export interface SwimlaneWheelEventLike {
  deltaY: number;
  clientX: number;
  ctrlKey: boolean;
  metaKey: boolean;
  currentTarget?: { getBoundingClientRect?: () => SwimlaneRectLike } | null;
  preventDefault?: () => void;
}

export const DEFAULT_SWIMLANE_TICKS: SwimlaneAxisTick[] = [
  { label: "-2h", positionPct: 0, kind: "start" },
  { label: "-1h", positionPct: 16.7, kind: "regular" },
  { label: "NOW", positionPct: DEFAULT_NOW_PCT, kind: "now" },
  { label: "+1h", positionPct: 50, kind: "regular" },
  { label: "+2h", positionPct: 66.7, kind: "regular" },
  { label: "+3h", positionPct: 83.3, kind: "regular" },
  { label: "+4h", positionPct: 100, kind: "end" },
];

export const DEFAULT_RESET_MARKERS: SwimlaneResetMarker[] = [
  {
    id: "reset-5h",
    label: "5h Reset",
    shortTag: "5h Reset",
    positionPct: 70.5,
    title: "5h Quota Reset",
  },
  {
    id: "reset-7d",
    label: "7d Window",
    shortTag: "7d Reset",
    positionPct: 92,
    title: "7d Rolling Quota Checkpoint",
  },
];

function clampPct(val: number): number {
  if (!Number.isFinite(val)) return 0;
  return Math.max(0, Math.min(100, val));
}

export function clampSwimlaneZoom(zoom: number): number {
  if (!Number.isFinite(zoom)) return DEFAULT_SWIMLANE_ZOOM;
  const clamped = Math.max(MIN_SWIMLANE_ZOOM, Math.min(MAX_SWIMLANE_ZOOM, zoom));
  return Math.round(clamped * 10000) / 10000;
}

export function clampSwimlanePanPct(panPct: number, zoom: number): number {
  const safeZoom = clampSwimlaneZoom(zoom);
  if (safeZoom <= 1) {
    return Math.round((((1 - safeZoom) * 100) / 2) * 1000) / 1000;
  }
  const minPan = (1 - safeZoom) * 100;
  const raw = Number.isFinite(panPct) ? panPct : 0;
  return Math.round(Math.max(minPan, Math.min(0, raw)) * 1000) / 1000;
}

export function formatSwimlaneZoomPct(zoom: number): string {
  return `${Math.round(clampSwimlaneZoom(zoom) * 100)}%`;
}

export function zoomSwimlaneAtAnchor(
  state: SwimlaneViewportState,
  nextZoom: number,
  anchorPct = 50,
): SwimlaneViewportState {
  const curZoom = clampSwimlaneZoom(state.zoom);
  const targetZoom = clampSwimlaneZoom(nextZoom);
  const safeAnchor = clampPct(anchorPct);
  const timelineAtAnchor = (safeAnchor - state.panPct) / curZoom;
  const rawNextPan = safeAnchor - timelineAtAnchor * targetZoom;
  return {
    zoom: targetZoom,
    panPct: clampSwimlanePanPct(rawNextPan, targetZoom),
  };
}

export function centerSwimlaneOnPoint(zoom: number, targetPct: number): SwimlaneViewportState {
  const safeZoom = clampSwimlaneZoom(zoom);
  const safeTarget = clampPct(targetPct);
  const rawPan = 50 - safeTarget * safeZoom;
  return {
    zoom: safeZoom,
    panPct: clampSwimlanePanPct(rawPan, safeZoom),
  };
}

export function stepSwimlaneZoom(
  state: SwimlaneViewportState,
  direction: 1 | -1,
  anchorPct = 50,
): SwimlaneViewportState {
  const cur = clampSwimlaneZoom(state.zoom);
  const eps = 1e-3;
  let nextZoom: number;
  if (direction > 0) {
    nextZoom = SWIMLANE_ZOOM_STEPS.find((step) => step > cur + eps) ?? MAX_SWIMLANE_ZOOM;
  } else {
    const lower = [...SWIMLANE_ZOOM_STEPS].reverse().find((step) => step < cur - eps);
    nextZoom = lower ?? MIN_SWIMLANE_ZOOM;
  }
  return zoomSwimlaneAtAnchor(state, nextZoom, anchorPct);
}

export function applySwimlaneWheelZoom(
  state: SwimlaneViewportState,
  deltaY: number,
  anchorPct: number,
): SwimlaneViewportState {
  if (!Number.isFinite(deltaY) || deltaY === 0) return state;
  const clampedDelta = Math.max(-400, Math.min(400, deltaY));
  const factor = Math.exp(-clampedDelta * 0.0025);
  return zoomSwimlaneAtAnchor(state, state.zoom * factor, anchorPct);
}

export function applySwimlanePanDelta(
  state: SwimlaneViewportState,
  deltaPx: number,
  viewportWidthPx: number,
): SwimlaneViewportState {
  const safeZoom = clampSwimlaneZoom(state.zoom);
  if (
    safeZoom <= 1 ||
    !Number.isFinite(deltaPx) ||
    !Number.isFinite(viewportWidthPx) ||
    viewportWidthPx <= 0
  ) {
    return state;
  }
  const deltaPct = (deltaPx / viewportWidthPx) * 100;
  return {
    zoom: safeZoom,
    panPct: clampSwimlanePanPct(state.panPct + deltaPct, safeZoom),
  };
}

export function applySwimlanePinchZoom(
  initialState: SwimlaneViewportState,
  initialDistance: number,
  currentDistance: number,
  initialMidPct: number,
  currentMidPct: number,
): SwimlaneViewportState {
  if (
    !Number.isFinite(initialDistance) ||
    initialDistance <= 0 ||
    !Number.isFinite(currentDistance) ||
    currentDistance <= 0
  ) {
    return initialState;
  }
  const baseZoom = clampSwimlaneZoom(initialState.zoom);
  const nextZoom = clampSwimlaneZoom(baseZoom * (currentDistance / initialDistance));
  const timelineAtMid = (clampPct(initialMidPct) - initialState.panPct) / baseZoom;
  const rawNextPan = clampPct(currentMidPct) - timelineAtMid * nextZoom;
  return {
    zoom: nextZoom,
    panPct: clampSwimlanePanPct(rawNextPan, nextZoom),
  };
}

export interface SwimlaneViewportController {
  getState: () => SwimlaneViewportState;
  isDragging: () => boolean;
  isFollowingLive: () => boolean;
  consumeSuppressClick: () => boolean;
  selectPreset: (presetId: SwimlaneZoomPresetId) => SwimlaneViewportState;
  zoomIn: () => SwimlaneViewportState;
  zoomOut: () => SwimlaneViewportState;
  resumeLive: () => SwimlaneViewportState;
  reset: () => SwimlaneViewportState;
  syncNow: (nowPct: number) => SwimlaneViewportState;
  handleWheel: (event: SwimlaneWheelEventLike) => SwimlaneViewportState;
  handlePointerDown: (event: SwimlanePointerEventLike) => void;
  handlePointerMove: (event: SwimlanePointerEventLike) => SwimlaneViewportState;
  handlePointerUp: (event: SwimlanePointerEventLike) => void;
}

export interface CreateSwimlaneViewportControllerOptions {
  initialState?: SwimlaneViewportState;
  getNowPct?: () => number;
  getTrackRect?: () => SwimlaneRectLike | null;
  onStateChange?: (next: SwimlaneViewportState) => void;
  onDraggingChange?: (dragging: boolean) => void;
  onFollowLiveChange?: (following: boolean) => void;
}

const DRAG_THRESHOLD_PX = 4;

/** Stateful viewport gesture & toolbar controller shared by the component and unit tests. */
export function createSwimlaneViewportController(
  options: CreateSwimlaneViewportControllerOptions = {},
): SwimlaneViewportController {
  let state: SwimlaneViewportState = {
    zoom: clampSwimlaneZoom(options.initialState?.zoom ?? DEFAULT_SWIMLANE_ZOOM),
    panPct: clampSwimlanePanPct(
      options.initialState?.panPct ?? 0,
      options.initialState?.zoom ?? DEFAULT_SWIMLANE_ZOOM,
    ),
  };
  let dragging = false;
  let followLive = true;
  let suppressClick = false;

  const pointers = new Map<number, { x: number; y: number }>();
  let pinchSession: {
    ids: [number, number];
    initialDistance: number;
    initialMidX: number;
    initialState: SwimlaneViewportState;
  } | null = null;
  let panSession: {
    pointerId: number;
    startX: number;
    startState: SwimlaneViewportState;
  } | null = null;

  const setDragging = (next: boolean) => {
    if (dragging !== next) {
      dragging = next;
      options.onDraggingChange?.(next);
    }
  };

  const setFollowLive = (next: boolean) => {
    if (followLive !== next) {
      followLive = next;
      options.onFollowLiveChange?.(next);
    }
  };

  const commitState = (next: SwimlaneViewportState): SwimlaneViewportState => {
    if (next.zoom !== state.zoom || next.panPct !== state.panPct) {
      state = next;
      options.onStateChange?.(next);
    }
    return state;
  };

  const resolveRect = (
    event?: { currentTarget?: { getBoundingClientRect?: () => SwimlaneRectLike } | null },
  ): SwimlaneRectLike | null => {
    const measured = options.getTrackRect?.();
    if (measured && measured.width > 0) return measured;
    const fallback = event?.currentTarget?.getBoundingClientRect?.();
    if (fallback && fallback.width > 0) return fallback;
    return null;
  };

  const toAnchorPct = (clientX: number, rect: SwimlaneRectLike | null): number => {
    if (!rect || rect.width <= 0) return 50;
    return clampPct(((clientX - rect.left) / rect.width) * 100);
  };

  const beginPinchIfReady = () => {
    if (pointers.size < 2) return;
    const entries = Array.from(pointers.entries());
    const [id1, p1] = entries[0];
    const [id2, p2] = entries[1];
    const dist = Math.hypot(p2.x - p1.x, p2.y - p1.y);
    pinchSession = {
      ids: [id1, id2],
      initialDistance: dist,
      initialMidX: (p1.x + p2.x) / 2,
      initialState: { ...state },
    };
    panSession = null;
    setDragging(false);
  };

  const handlePointerUp = (event: SwimlanePointerEventLike) => {
    pointers.delete(event.pointerId);
    if (pinchSession && pinchSession.ids.includes(event.pointerId)) {
      pinchSession = null;
    }
    if (panSession && panSession.pointerId === event.pointerId) {
      panSession = null;
      setDragging(false);
    }
  };

  return {
    getState: () => state,
    isDragging: () => dragging,
    isFollowingLive: () => followLive,
    consumeSuppressClick: () => {
      const val = suppressClick;
      suppressClick = false;
      return val;
    },
    selectPreset: (presetId) => {
      const preset = SWIMLANE_ZOOM_PRESETS.find((p) => p.id === presetId);
      if (!preset) return state;
      setFollowLive(true);
      const nowPct = options.getNowPct?.() ?? DEFAULT_NOW_PCT;
      return commitState(centerSwimlaneOnPoint(preset.zoom, nowPct));
    },
    zoomIn: () => {
      const stepped = stepSwimlaneZoom(state, 1, 50);
      if (followLive) {
        const nowPct = options.getNowPct?.() ?? DEFAULT_NOW_PCT;
        return commitState(centerSwimlaneOnPoint(stepped.zoom, nowPct));
      }
      return commitState(stepped);
    },
    zoomOut: () => {
      const stepped = stepSwimlaneZoom(state, -1, 50);
      if (followLive) {
        const nowPct = options.getNowPct?.() ?? DEFAULT_NOW_PCT;
        return commitState(centerSwimlaneOnPoint(stepped.zoom, nowPct));
      }
      return commitState(stepped);
    },
    resumeLive: () => {
      setFollowLive(true);
      const nowPct = options.getNowPct?.() ?? DEFAULT_NOW_PCT;
      return commitState(centerSwimlaneOnPoint(state.zoom, nowPct));
    },
    reset: () => {
      setFollowLive(true);
      return commitState({ zoom: DEFAULT_SWIMLANE_ZOOM, panPct: 0 });
    },
    syncNow: (nowPct) => {
      if (!followLive) return state;
      return commitState(centerSwimlaneOnPoint(state.zoom, nowPct));
    },
    handleWheel: (event) => {
      if (!(event.ctrlKey || event.metaKey)) return state;
      event.preventDefault?.();
      const rect = resolveRect(event);
      const anchorPct = toAnchorPct(event.clientX, rect);
      return commitState(applySwimlaneWheelZoom(state, event.deltaY, anchorPct));
    },
    handlePointerDown: (event) => {
      if (event.pointerType === "mouse" && typeof event.button === "number" && event.button !== 0) {
        return;
      }
      suppressClick = false;
      pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });

      if (pointers.size >= 2) {
        beginPinchIfReady();
        return;
      }

      if (state.zoom > 1) {
        panSession = {
          pointerId: event.pointerId,
          startX: event.clientX,
          startState: { ...state },
        };
      }
    },
    handlePointerMove: (event) => {
      if (!pointers.has(event.pointerId)) return state;
      if (event.pointerType === "mouse" && event.buttons === 0) {
        handlePointerUp(event);
        return state;
      }
      pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });

      if (pinchSession) {
        const [id1, id2] = pinchSession.ids;
        const p1 = pointers.get(id1);
        const p2 = pointers.get(id2);
        if (p1 && p2) {
          const curDist = Math.hypot(p2.x - p1.x, p2.y - p1.y);
          const curMidX = (p1.x + p2.x) / 2;
          if (pinchSession.initialDistance < 1 && curDist >= 1) {
            pinchSession = {
              ids: [id1, id2],
              initialDistance: curDist,
              initialMidX: curMidX,
              initialState: { ...state },
            };
            return state;
          }
          if (pinchSession.initialDistance >= 1 && curDist > 0) {
            const rect = resolveRect(event);
            const initMidPct = toAnchorPct(pinchSession.initialMidX, rect);
            const curMidPct = toAnchorPct(curMidX, rect);
            suppressClick = true;
            event.preventDefault?.();
            return commitState(
              applySwimlanePinchZoom(
                pinchSession.initialState,
                pinchSession.initialDistance,
                curDist,
                initMidPct,
                curMidPct,
              ),
            );
          }
        }
        return state;
      }

      if (panSession && panSession.pointerId === event.pointerId && state.zoom > 1) {
        const dx = event.clientX - panSession.startX;
        if (!dragging && Math.abs(dx) >= DRAG_THRESHOLD_PX) {
          setDragging(true);
          setFollowLive(false);
          suppressClick = true;
          const el = event.currentTarget;
          if (el && typeof el.setPointerCapture === "function") {
            try {
              el.setPointerCapture(event.pointerId);
            } catch {
              // Synthetic or no longer active pointers may not be capturable.
            }
          }
        }
        if (dragging) {
          const rect = resolveRect(event);
          if (rect && rect.width > 0) {
            event.preventDefault?.();
            return commitState(applySwimlanePanDelta(panSession.startState, dx, rect.width));
          }
        }
      }

      return state;
    },
    handlePointerUp,
  };
}

/** Clip [start, start+width] to the 0..100 track (a bar starting before 0 keeps only its visible part). */
export function clampBarRange(
  startPct: number,
  widthPct: number,
  minPct = 0,
  maxPct = 100,
): { left: number; width: number } {
  if (!Number.isFinite(startPct) || !Number.isFinite(widthPct)) return { left: minPct, width: 0 };
  const left = Math.max(minPct, Math.min(maxPct, startPct));
  const right = Math.max(minPct, Math.min(maxPct, startPct + widthPct));
  return { left, width: Math.max(0, right - left) };
}

const LANE_ROW_PX = 28;
const LANE_PAD_PX = 8;

function ledClass(tone?: string): string {
  if (tone === "ok" || tone === "accent" || tone === "amber" || tone === "danger") {
    return `fw-tl-led ${tone}`;
  }
  return "fw-tl-led";
}

function formatTaskLabel(task: SwimlaneTask): string {
  if (task.etaLabel && task.status !== "done") {
    return `${task.label} · ${task.etaLabel}`;
  }
  if (
    task.status === "active" &&
    typeof task.progressPct === "number" &&
    Number.isFinite(task.progressPct)
  ) {
    return `${task.label} · ${Math.round(task.progressPct)}%`;
  }
  return task.label;
}

export interface AgentWorkSwimlanesViewProps extends Omit<AgentWorkSwimlanesProps, "defaultMinimized"> {
  minimized: boolean;
  onToggleMinimize: () => void;
  zoom?: number;
  panPct?: number;
  isDragging?: boolean;
  followLive?: boolean;
  onSelectPreset?: (presetId: SwimlaneZoomPresetId) => void;
  onZoomIn?: () => void;
  onZoomOut?: () => void;
  onResumeLive?: () => void;
  onResetZoom?: () => void;
  onViewportWheel?: (event: SwimlaneWheelEventLike) => void;
  onViewportPointerDown?: (event: SwimlanePointerEventLike) => void;
  onViewportPointerMove?: (event: SwimlanePointerEventLike) => void;
  onViewportPointerUp?: (event: SwimlanePointerEventLike) => void;
  onViewportPointerCancel?: (event: SwimlanePointerEventLike) => void;
  scrollRef?: RefObject<HTMLDivElement>;
  viewportRef?: RefObject<HTMLDivElement>;
  trackMeasureRef?: RefObject<HTMLDivElement>;
}

/** Hook-free presentation component for direct rendering and deterministic unit testing. */
export function AgentWorkSwimlanesView({
  lanes,
  nowPct = DEFAULT_NOW_PCT,
  ticks = DEFAULT_SWIMLANE_TICKS,
  resetMarkers = DEFAULT_RESET_MARKERS,
  title = "Agent-First Work Swimlanes",
  subtitle = "Completed, live active, and queued parallel tasks aligned against NOW and upcoming 5h / 7d quota resets.",
  minimized,
  onToggleMinimize,
  onSelectTask,
  zoom = DEFAULT_SWIMLANE_ZOOM,
  panPct = 0,
  isDragging = false,
  followLive = true,
  onSelectPreset,
  onZoomIn,
  onZoomOut,
  onResumeLive,
  onResetZoom,
  onViewportWheel,
  onViewportPointerDown,
  onViewportPointerMove,
  onViewportPointerUp,
  onViewportPointerCancel,
  scrollRef,
  viewportRef,
  trackMeasureRef,
}: AgentWorkSwimlanesViewProps) {
  const safeNowPct = clampPct(nowPct);
  const safeZoom = clampSwimlaneZoom(zoom);
  const safePanPct = clampSwimlanePanPct(panPct, safeZoom);
  const isPannable = safeZoom > 1;
  const canvasZoom = Math.round(safeZoom * 10000) / 10000;
  const visibleStartPct = Math.max(0, -safePanPct / canvasZoom);
  const visibleEndPct = Math.min(100, (100 - safePanPct) / canvasZoom);
  const canvasStyle = {
    width: `${Math.round(safeZoom * 10000) / 100}%`,
    left: `${safePanPct}%`,
  };

  return (
    <section
      className={`fw-timeline-panel swimlane-panel${minimized ? " is-minimized" : ""}`}
      data-min-id="timeline-swimlanes"
      aria-label="Agent-First Work Swimlane Timeline"
    >
      <div className="fw-timeline-head">
        <div className="fw-timeline-head-main">
          <div className="fw-timeline-title">
            <span className="fw-tl-led accent" aria-hidden="true" />
            <span>{title}</span>
          </div>
          <p className="fw-timeline-sub">{subtitle}</p>
        </div>
        <div className="fw-timeline-head-right">
          <div className="swimlane-legend" aria-label="Swimlane legend">
            <span className="swimlane-legend-item">
              <span className="swimlane-swatch is-done" aria-hidden="true" />
              Completed
            </span>
            <span className="swimlane-legend-item">
              <span className="swimlane-swatch is-active" aria-hidden="true" />
              Active
            </span>
            <span className="swimlane-legend-item">
              <span className="swimlane-swatch is-queued" aria-hidden="true" />
              Queued
            </span>
            <span className="swimlane-legend-item">
              <span className="swimlane-swatch is-now" aria-hidden="true" />
              NOW
            </span>
            <span className="swimlane-legend-item">
              <span className="swimlane-swatch is-reset" aria-hidden="true" />
              Quota Reset
            </span>
          </div>
          <button
            className="fw-tl-min-btn"
            type="button"
            data-min-target="timeline-swimlanes"
            aria-expanded={!minimized}
            aria-label="Minimize Agent-First Work Swimlanes"
            title={minimized ? "Expand" : "Minimize"}
            onClick={onToggleMinimize}
          >
            {minimized ? "+" : "−"}
          </button>
        </div>
      </div>

      {!minimized && (
        lanes.length === 0 ? (
          <div className="prio-empty-note" data-testid="swimlane-empty">
            No active agent or runner swimlanes reported yet.
          </div>
        ) : (
          <>
            <div
              className="swimlane-toolbar"
              role="toolbar"
              aria-label="Swimlane zoom and pan controls"
            >
              <div className="swimlane-zoom-presets" role="group" aria-label="Time window presets">
                {SWIMLANE_ZOOM_PRESETS.map((preset) => {
                  const isActive = Math.abs(safeZoom - preset.zoom) < 0.01;
                  return (
                    <button
                      key={preset.id}
                      type="button"
                      className={`fw-tl-mini-btn swimlane-zoom-btn${isActive ? " is-accent" : ""}`}
                      data-swimlane-preset={preset.id}
                      aria-pressed={isActive}
                      title={preset.title}
                      onClick={() => onSelectPreset?.(preset.id)}
                    >
                      {preset.label}
                    </button>
                  );
                })}
              </div>
              <div className="swimlane-zoom-actions" role="group" aria-label="Zoom controls">
                <button
                  type="button"
                  className="fw-tl-mini-btn swimlane-zoom-step"
                  data-swimlane-zoom-out="true"
                  aria-label="Zoom out timeline"
                  title="Zoom out"
                  disabled={safeZoom <= MIN_SWIMLANE_ZOOM + 1e-4}
                  onClick={() => onZoomOut?.()}
                >
                  −
                </button>
                <span
                  className="swimlane-zoom-readout"
                  data-testid="swimlane-zoom-readout"
                  aria-live="polite"
                >
                  {formatSwimlaneZoomPct(safeZoom)}
                </span>
                <button
                  type="button"
                  className="fw-tl-mini-btn swimlane-zoom-step"
                  data-swimlane-zoom-in="true"
                  aria-label="Zoom in timeline"
                  title="Zoom in"
                  disabled={safeZoom >= MAX_SWIMLANE_ZOOM - 1e-4}
                  onClick={() => onZoomIn?.()}
                >
                  +
                </button>
                <button
                  type="button"
                  className={`fw-tl-mini-btn swimlane-zoom-live${followLive ? " is-accent" : ""}`}
                  data-swimlane-live="true"
                  aria-pressed={followLive}
                  aria-label="Follow live NOW at current zoom"
                  title={
                    followLive
                      ? "Following live NOW at current zoom"
                      : "Resume following live NOW at current zoom"
                  }
                  onClick={() => onResumeLive?.()}
                >
                  Live
                </button>
                <button
                  type="button"
                  className="fw-tl-mini-btn swimlane-zoom-reset"
                  data-swimlane-zoom-reset="true"
                  aria-label="Reset zoom to 100% centered on NOW"
                  title="Reset zoom to 100%"
                  onClick={() => onResetZoom?.()}
                >
                  Reset
                </button>
              </div>
            </div>

            <div className="swimlane-scroll" ref={scrollRef}>
              <div
                className={`swimlane-viewport${isPannable ? " is-pannable" : ""}${isDragging ? " is-dragging" : ""}`}
                ref={viewportRef}
                data-testid="swimlane-viewport"
                data-zoom={String(safeZoom)}
                data-pan-pct={String(safePanPct)}
                data-follow-live={String(followLive)}
                onWheel={onViewportWheel}
                onPointerDown={onViewportPointerDown}
                onPointerMove={onViewportPointerMove}
                onPointerUp={onViewportPointerUp}
                onPointerCancel={onViewportPointerCancel}
                onLostPointerCapture={(event) => {
                  // Transferring implicit touch capture can emit a loss from a child.
                  if (event.target === event.currentTarget) onViewportPointerUp?.(event);
                }}
              >
                <div className="swimlane-board">
                  <div className="swimlane-axis-row">
                    <div className="swimlane-axis-title">Agent / Compute</div>
                    <div
                      className="swimlane-axis-scale"
                      ref={trackMeasureRef}
                      aria-hidden="true"
                    >
                      <div className="swimlane-axis-canvas" style={canvasStyle}>
                        {resolveTickCollisions(ticks, resetMarkers).map((tick, idx) => {
                          const kindCls =
                            tick.kind === "start"
                              ? " is-start"
                              : tick.kind === "end"
                                ? " is-end"
                                : tick.kind === "now"
                                  ? " is-now"
                                  : tick.kind === "reset"
                                    ? " is-reset"
                                    : "";
                          return (
                            <span
                              key={`${tick.label}-${idx}`}
                              className={`swimlane-tick${kindCls}`}
                              style={{ left: `${clampPct(tick.positionPct)}%` }}
                            >
                              {tick.label}
                            </span>
                          );
                        })}
                        {resetMarkers.map((marker) => (
                          <span
                            key={`axis-${marker.id}`}
                            className="swimlane-tick is-reset"
                            style={{ left: `${clampPct(marker.positionPct)}%` }}
                          >
                            {marker.label}
                          </span>
                        ))}
                      </div>
                    </div>
                  </div>

                  <div className="swimlane-lanes-wrap">
                    <div className="swimlane-overlay-guides" aria-hidden="true">
                      <div className="swimlane-guides-canvas" style={canvasStyle}>
                        <div
                          className="swimlane-now-line"
                          data-testid="swimlane-now-line"
                          style={{ left: `${safeNowPct}%` }}
                        />
                        {resetMarkers.map((marker) => (
                          <div
                            key={marker.id}
                            className="swimlane-reset-line"
                            data-reset-marker={marker.id}
                            style={{ left: `${clampPct(marker.positionPct)}%` }}
                            title={marker.title ?? marker.label}
                          >
                            <span className="swimlane-reset-tag">{marker.shortTag}</span>
                          </div>
                        ))}
                      </div>
                    </div>

                    {lanes.map((lane) => {
                      const visibleTasks = lane.tasks.flatMap((task) => {
                        const { left, width } = clampBarRange(
                          task.startPct, task.widthPct, visibleStartPct, visibleEndPct,
                        );
                        return width > 0
                          ? [{ task, id: task.id, startPct: left, widthPct: width }]
                          : [];
                      });
                      const { rows, rowCount } = assignSwimlaneRows(visibleTasks);
                      return (
                      <div className="swimlane-row" key={lane.id} data-swimlane-id={lane.id}>
                        <div className="swimlane-agent">
                          <div className="swimlane-agent-name">
                            <span className={ledClass(lane.ledTone)} aria-hidden="true" />
                            <span>{lane.name}</span>
                          </div>
                          <div className="swimlane-agent-sub">{lane.subtitle}</div>
                        </div>
                        <div
                          className="swimlane-track"
                          style={{ height: `${rowCount * LANE_ROW_PX + LANE_PAD_PX}px` }}
                        >
                          <div className="swimlane-track-canvas" style={canvasStyle}>
                            {visibleTasks.map(({ task, startPct, widthPct }) => {
                              const statusCls =
                                task.status === "done"
                                  ? "is-done"
                                  : task.status === "active"
                                    ? "is-active"
                                    : "is-queued";
                              const label = formatTaskLabel(task);
                              const barStyle = {
                                left: `${startPct}%`,
                                width: `${widthPct}%`,
                                top: `${4 + (rows.get(task.id) ?? 0) * LANE_ROW_PX}px`,
                                bottom: "auto",
                                height: `${LANE_ROW_PX - 4}px`,
                              };
                              const tooltip = task.title && task.etaLabel && task.status !== "done"
                                ? `${task.title} · ${task.etaLabel}`
                                : task.title ?? label;

                              if (onSelectTask) {
                                return (
                                  <button
                                    key={task.id}
                                    type="button"
                                    className={`swimlane-bar ${statusCls}`}
                                    data-swimlane-task={task.id}
                                    style={barStyle}
                                    title={tooltip}
                                    onClick={() => onSelectTask(lane.id, task)}
                                  >
                                    <span className="swimlane-bar-dot" aria-hidden="true" />
                                    <span>{label}</span>
                                  </button>
                                );
                              }

                              return (
                                <div
                                  key={task.id}
                                  className={`swimlane-bar ${statusCls}`}
                                  data-swimlane-task={task.id}
                                  style={barStyle}
                                  title={tooltip}
                                >
                                  <span className="swimlane-bar-dot" aria-hidden="true" />
                                  <span>{label}</span>
                                </div>
                              );
                            })}
                          </div>
                        </div>
                      </div>
                      );
                    })}
                  </div>
                </div>
              </div>
            </div>
          </>
        )
      )}
    </section>
  );
}

export function AgentWorkSwimlanes({
  minimized: controlledMinimized,
  defaultMinimized = false,
  onToggleMinimize,
  onSelectTask,
  nowPct = DEFAULT_NOW_PCT,
  ...rest
}: AgentWorkSwimlanesProps) {
  const [internalMinimized, setInternalMinimized] = useState(defaultMinimized);
  const minimized = controlledMinimized ?? internalMinimized;

  const [viewport, setViewport] = useState<SwimlaneViewportState>({
    zoom: DEFAULT_SWIMLANE_ZOOM,
    panPct: 0,
  });
  const [isDragging, setIsDragging] = useState(false);
  const [followLive, setFollowLive] = useState(true);

  const scrollRef = useRef<HTMLDivElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const trackMeasureRef = useRef<HTMLDivElement>(null);
  const nowPctRef = useRef(nowPct);
  nowPctRef.current = nowPct;

  const controllerRef = useRef<SwimlaneViewportController | null>(null);
  if (!controllerRef.current) {
    controllerRef.current = createSwimlaneViewportController({
      initialState: viewport,
      getNowPct: () => nowPctRef.current,
      getTrackRect: () => trackMeasureRef.current?.getBoundingClientRect() ?? null,
      onStateChange: setViewport,
      onDraggingChange: setIsDragging,
      onFollowLiveChange: setFollowLive,
    });
  }

  // eslint-disable-next-line no-restricted-syntax -- push the live clock into the viewport controller.
  useEffect(() => {
    controllerRef.current?.syncNow(nowPct);
  }, [nowPct]);

  // Prevent browser page-zoom on Ctrl/Meta+wheel or trackpad pinch via a non-passive listener.
  // eslint-disable-next-line no-restricted-syntax -- non-passive wheel listener that blocks browser page zoom.
  useEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    const onNativeWheel = (event: WheelEvent) => {
      if (event.ctrlKey || event.metaKey) {
        event.preventDefault();
      }
    };
    el.addEventListener("wheel", onNativeWheel, { passive: false });
    return () => {
      el.removeEventListener("wheel", onNativeWheel);
    };
  }, [minimized, rest.lanes.length]);

  const handleToggleMinimize = () => {
    const next = !minimized;
    if (controlledMinimized === undefined) {
      setInternalMinimized(next);
    }
    onToggleMinimize?.(next);
  };

  const handleSelectPreset = useCallback((presetId: SwimlaneZoomPresetId) => {
    controllerRef.current?.selectPreset(presetId);
  }, []);

  const handleZoomIn = useCallback(() => {
    controllerRef.current?.zoomIn();
  }, []);

  const handleZoomOut = useCallback(() => {
    controllerRef.current?.zoomOut();
  }, []);

  const centerScrollOnNow = useCallback(() => {
    const scroller = scrollRef.current;
    const track = trackMeasureRef.current;
    if (scroller && scroller.scrollWidth > scroller.clientWidth) {
      const safeNow = clampPct(nowPctRef.current);
      const trackWidth = track ? track.clientWidth : scroller.scrollWidth;
      const trackOffset = track ? track.offsetLeft : 0;
      const targetX = trackOffset + (safeNow / 100) * trackWidth - scroller.clientWidth / 2;
      scroller.scrollLeft = Math.max(0, Math.min(scroller.scrollWidth - scroller.clientWidth, targetX));
    }
  }, []);

  const handleResumeLive = useCallback(() => {
    controllerRef.current?.resumeLive();
    centerScrollOnNow();
  }, [centerScrollOnNow]);

  const handleResetZoom = useCallback(() => {
    controllerRef.current?.reset();
    centerScrollOnNow();
  }, [centerScrollOnNow]);

  const handleViewportWheel = useCallback((event: SwimlaneWheelEventLike) => {
    controllerRef.current?.handleWheel(event);
  }, []);

  const handleViewportPointerDown = useCallback((event: SwimlanePointerEventLike) => {
    controllerRef.current?.handlePointerDown(event);
  }, []);

  const handleViewportPointerMove = useCallback((event: SwimlanePointerEventLike) => {
    controllerRef.current?.handlePointerMove(event);
  }, []);

  const handleViewportPointerUp = useCallback((event: SwimlanePointerEventLike) => {
    controllerRef.current?.handlePointerUp(event);
  }, []);

  const handleSelectTask = onSelectTask
    ? (laneId: string, task: SwimlaneTask) => {
        if (controllerRef.current?.consumeSuppressClick()) return;
        onSelectTask(laneId, task);
      }
    : undefined;

  return (
    <AgentWorkSwimlanesView
      {...rest}
      nowPct={nowPct}
      minimized={minimized}
      onToggleMinimize={handleToggleMinimize}
      onSelectTask={handleSelectTask}
      zoom={viewport.zoom}
      panPct={viewport.panPct}
      isDragging={isDragging}
      followLive={followLive}
      onSelectPreset={handleSelectPreset}
      onZoomIn={handleZoomIn}
      onZoomOut={handleZoomOut}
      onResumeLive={handleResumeLive}
      onResetZoom={handleResetZoom}
      onViewportWheel={handleViewportWheel}
      onViewportPointerDown={handleViewportPointerDown}
      onViewportPointerMove={handleViewportPointerMove}
      onViewportPointerUp={handleViewportPointerUp}
      onViewportPointerCancel={handleViewportPointerUp}
      scrollRef={scrollRef}
      viewportRef={viewportRef}
      trackMeasureRef={trackMeasureRef}
    />
  );
}
