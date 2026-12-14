import { ArrowUpRight, Circle, Eraser, Highlighter, Minus, MousePointer2, PenLine, Square, StickyNote } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type PointerEvent } from "react";
import type { PdfDrawing, PdfDrawingInput, PdfDrawingKind, PdfEraseInput, PdfHighlight, PdfPoint } from "./client";
import { HighlightColorPicker } from "./highlight-color-picker";
import "./pdf-markup.css";

export type PdfMarkupTool = "select" | "highlight" | "eraser" | PdfDrawingKind;

const tools = [
  { value: "select", label: "Select text", Icon: MousePointer2 },
  { value: "highlight", label: "Highlight", Icon: Highlighter },
  { value: "pen", label: "Pen", Icon: PenLine },
  { value: "line", label: "Draw line", Icon: Minus },
  { value: "arrow", label: "Draw arrow", Icon: ArrowUpRight },
  { value: "rectangle", label: "Draw rectangle", Icon: Square },
  { value: "ellipse", label: "Draw ellipse", Icon: Circle },
  { value: "note", label: "Page note", Icon: StickyNote },
  { value: "eraser", label: "Eraser", Icon: Eraser },
] as const;

const strokeWidth = 0.0035;
const maxPenPoints = 1024;
const maxEraseMarks = 512;

export function PdfMarkupTools({ tool, onToolChange, color, onColorChange, disabled }: {
  tool: PdfMarkupTool;
  onToolChange: (tool: PdfMarkupTool) => void;
  color: string;
  onColorChange: (color: string) => void;
  disabled?: boolean;
}) {
  return <div className="pdf-markup-tools" role="group" aria-label="PDF annotation tools">
    {tools.map(({ value, label, Icon }) =>
      <button key={value} type="button" className="icon-btn" aria-label={label} aria-pressed={tool === value}
        title={label} disabled={disabled} onClick={() => onToolChange(value)}>
        <Icon aria-hidden="true" />
      </button>)}
    <HighlightColorPicker color={color} onChange={onColorChange} disabled={disabled} />
  </div>;
}

type Size = { width: number; height: number };
type SurfaceEvent = PointerEvent<HTMLDivElement>;
type Erased = { highlights: Set<string>; drawings: Set<string> };
type PointerGesture = { pointer: number; surface: HTMLDivElement };
type DrawGesture = PointerGesture & { input: PdfDrawingInput; page: HTMLElement };
type EraseGesture = PointerGesture & { erased: Erased; previous?: PdfPoint };

function emptyErased(): Erased { return { highlights: new Set(), drawings: new Set() }; }

function pagePoint(point: PdfPoint, bounds: DOMRect): PdfPoint {
  return {
    x: Math.max(0, Math.min(1, (point.x - bounds.left) / bounds.width)),
    y: Math.max(0, Math.min(1, (point.y - bounds.top) / bounds.height)),
  };
}

function pixelPoint(point: PdfPoint, size: Size): PdfPoint {
  return { x: point.x * size.width, y: point.y * size.height };
}

function distance(first: PdfPoint, second: PdfPoint) {
  return Math.hypot(first.x - second.x, first.y - second.y);
}

function segmentDistance(point: PdfPoint, start: PdfPoint, end: PdfPoint) {
  const dx = end.x - start.x, dy = end.y - start.y;
  const lengthSquared = dx * dx + dy * dy;
  if (!lengthSquared) return distance(point, start);
  const fraction = Math.max(0, Math.min(1, ((point.x - start.x) * dx + (point.y - start.y) * dy) / lengthSquared));
  return Math.hypot(point.x - start.x - fraction * dx, point.y - start.y - fraction * dy);
}

function strokeSize(mark: PdfDrawingInput, size: Size) {
  return mark.width * Math.min(size.width, size.height);
}

function noteRadius(size: Size) {
  return Math.max(7, Math.min(22, Math.min(size.width, size.height) * 0.017));
}

function pathPoints(mark: PdfDrawingInput, size: Size) {
  const points = mark.points.map(point => pixelPoint(point, size));
  const [start, end] = points;
  if (!end) return points;
  if (mark.kind === "rectangle") {
    return [start, { x: end.x, y: start.y }, end, { x: start.x, y: end.y }, start];
  }
  if (mark.kind === "arrow") {
    const length = distance(start, end);
    if (!length) return points;
    const headSize = Math.min(length * 0.45, Math.max(strokeSize(mark, size) * 4, 8));
    const alongX = (end.x - start.x) * headSize / length;
    const alongY = (end.y - start.y) * headSize / length;
    const base = { x: end.x - alongX, y: end.y - alongY };
    return [
      start, end,
      { x: base.x + alongY * 0.48, y: base.y - alongX * 0.48 }, end,
      { x: base.x - alongY * 0.48, y: base.y + alongX * 0.48 },
    ];
  }
  return points;
}

function ellipseGeometry(mark: PdfDrawingInput, size: Size) {
  const [start, end = start] = mark.points.map(point => pixelPoint(point, size));
  return {
    cx: (start.x + end.x) / 2, cy: (start.y + end.y) / 2,
    rx: Math.abs(end.x - start.x) / 2, ry: Math.abs(end.y - start.y) / 2,
  };
}

function drawingHitTest(mark: PdfDrawing, point: PdfPoint, size: Size) {
  const tolerance = 7 + strokeSize(mark, size) / 2;
  if (mark.kind === "note") return distance(point, pixelPoint(mark.points[0], size)) <= noteRadius(size) + 3;
  if (mark.kind === "ellipse") {
    const { cx, cy, rx, ry } = ellipseGeometry(mark, size);
    if (!rx || !ry) return segmentDistance(point, { x: cx - rx, y: cy - ry }, { x: cx + rx, y: cy + ry }) <= tolerance;
    const fraction = Math.hypot((point.x - cx) / rx, (point.y - cy) / ry);
    const angle = Math.atan2((point.y - cy) / ry, (point.x - cx) / rx);
    if (!fraction) return Math.min(rx, ry) <= tolerance;
    return distance(point, { x: cx + rx * Math.cos(angle), y: cy + ry * Math.sin(angle) }) <= tolerance;
  }
  const points = pathPoints(mark, size);
  return points.some((end, index) => segmentDistance(point, points[index - 1] ?? end, end) <= tolerance);
}

function groupByPage<T extends { page: number }>(items: readonly T[]) {
  const grouped = new Map<number, T[]>();
  for (const item of items) {
    const page = grouped.get(item.page);
    if (page) page.push(item);
    else grouped.set(item.page, [item]);
  }
  return grouped;
}

export function usePdfMarkup({ tool, color, drawings, highlights, onDraw, onErase, disabled }: {
  tool: PdfMarkupTool;
  color: string;
  drawings: readonly PdfDrawing[];
  highlights: readonly PdfHighlight[];
  onDraw?: (input: PdfDrawingInput) => void | Promise<void>;
  onErase?: (input: PdfEraseInput) => void | boolean | Promise<void | boolean>;
  disabled?: boolean;
}) {
  const [draft, setDraft] = useState<PdfDrawingInput>();
  const [hidden, setHidden] = useState(emptyErased);
  const [error, setError] = useState("");
  const gesture = useRef<DrawGesture | EraseGesture | undefined>(undefined);
  const pending = useRef(false);
  const drawingsByPage = useMemo(() => groupByPage(drawings), [drawings]);
  const highlightsByPage = useMemo(() => groupByPage(highlights), [highlights]);

  function restore(erased: Erased) {
    setHidden(previous => ({
      highlights: new Set([...previous.highlights].filter(id => !erased.highlights.has(id))),
      drawings: new Set([...previous.drawings].filter(id => !erased.drawings.has(id))),
    }));
  }

  useEffect(() => {
    const active = gesture.current;
    if (!active || (!disabled && tool === ("erased" in active ? "eraser" : active.input.kind))) return;
    gesture.current = undefined;
    if (active.surface.hasPointerCapture(active.pointer)) active.surface.releasePointerCapture(active.pointer);
    if ("erased" in active) restore(active.erased);
    setDraft(undefined);
  }, [tool, disabled]);

  useEffect(() => {
    const liveHighlights = new Set(highlights.map(mark => mark.id));
    const liveDrawings = new Set(drawings.map(mark => mark.id));
    setHidden(previous => {
      const next = {
        highlights: new Set([...previous.highlights].filter(id => liveHighlights.has(id))),
        drawings: new Set([...previous.drawings].filter(id => liveDrawings.has(id))),
      };
      return next.highlights.size === previous.highlights.size && next.drawings.size === previous.drawings.size ? previous : next;
    });
  }, [drawings, highlights]);

  function eraseAt(active: EraseGesture, end: PdfPoint) {
    const start = active.previous ?? end;
    const steps = Math.max(1, Math.min(200, Math.ceil(distance(start, end) / 5)));
    const added = emptyErased();
    const boundsByPage = new Map<HTMLElement, DOMRect>();
    active.previous = end;
    const canErase = () => active.erased.highlights.size + active.erased.drawings.size < maxEraseMarks;
    for (let step = 1; step <= steps && canErase(); step += 1) {
      const fraction = step / steps;
      const point = { x: start.x + (end.x - start.x) * fraction, y: start.y + (end.y - start.y) * fraction };
      const page = document.elementFromPoint(point.x, point.y)?.closest<HTMLElement>("[data-pdf-page]");
      if (!page || !active.surface.contains(page)) continue;
      const number = Number(page.dataset.pdfPage);
      const pageDrawings = drawingsByPage.get(number);
      const pageHighlights = highlightsByPage.get(number);
      if (!pageDrawings?.length && !pageHighlights?.length) continue;
      const bounds = boundsByPage.get(page) ?? page.getBoundingClientRect();
      boundsByPage.set(page, bounds);
      const local = { x: point.x - bounds.left, y: point.y - bounds.top };
      for (const mark of pageDrawings ?? []) {
        if (canErase() && !hidden.drawings.has(mark.id) && !active.erased.drawings.has(mark.id) && drawingHitTest(mark, local, bounds)) {
          active.erased.drawings.add(mark.id);
          added.drawings.add(mark.id);
        }
      }
      for (const mark of pageHighlights ?? []) {
        if (!canErase() || hidden.highlights.has(mark.id) || active.erased.highlights.has(mark.id)) continue;
        const hit = mark.rects.some(rect => {
          const x = rect.x * bounds.width, y = rect.y * bounds.height;
          return local.x >= x - 5 && local.x <= x + rect.width * bounds.width + 5
            && local.y >= y - 5 && local.y <= y + rect.height * bounds.height + 5;
        });
        if (hit) {
          active.erased.highlights.add(mark.id);
          added.highlights.add(mark.id);
        }
      }
    }
    if (added.highlights.size || added.drawings.size) {
      setHidden(previous => ({
        highlights: new Set([...previous.highlights, ...added.highlights]),
        drawings: new Set([...previous.drawings, ...added.drawings]),
      }));
    }
  }

  function updateDrawing(active: DrawGesture, event: SurfaceEvent) {
    if (active.input.kind === "note") return;
    const bounds = active.page.getBoundingClientRect();
    if (!bounds.width || !bounds.height) return;
    const point = pagePoint({ x: event.clientX, y: event.clientY }, bounds);
    let points = active.input.points;
    if (active.input.kind === "pen") {
      const last = points[points.length - 1];
      if (distance(pixelPoint(last, bounds), pixelPoint(point, bounds)) < 1.5) return;
      if (points.length === maxPenPoints) points = points.filter((_point, index) => index % 2 === 0);
      points = [...points, point];
    } else {
      points = [points[0], point];
    }
    active.input = { ...active.input, points };
    setDraft(active.input);
  }

  function onPointerDown(event: SurfaceEvent) {
    if (tool === "select" || tool === "highlight") return false;
    if (disabled || pending.current || gesture.current || !event.isPrimary || event.button !== 0 || event.ctrlKey) return true;
    if (tool === "eraser" ? !onErase : !onDraw) return true;
    const page = (event.target as Element).closest<HTMLElement>("[data-pdf-page]");
    if (!page) return true;
    const bounds = page.getBoundingClientRect();
    if (!bounds.width || !bounds.height) return true;
    event.preventDefault();
    document.getSelection()?.removeAllRanges();
    const base = { pointer: event.pointerId, surface: event.currentTarget };
    setError("");
    if (tool === "eraser") {
      const active: EraseGesture = { ...base, erased: emptyErased() };
      gesture.current = active;
      eraseAt(active, { x: event.clientX, y: event.clientY });
    } else {
      const input: PdfDrawingInput = {
        kind: tool, page: Number(page.dataset.pdfPage), color, note: null, width: strokeWidth,
        points: [pagePoint({ x: event.clientX, y: event.clientY }, bounds)],
      };
      gesture.current = { ...base, input, page };
      if (tool !== "note") setDraft(input);
    }
    event.currentTarget.setPointerCapture(event.pointerId);
    return true;
  }

  function onPointerMove(event: SurfaceEvent) {
    const active = gesture.current;
    if (!active || active.pointer !== event.pointerId) return;
    if ("erased" in active) eraseAt(active, { x: event.clientX, y: event.clientY });
    else updateDrawing(active, event);
  }

  function onPointerUp(event: SurfaceEvent) {
    const active = gesture.current;
    if (!active || active.pointer !== event.pointerId) return;
    gesture.current = undefined;
    if ("erased" in active) {
      eraseAt(active, { x: event.clientX, y: event.clientY });
      if (!active.erased.highlights.size && !active.erased.drawings.size) return;
      pending.current = true;
      void Promise.resolve().then(() => onErase?.({
        highlight_ids: [...active.erased.highlights], drawing_ids: [...active.erased.drawings],
      })).then(success => {
        if (success === false) restore(active.erased);
      }).catch(failure => {
        restore(active.erased);
        setError(failure instanceof Error ? failure.message : String(failure));
      }).finally(() => { pending.current = false; });
      return;
    }
    updateDrawing(active, event);
    setDraft(undefined);
    const { input, page } = active;
    if (input.kind !== "note" && input.kind !== "pen") {
      const [first, last] = input.points;
      if (!last) return;
      const bounds = page.getBoundingClientRect();
      const dx = Math.abs(first.x - last.x) * bounds.width, dy = Math.abs(first.y - last.y) * bounds.height;
      if (input.kind === "ellipse" || input.kind === "rectangle" ? Math.min(dx, dy) < 3 : Math.hypot(dx, dy) < 3) return;
    }
    pending.current = true;
    void Promise.resolve().then(() => onDraw?.(input))
      .catch(failure => setError(failure instanceof Error ? failure.message : String(failure)))
      .finally(() => { pending.current = false; });
  }

  function onPointerCancel(event: SurfaceEvent) {
    const active = gesture.current;
    if (!active || active.pointer !== event.pointerId) return;
    gesture.current = undefined;
    if ("erased" in active) restore(active.erased);
    setDraft(undefined);
  }

  return {
    draft, error, hiddenHighlightIds: hidden.highlights, hiddenDrawingIds: hidden.drawings,
    onPointerDown, onPointerMove, onPointerUp, onPointerCancel, onLostPointerCapture: onPointerCancel,
  };
}

function DrawingShape({ mark, size, target }: { mark: PdfDrawingInput; size: Size; target?: boolean }) {
  const width = strokeSize(mark, size);
  const style = {
    stroke: mark.color, strokeWidth: width,
    strokeLinecap: "round" as const, strokeLinejoin: "round" as const,
  };
  if (mark.kind === "note") {
    const center = pixelPoint(mark.points[0], size);
    const radius = noteRadius(size);
    return <g className={target ? "pdf-note-mark pdf-drawing-target" : "pdf-note-mark"}
      transform={`translate(${center.x}, ${center.y}) scale(${radius / 9})`}>
      <title>{mark.note}</title>
      <rect x={-9} y={-9} width={18} height={18} rx={3} fill={mark.color} stroke="#3c332c" strokeWidth={0.75} />
      <path d="M-5-3H5M-5 0H5M-5 3H1" stroke="#26211f" strokeWidth={1} strokeLinecap="round" />
    </g>;
  }
  const className = target ? "pdf-drawing-target" : undefined;
  if (mark.kind === "ellipse") return <ellipse className={className} {...ellipseGeometry(mark, size)} fill="none" style={style} />;
  const points = pathPoints(mark, size);
  if (points.length === 1) {
    return <circle className={className} cx={points[0].x} cy={points[0].y} r={width / 2} fill={mark.color} />;
  }
  return <polyline className={className} points={points.map(point => `${point.x},${point.y}`).join(" ")} fill="none" style={style} />;
}

export function PdfDrawingOverlay({ width, height, drawings, draft, target }: Size & {
  drawings?: readonly PdfDrawing[];
  draft?: PdfDrawingInput;
  target?: string;
}) {
  if (!drawings?.length && !draft) return null;
  const size = { width, height };
  return <svg className="pdf-drawing-overlay" aria-hidden="true" viewBox={`0 0 ${width} ${height}`}>
    {drawings?.map(mark => <DrawingShape key={mark.id} mark={mark} size={size} target={target === mark.id} />)}
    {draft && <g opacity={0.72}><DrawingShape mark={draft} size={size} /></g>}
  </svg>;
}
