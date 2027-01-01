import { useEffect, useRef, useState, type PointerEvent } from "react";
import { hitTestProjectNode, layoutProjectNodes, projectOrbitPoint, type ProjectOrbitNode, type ProjectVisualizerData } from "./projectVisualizerModel";
import "./projectVisualizer.css";

type Props = { project?: ProjectVisualizerData | null };
type ViewState = { yaw: number; pitch: number };
type PaintedFrame = { project: NonNullable<Props["project"]>; width: number; height: number; nodes: ProjectOrbitNode[] };

export function ProjectVisualizerPanel({ project = null }: Props) {
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const viewRef = useRef<ViewState>({ yaw: 0.35, pitch: 0.56 });
  const dragRef = useRef<{ x: number; y: number } | null>(null);
  const lastPaintedFrameRef = useRef<PaintedFrame | null>(null);
  const [hovered, setHovered] = useState<ProjectOrbitNode | null>(null);
  const [reducedMotion, setReducedMotion] = useState(false);
  const [viewRevision, setViewRevision] = useState(0);
  const threads = project?.threads || [];
  const queue = project?.queue || [];
  const coreName = project?.orchestrator || "Orchestrator";

  // A hover belongs to the project it was made on.
  const [hoveredProject, setHoveredProject] = useState(project);
  if (hoveredProject !== project) {
    setHoveredProject(project);
    setHovered(null);
  }

  // eslint-disable-next-line no-restricted-syntax -- reduced-motion media query listener, removed on cleanup.
  useEffect(() => {
    const query = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    const update = () => setReducedMotion(Boolean(query?.matches));
    update();
    query?.addEventListener?.("change", update);
    return () => query?.removeEventListener?.("change", update);
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- canvas animation loop and its observers, stopped on cleanup.
  useEffect(() => {
    const canvas = canvasRef.current; const stage = stageRef.current;
    if (!canvas || !stage || !project) return;
    let frame = 0; let visible = false;
    const motion = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    const draw = (now: number) => {
      frame = 0;
      const rect = stage.getBoundingClientRect(); const width = Math.max(240, Math.round(rect.width || 420));
      const height = Math.max(180, Math.round(rect.height || 268)); const dpr = Math.min(window.devicePixelRatio || 1, 2);
      if (canvas.width !== width * dpr || canvas.height !== height * dpr) { canvas.width = width * dpr; canvas.height = height * dpr; }
      const ctx = canvas.getContext("2d");
      if (!ctx) return;
      const time = motion?.matches ? 0 : now / 1000;
      if (!dragRef.current && !motion?.matches) viewRef.current.yaw += 0.0022;
      ctx.save(); ctx.scale(dpr, dpr); ctx.clearRect(0, 0, width, height);
      const { yaw, pitch } = viewRef.current;
      const cx = width * 0.5; const cy = height * 0.52; const minDim = Math.min(width, height);
      const nodes = layoutProjectNodes(project, { width, height, yaw, pitch, time });
      lastPaintedFrameRef.current = { project, width, height, nodes };
      const light = document.documentElement.dataset.theme === "light" || document.body.classList.contains("theme-light");
      for (const [radius, color, dash] of [[minDim * 0.34, light ? "rgba(37,99,235,.28)" : "rgba(96,165,250,.34)", []], [minDim * 0.54, light ? "rgba(124,58,237,.24)" : "rgba(167,139,250,.28)", [4, 5]]] as const) {
        ctx.beginPath(); for (let i = 0; i <= 72; i += 1) { const a = i / 72 * Math.PI * 2;
          const point = projectOrbitPoint(Math.cos(a) * radius, 0, Math.sin(a) * radius, yaw, pitch, cx, cy);
          if (i === 0) ctx.moveTo(point.x, point.y); else ctx.lineTo(point.x, point.y);
        } ctx.setLineDash([...dash]); ctx.strokeStyle = color; ctx.lineWidth = 1.25; ctx.stroke();
      }
      ctx.setLineDash([]);
      const core = nodes.find(node => node.kind === "core")!;
      for (const node of nodes.filter(item => item.kind !== "core")) { ctx.beginPath(); ctx.moveTo(core.x, core.y); ctx.quadraticCurveTo((core.x + node.x) / 2, (core.y + node.y) / 2 - (node.kind === "thread" ? 12 : 18), node.x, node.y); ctx.strokeStyle = node.color + "99"; ctx.lineWidth = node.active ? 1.5 : 1; ctx.stroke(); }
      for (const node of nodes) {
        const r = Math.max(4, node.radius * node.scale * 1.15); const isHovered = hovered?.id === node.id;
        const glow = ctx.createRadialGradient(node.x, node.y, r * 0.2, node.x, node.y, r * 3);
        glow.addColorStop(0, node.color + "88"); glow.addColorStop(1, node.color + "00"); ctx.fillStyle = glow; ctx.beginPath(); ctx.arc(node.x, node.y, r * 3, 0, Math.PI * 2); ctx.fill();
        const sphere = ctx.createRadialGradient(node.x - r * .34, node.y - r * .34, r * .1, node.x, node.y, r);
        sphere.addColorStop(0, "#fff"); sphere.addColorStop(.28, node.color); sphere.addColorStop(1, light ? node.color : "#080e1a"); ctx.fillStyle = sphere; ctx.beginPath(); ctx.arc(node.x, node.y, r, 0, Math.PI * 2); ctx.fill();
        ctx.strokeStyle = node.color; ctx.lineWidth = isHovered ? 1.8 : 1; ctx.stroke();
        if (node.kind !== "queue" || isHovered) { ctx.font = `${node.kind === "core" ? "700 10.5px" : "500 9.5px"} ui-monospace, monospace`; ctx.textAlign = "center"; ctx.fillStyle = light ? "#0f172a" : "#e8eefc"; ctx.fillText(node.label, node.x, node.y + r + 13); }
      }
      ctx.restore();
      if (visible && !motion?.matches && !document.hidden) frame = requestAnimationFrame(draw);
    };
    const start = () => { if (visible && !frame) frame = requestAnimationFrame(draw); };
    const observer = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver(entries => { visible = entries.some(entry => entry.isIntersecting); if (visible) start(); else if (frame) { cancelAnimationFrame(frame); frame = 0; } }, { threshold: .05 });
    if (observer) observer.observe(stage); else { visible = true; start(); }
    const resize = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => { if (visible) { if (frame) cancelAnimationFrame(frame); frame = requestAnimationFrame(draw); } }); resize?.observe(stage);
    const visibility = () => { if (document.hidden && frame) { cancelAnimationFrame(frame); frame = 0; } else start(); };
    document.addEventListener("visibilitychange", visibility);
    const reducedChanged = () => { if (frame) cancelAnimationFrame(frame); frame = 0; if (visible) frame = requestAnimationFrame(draw); };
    motion?.addEventListener?.("change", reducedChanged);
    if (visible) start();
    return () => { if (frame) cancelAnimationFrame(frame); observer?.disconnect(); resize?.disconnect(); document.removeEventListener("visibilitychange", visibility); motion?.removeEventListener?.("change", reducedChanged); };
  }, [project, hovered, viewRevision]);

  function locate(event: PointerEvent<HTMLCanvasElement>) {
    const frame = lastPaintedFrameRef.current;
    if (!frame || frame.project !== project || frame.nodes.length === 0) return null;
    const rect = event.currentTarget.getBoundingClientRect();
    if (!(rect.width > 0 && rect.height > 0)) return null;
    const x = ((event.clientX - rect.left) / rect.width) * frame.width;
    const y = ((event.clientY - rect.top) / rect.height) * frame.height;
    return hitTestProjectNode(frame.nodes, x, y);
  }
  function onPointerDown(event: PointerEvent<HTMLCanvasElement>) { dragRef.current = { x: event.clientX, y: event.clientY }; event.currentTarget.setPointerCapture(event.pointerId); setHovered(locate(event)); }
  function onPointerMove(event: PointerEvent<HTMLCanvasElement>) {
    if (dragRef.current) { const dx = event.clientX - dragRef.current.x; const dy = event.clientY - dragRef.current.y; dragRef.current = { x: event.clientX, y: event.clientY }; viewRef.current.yaw += dx * .01; viewRef.current.pitch = Math.max(.18, Math.min(1.22, viewRef.current.pitch + dy * .008)); setViewRevision(revision => revision + 1); }
    else setHovered(locate(event));
  }
  function onPointerUp() { dragRef.current = null; }
  const caption = project ? `${coreName} at core · ${threads.length} thread(s) inner ring · ${queue.length} queue node(s) outer ring` : "No project selected · Choose a project to view its threads and queue";
  const hud = project ? `ORBIS · ${coreName.split(" ")[0].toUpperCase()} · ${threads.length}T · ${queue.length}Q` : "ORBIS · NO PROJECT";
  return <section className="project-visualizer" aria-label="Project Visualizer">
    <div className="project-visualizer__stage" ref={stageRef}>
      <div className="project-visualizer__grid" aria-hidden="true" />
      {(["tl", "tr", "bl", "br"] as const).map(position => <span key={position} className={`project-visualizer__reticle project-visualizer__reticle--${position}`} aria-hidden="true" />)}
      <div className="project-visualizer__hud">{hud}</div>
      <canvas ref={canvasRef} className="project-visualizer__canvas" role="img" aria-label="Project orbital visualizer" onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={onPointerUp} onPointerCancel={onPointerUp} onPointerLeave={onPointerUp} />
      <div className="project-visualizer__hint">{reducedMotion ? "Drag to orbit · Tap node" : "Drag to orbit · Tap node"}</div>
      {hovered && <div className="project-visualizer__tooltip" role="status"><strong>{hovered.fullTitle}</strong><span>{hovered.kind.toUpperCase()} · {hovered.status}</span></div>}
    </div>
    <p className="project-visualizer__caption">{caption}</p>
  </section>;
}
