import { SPECTRUM_BAR_COUNT, SPECTRUM_TICK_MS, startSpectrumAnimation, type MotionQuery } from "./VisualizerPanel";
import { computeSpectrumBands, SPECTRUM_PHASE_STEP, type SpectrumResult, type VisualizerTelemetry } from "./visualizerModel";

export interface IntersectionObserverLike {
  observe(target: Element): void;
  unobserve(target: Element): void;
  disconnect(): void;
}

export type IntersectionObserverCallbackLike = (
  entries: readonly { target: Element; isIntersecting: boolean }[],
) => void;

export type IntersectionObserverCtor = new (
  callback: IntersectionObserverCallbackLike,
  options?: IntersectionObserverInit,
) => IntersectionObserverLike;

export interface SharedSpectrumClockOptions {
  telemetry?: VisualizerTelemetry | null;
  barCount?: number;
  intervalMs?: number;
  phaseStep?: number;
  fixedPhase?: number;
  motionQuery?: MotionQuery | null;
  intersectionObserver?: IntersectionObserverCtor | null;
  computeBands?: typeof computeSpectrumBands;
}

export interface SharedSpectrumSyncState {
  telemetry?: VisualizerTelemetry | null;
  fixedPhase?: number;
  spectrumTileIds: readonly number[];
}

export interface SharedSpectrumClock {
  subscribe: (listener: () => void) => () => void;
  getPhase: () => number;
  getSnapshot: () => SpectrumResult;
  getSpectrum: (telemetry: VisualizerTelemetry | null | undefined, fixedPhase?: number) => SpectrumResult;
  getTileRef: (id: number) => (element: Element | null) => void;
  setTileElement: (id: number, element: Element | null) => void;
  sync: (state: SharedSpectrumSyncState) => void;
  start: () => void;
  stop: () => void;
}

function defaultIntersectionObserver(): IntersectionObserverCtor | null {
  return typeof globalThis.IntersectionObserver === "function"
    ? (globalThis.IntersectionObserver as unknown as IntersectionObserverCtor)
    : null;
}

/// Shared Pulse Spectrum clock for a MultiVisualizerDeck: runs at most one animation timer and computes
/// spectrum bands once per tick across all Pulse Spectrum tiles sharing the same telemetry snapshot.
/// Pauses automatically when all spectrum tiles are offscreen (via IntersectionObserver, with a safe
/// visible fallback when unavailable) or when prefers-reduced-motion is enabled.
export function createSharedSpectrumClock(options: SharedSpectrumClockOptions = {}): SharedSpectrumClock {
  const barCount = options.barCount ?? SPECTRUM_BAR_COUNT;
  const intervalMs = options.intervalMs ?? SPECTRUM_TICK_MS;
  const phaseDelta = (options.phaseStep ?? SPECTRUM_PHASE_STEP) * intervalMs / 120;
  const computeBands = options.computeBands ?? computeSpectrumBands;
  const ObserverCtor = options.intersectionObserver !== undefined
    ? options.intersectionObserver
    : defaultIntersectionObserver();

  let telemetry: VisualizerTelemetry | null | undefined = options.telemetry;
  let fixedPhase: number | undefined = options.fixedPhase;
  let phase = fixedPhase ?? 0;
  let active = false;
  let stopAnimation: (() => void) | null = null;
  let observer: IntersectionObserverLike | null = null;

  let spectrumTileIds = new Set<number>();
  const tileElements = new Map<number, Element>();
  const elementToId = new Map<Element, number>();
  const visibilityById = new Map<number, boolean>();
  const tileRefCallbacks = new Map<number, (element: Element | null) => void>();
  const listeners = new Set<() => void>();

  let cache: {
    telemetry: VisualizerTelemetry | null | undefined;
    barCount: number;
    phase: number;
    result: SpectrumResult;
  } | null = null;

  const computeMemoized = (nextTelemetry: VisualizerTelemetry | null | undefined, nextPhase: number): SpectrumResult => {
    if (cache && cache.telemetry === nextTelemetry && cache.barCount === barCount && cache.phase === nextPhase) {
      return cache.result;
    }
    const result = computeBands(nextTelemetry, barCount, nextPhase);
    cache = { telemetry: nextTelemetry, barCount, phase: nextPhase, result };
    return result;
  };

  const getSnapshot = (): SpectrumResult => computeMemoized(telemetry, fixedPhase ?? phase);

  const hasVisibleSpectrumTile = (): boolean => {
    if (spectrumTileIds.size === 0) return false;
    if (ObserverCtor === null) return true;
    for (const id of spectrumTileIds) {
      if (visibilityById.get(id) === true) return true;
    }
    return false;
  };

  const shouldRun = (): boolean => {
    if (!active || fixedPhase !== undefined || !hasVisibleSpectrumTile()) return false;
    return !getSnapshot().telemetryUnavailable;
  };

  const onTick = () => {
    phase += phaseDelta;
    computeMemoized(telemetry, fixedPhase ?? phase);
    for (const listener of listeners) listener();
  };

  const syncClock = () => {
    if (shouldRun()) {
      if (stopAnimation === null) {
        stopAnimation = options.motionQuery !== undefined
          ? startSpectrumAnimation(onTick, intervalMs, options.motionQuery)
          : startSpectrumAnimation(onTick, intervalMs);
      }
    } else if (stopAnimation !== null) {
      stopAnimation();
      stopAnimation = null;
    }
  };

  const onIntersect: IntersectionObserverCallbackLike = (entries) => {
    let changed = false;
    for (const entry of entries) {
      const id = elementToId.get(entry.target);
      if (id !== undefined && visibilityById.get(id) !== entry.isIntersecting) {
        visibilityById.set(id, entry.isIntersecting);
        changed = true;
      }
    }
    if (changed) syncClock();
  };

  const setTileElement = (id: number, element: Element | null) => {
    const previous = tileElements.get(id);
    if (previous === (element ?? undefined)) return;
    if (previous !== undefined) {
      observer?.unobserve(previous);
      elementToId.delete(previous);
      tileElements.delete(id);
      visibilityById.delete(id);
    }
    if (element !== null) {
      tileElements.set(id, element);
      elementToId.set(element, id);
      observer?.observe(element);
    }
    syncClock();
  };

  const getTileRef = (id: number) => {
    let callback = tileRefCallbacks.get(id);
    if (!callback) {
      callback = (element: Element | null) => setTileElement(id, element);
      tileRefCallbacks.set(id, callback);
    }
    return callback;
  };

  const sync = (state: SharedSpectrumSyncState) => {
    telemetry = state.telemetry;
    fixedPhase = state.fixedPhase;
    spectrumTileIds = new Set(state.spectrumTileIds);
    syncClock();
  };

  const start = () => {
    if (active) return;
    active = true;
    if (observer === null && ObserverCtor !== null) {
      observer = new ObserverCtor(onIntersect);
      for (const element of tileElements.values()) {
        observer.observe(element);
      }
    }
    syncClock();
  };

  const stop = () => {
    active = false;
    if (stopAnimation !== null) {
      stopAnimation();
      stopAnimation = null;
    }
    if (observer !== null) {
      observer.disconnect();
      observer = null;
    }
    visibilityById.clear();
  };

  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };

  return {
    subscribe,
    getPhase: () => fixedPhase ?? phase,
    getSnapshot,
    getSpectrum: (nextTelemetry, nextFixedPhase) => computeMemoized(nextTelemetry, nextFixedPhase ?? phase),
    getTileRef,
    setTileElement,
    sync,
    start,
    stop,
  };
}
