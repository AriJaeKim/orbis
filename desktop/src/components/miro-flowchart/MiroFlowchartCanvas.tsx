import { useEffect, useRef, useState, type CSSProperties, type PointerEvent } from "react";
import {
  CONTENT_BOUNDS, DEFAULT_STAGES, INITIAL_TRANSFORM, MIN_SCALE, STAGE_GAP, STAGE_HEIGHT, STAGE_WIDTH,
  fitAll, pan, pinch, zoomAt, type Point,
} from "./miroFlowchartModel";
import "./miroFlowchart.css";

type StageLabels = readonly [string, string, string, string, string];

export function MiroFlowchartCanvas({ stages = DEFAULT_STAGES }: { stages?: StageLabels }) {
  const surface = useRef<HTMLDivElement>(null);
  const pointers = useRef(new Map<number, Point>());
  const [view, setView] = useState(INITIAL_TRANSFORM);

  function fit() {
    const element = surface.current;
    if (element?.clientWidth && element.clientHeight) {
      setView(fitAll({ width: element.clientWidth, height: element.clientHeight }, CONTENT_BOUNDS));
    }
  }

  // eslint-disable-next-line no-restricted-syntax -- ResizeObserver and non-passive wheel listener on the canvas.
  useEffect(() => {
    const element = surface.current;
    if (!element) return;

    // Fit once the surface has a layout, including when initially hidden.
    const observer = new ResizeObserver(() => {
      if (element.clientWidth && element.clientHeight) {
        fit();
        observer.disconnect();
      }
    });
    observer.observe(element);

    function wheel(event: WheelEvent) {
      if (!element) return;
      event.preventDefault();
      const rect = element.getBoundingClientRect();
      const anchor = { x: event.clientX - rect.left, y: event.clientY - rect.top };
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? rect.height : 1;
      const delta = Math.max(-500, Math.min(500, event.deltaY * unit));
      setView(current => zoomAt(current, anchor, Math.exp(-delta * 0.002)));
    }

    element.addEventListener("wheel", wheel, { passive: false });
    return () => {
      element.removeEventListener("wheel", wheel);
      observer.disconnect();
    };
  }, []);

  function point(event: PointerEvent<HTMLDivElement>): Point {
    const rect = event.currentTarget.getBoundingClientRect();
    return { x: event.clientX - rect.left, y: event.clientY - rect.top };
  }

  function start(event: PointerEvent<HTMLDivElement>) {
    const active = pointers.current;
    if (event.button !== 0 || active.size >= 2) return;
    if (event.target instanceof Element && event.target.closest("button, a, input, select, textarea")) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    active.set(event.pointerId, point(event));
    event.currentTarget.dataset.panning = "true";
  }

  function move(event: PointerEvent<HTMLDivElement>) {
    const active = pointers.current;
    const previous = active.get(event.pointerId);
    if (!previous) return;
    const before = [...active.values()];
    const next = point(event);
    active.set(event.pointerId, next);
    const after = [...active.values()];
    setView(current => before.length === 2
      ? pinch(current, before, after)
      : pan(current, { x: next.x - previous.x, y: next.y - previous.y }));
  }

  function stop(event: PointerEvent<HTMLDivElement>) {
    pointers.current.delete(event.pointerId);
    if (!pointers.current.size) delete event.currentTarget.dataset.panning;
  }

  const grid = 24 * view.scale * (view.scale < MIN_SCALE * 2 ? 2 : 1);

  return (
    <section className="miro-flowchart" aria-label="Workflow flowchart">
      <div
        ref={surface}
        className="miro-flowchart__surface"
        style={{ backgroundPosition: `${view.tx}px ${view.ty}px`, backgroundSize: `${grid}px ${grid}px` }}
        onPointerDown={start}
        onPointerMove={move}
        onPointerUp={stop}
        onPointerCancel={stop}
        onLostPointerCapture={stop}
      >
        <ol
          className="miro-flowchart__stages"
          style={{ '--miro-stage-gap': `${STAGE_GAP}px`, gap: STAGE_GAP, transform: `translate(${view.tx}px, ${view.ty}px) scale(${view.scale})` } as CSSProperties}
        >
          {stages.map((stage, index) => (
            <li key={index} style={{ width: STAGE_WIDTH, height: STAGE_HEIGHT }}>
              {stage}
            </li>
          ))}
        </ol>
      </div>
      <div className="miro-flowchart__controls">
        <span>{Math.round(view.scale * 100)}%</span>
        <button type="button" onClick={fit}>Fit all</button>
      </div>
    </section>
  );
}
