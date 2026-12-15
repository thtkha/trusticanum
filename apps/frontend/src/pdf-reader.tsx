import {
  ChevronLeft, ChevronRight, Columns2, GalleryHorizontalEnd, GalleryVerticalEnd,
  Link2, Minus, MoveHorizontal, MoveVertical, Plus,
} from "lucide-react";
import {
  useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState,
  type CSSProperties, type PointerEvent,
} from "react";
import type { PDFDocumentLoadingTask, PDFDocumentProxy, PDFPageProxy, RenderTask } from "pdfjs-dist/legacy/build/pdf.mjs";
import workerUrl from "pdfjs-dist/legacy/build/pdf.worker.min.mjs?url";
import { client, explain, type PdfDrawing, type PdfDrawingInput, type PdfEraseInput, type PdfHighlight, type PdfSelection } from "./client";
import { PdfDrawingOverlay, PdfMarkupTools, usePdfMarkup, type PdfMarkupTool } from "./pdf-markup";
import type { ReaderView } from "./session";
import "./pdf-reader.css";

type PdfJs = typeof import("pdfjs-dist/legacy/build/pdf.mjs");
type Layout = "vertical" | "horizontal" | "spread";
type Fit = "width" | "height";
type Size = { width: number; height: number };
type Point = { x: number; y: number };
type PageBox = Size & { page: number; left: number; top: number; scale: number };
type PageLayout = Size & { pages: PageBox[]; rows: { start: number; end: number; pages: PageBox[] }[] };
type OpenPdf = { proxy: PDFDocumentProxy; pdfjs: PdfJs; firstPage: PDFPageProxy };
type ZoomAnchor = { page: number; point: Point; viewport: Point };

const pdfAssets = new URL(import.meta.env.DEV ? "/node_modules/pdfjs-dist/" : "./pdf-assets/", document.baseURI);
const padding = 12;
const gap = 12;
const maxRenderedPages = 14;
const noHighlights: PdfHighlight[] = [];
const noDrawings: PdfDrawing[] = [];
const defaultHighlightColor = "#ffcf3b";
const zoomStep = 1.2;
const minZoom = 0.5;
const maxZoom = 4;
const layoutControls = [
  { value: "vertical", label: "Vertical scrolling", Icon: GalleryVerticalEnd },
  { value: "horizontal", label: "Horizontal scrolling", Icon: GalleryHorizontalEnd },
  { value: "spread", label: "Two pages", Icon: Columns2 },
] as const;

function layoutPages(count: number, sizes: Map<number, Size>, first: Size, area: Size, layout: Layout, fit: Fit, zoom: number): PageLayout {
  const horizontal = layout === "horizontal";
  const perRow = layout === "spread" ? 2 : 1;
  const availableWidth = Math.max(1, area.width - 2 * padding);
  const availableHeight = Math.max(1, area.height - 2 * padding);
  const rows: PageLayout["rows"] = [];
  const pages: PageBox[] = [];
  let crossSize = horizontal ? availableHeight : availableWidth;
  let start = padding;

  for (let page = 1; page <= count; page += perRow) {
    const sizesInRow = Array.from({ length: Math.min(perRow, count - page + 1) }, (_, index) => sizes.get(page + index) ?? first);
    const horizontalGap = gap * (sizesInRow.length - 1);
    const widest = sizesInRow.reduce((sum, size) => sum + size.width, 0);
    const tallest = Math.max(...sizesInRow.map(size => size.height));
    const fitScale = fit === "width" ? Math.max(1, availableWidth - horizontalGap) / widest : availableHeight / tallest;
    const scale = fitScale * zoom;
    const width = widest * scale + horizontalGap;
    const height = tallest * scale;
    const end = start + (horizontal ? width : height);
    let nextLeft = horizontal ? start : 0;
    const boxes = sizesInRow.map((size, index) => {
      const box = { page: page + index, left: nextLeft, top: horizontal ? 0 : start, width: size.width * scale, height: size.height * scale, scale };
      nextLeft += box.width + gap;
      pages.push(box);
      return box;
    });
    rows.push({ start, end, pages: boxes });
    crossSize = Math.max(crossSize, horizontal ? height : width);
    start = end + gap;
  }

  for (const row of rows) {
    if (horizontal) {
      row.pages[0].top = padding + (crossSize - row.pages[0].height) / 2;
    } else {
      const last = row.pages[row.pages.length - 1];
      const offset = padding + (crossSize - last.left - last.width) / 2;
      for (const box of row.pages) box.left += offset;
    }
  }

  const longSize = start - gap + padding;
  return { pages, rows, width: horizontal ? longSize : crossSize + 2 * padding, height: horizontal ? crossSize + 2 * padding : longSize };
}

function nearbyRows(geometry: PageLayout, start: number, end: number) {
  let left = 0;
  let right = geometry.rows.length;
  while (left < right) {
    const middle = (left + right) >> 1;
    if (geometry.rows[middle].end <= start) left = middle + 1;
    else right = middle;
  }
  const pages: PageBox[] = [];
  for (let index = left; index < geometry.rows.length && geometry.rows[index].start < end; index++) {
    pages.push(...geometry.rows[index].pages);
  }
  return pages;
}

function clamp(value: number, min: number, max: number) {
  return Math.max(min, Math.min(max, value));
}

function zoomOrigin(surface: HTMLElement, geometry: PageLayout, horizontal: boolean, pointer?: Point): ZoomAnchor | undefined {
  const bounds = surface.getBoundingClientRect();
  const viewport = pointer ? {
    x: clamp(pointer.x - bounds.left, 0, surface.clientWidth),
    y: clamp(pointer.y - bounds.top, 0, surface.clientHeight),
  } : { x: surface.clientWidth / 2, y: surface.clientHeight / 2 };
  const x = surface.scrollLeft + viewport.x;
  const y = surface.scrollTop + viewport.y;
  const axis = horizontal ? x : y;
  const radius = horizontal ? surface.clientWidth : surface.clientHeight;
  let nearest: PageBox | undefined;
  let distance = Infinity;
  for (const box of nearbyRows(geometry, axis - radius, axis + radius)) {
    const dx = x - clamp(x, box.left, box.left + box.width);
    const dy = y - clamp(y, box.top, box.top + box.height);
    const distanceToPage = dx * dx + dy * dy;
    if (distanceToPage < distance) {
      nearest = box;
      distance = distanceToPage;
    }
  }
  if (!nearest) return;
  return {
    page: nearest.page, viewport,
    point: { x: (x - nearest.left) / nearest.width, y: (y - nearest.top) / nearest.height },
  };
}

function selectionIn(surface: HTMLElement): PdfSelection | undefined {
  const selection = document.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount !== 1) return;
  const range = selection.getRangeAt(0);
  const textLayerOf = (node: Node) => (node instanceof Element ? node : node.parentElement)?.closest(".pdf-text-layer");
  const layer = textLayerOf(range.startContainer);
  if (!layer || layer !== textLayerOf(range.endContainer) || !surface.contains(layer)) return;
  const page = layer.closest<HTMLElement>("[data-pdf-page]");
  const quote = selection.toString().trim();
  if (!page || !quote) return;
  const bounds = page.getBoundingClientRect();
  const rects = Array.from(range.getClientRects()).flatMap(rect => {
    const x = clamp((rect.left - bounds.left) / bounds.width, 0, 1);
    const y = clamp((rect.top - bounds.top) / bounds.height, 0, 1);
    const right = clamp((rect.right - bounds.left) / bounds.width, 0, 1);
    const bottom = clamp((rect.bottom - bounds.top) / bounds.height, 0, 1);
    if (right <= x || bottom <= y) return [];
    return [{ x, y, width: right - x, height: bottom - y }];
  });
  if (rects.length) return { page: Number(page.dataset.pdfPage), quote, rects };
}

function PdfPage({ doc, box, page, highlights, highlightTarget, drawings, drawingTarget, draft, onActivate }: {
  doc: OpenPdf; box: PageBox; page?: PDFPageProxy; highlights?: PdfHighlight[]; highlightTarget?: string;
  drawings: PdfDrawing[]; drawingTarget?: string; draft?: PdfDrawingInput;
  onActivate: (page: number) => void;
}) {
  const raster = useRef<HTMLDivElement>(null);
  const text = useRef<HTMLDivElement>(null);
  const [renderError, setRenderError] = useState("");

  useEffect(() => {
    const layer = text.current;
    if (!page || !layer) return;
    const textLayer = new doc.pdfjs.TextLayer({
      textContentSource: page.streamTextContent(), container: layer, viewport: page.getViewport({ scale: 1 }),
    });
    void textLayer.render().catch(() => undefined);
    return () => {
      textLayer.cancel();
      layer.replaceChildren();
    };
  }, [doc, page]);

  useEffect(() => {
    const holder = raster.current;
    if (!page || !holder) return;
    let active = true;
    let render: RenderTask | undefined;
    async function renderPage() {
      if (!page || !holder) return;
      try {
        const viewport = page.getViewport({ scale: box.scale });
        const pixelRatio = Math.min(window.devicePixelRatio || 1, 2, 8192 / viewport.width, 8192 / viewport.height,
          Math.sqrt(8_388_608 / (viewport.width * viewport.height)));
        const canvas = document.createElement("canvas");
        canvas.width = Math.max(1, Math.floor(viewport.width * pixelRatio));
        canvas.height = Math.max(1, Math.floor(viewport.height * pixelRatio));
        render = page.render({ canvas, viewport, transform: [pixelRatio, 0, 0, pixelRatio, 0, 0] });
        await render.promise;
        if (active) {
          holder.replaceChildren(canvas);
          setRenderError("");
        }
      } catch (error) {
        if (active) setRenderError(explain(error));
      }
    }
    // Scale the previous raster with CSS while the gesture is still changing the viewport.
    const timer = holder.firstChild ? window.setTimeout(() => void renderPage(), 90) : undefined;
    if (timer === undefined) void renderPage();
    return () => {
      active = false;
      window.clearTimeout(timer);
      render?.cancel();
    };
  }, [page, box.scale]);

  const style = { left: box.left, top: box.top, width: box.width, height: box.height };
  return <section className="pdf-page" data-pdf-page={box.page} aria-label={`PDF page ${box.page}`} style={style}
    onPointerDown={event => { if (event.button === 0) onActivate(box.page); }}>
    <div className="pdf-page-raster" ref={raster} aria-hidden="true" />
    {renderError && <p className="inline-error" role="alert">{renderError}</p>}
    <div className="pdf-highlight-layer" aria-hidden="true">
      {highlights?.flatMap(highlight => highlight.rects.map((rect, index) =>
        <span key={`${highlight.id}:${index}`} className={highlightTarget === highlight.id ? "pdf-highlight-target" : undefined}
          style={{
            left: `${rect.x * 100}%`, top: `${rect.y * 100}%`, width: `${rect.width * 100}%`, height: `${rect.height * 100}%`,
            "--pdf-highlight-color": highlight.color ?? defaultHighlightColor,
          } as CSSProperties} />))}
    </div>
    <div className="pdf-text-layer" ref={text} style={{ "--total-scale-factor": box.scale * (page?.userUnit ?? 1) } as CSSProperties} />
    <PdfDrawingOverlay width={box.width} height={box.height} drawings={drawings} draft={draft} target={drawingTarget} />
  </section>;
}

export function PdfReader({
  documentId, versionId, requestedPage = 1, onPageChange, onCite, citeDisabled, active = true,
  highlights = noHighlights, onHighlight, highlightDisabled, highlightTarget, pageTargetToken,
  drawings = noDrawings, onDraw, onErase, drawingTarget, view, onViewChange,
}: {
  documentId: string; versionId: string; requestedPage?: number;
  onPageChange: (page: number) => void; onCite?: (page: number) => void; citeDisabled?: boolean;
  highlights?: PdfHighlight[]; onHighlight?: (selection: PdfSelection & { color: string }) => Promise<void> | void;
  highlightDisabled?: boolean;
  highlightTarget?: { id: string; token: number }; pageTargetToken?: number;
  drawings?: PdfDrawing[];
  onDraw?: (input: PdfDrawingInput) => void | Promise<void>;
  onErase?: (input: PdfEraseInput) => void | Promise<boolean | void>;
  drawingTarget?: { id: string; token: number };
  active?: boolean;
  view?: ReaderView;
  onViewChange?: (view: ReaderView) => void;
}) {
  const pageInputId = useId();
  const [doc, setDoc] = useState<OpenPdf>();
  const [pageInput, setPageInput] = useState(String(requestedPage));
  const [error, setError] = useState("");
  const [pageError, setPageError] = useState<{ page: number; message: string }>();
  const [area, setArea] = useState<Size>({ width: 600, height: 600 });
  const [layout, setLayout] = useState<Layout>(view?.layout ?? "vertical");
  const [fit, setFit] = useState<Fit>(view?.fit ?? "width");
  const [zoom, setZoom] = useState(view?.zoom ?? 1);
  const [visible, setVisible] = useState<number[]>([]);
  const [tool, setTool] = useState<PdfMarkupTool>("select");
  const [color, setColor] = useState(defaultHighlightColor);
  const [highlightError, setHighlightError] = useState("");
  const [sizes, setSizes] = useState(() => new Map<number, Size>());
  const [loadedPages, setLoadedPages] = useState(() => new Map<number, PDFPageProxy>());
  const scroll = useRef<HTMLDivElement>(null);
  const highlightDrag = useRef<{ id: number; page: HTMLElement; x: number; y: number } | undefined>(undefined);
  const highlightFrame = useRef(0);
  const highlightPending = useRef(false);
  const lastReported = useRef<number | undefined>(undefined);
  const oldGeometry = useRef<PageLayout | undefined>(undefined);
  const oldMode = useRef({ layout, fit });
  const oldTarget = useRef<number | undefined>(undefined);
  const oldDrawingTarget = useRef<number | undefined>(undefined);
  const oldPageTarget = useRef<number | undefined>(undefined);
  const handledPage = useRef<number | undefined>(undefined);
  const commandPosition = useRef<{ left: number; top: number } | undefined>(undefined);
  const requestedPages = useRef(new Set<number>());
  const zoomValue = useRef(zoom);
  const zoomFrame = useRef(0);
  const zoomRequest = useRef<{ factor: number; pointer?: Point } | undefined>(undefined);
  const zoomAnchor = useRef<ZoomAnchor | undefined>(undefined);
  const reportView = useRef(onViewChange);
  useLayoutEffect(() => { reportView.current = onViewChange; }, [onViewChange]);

  const highlightMode = tool === "highlight";
  const markup = usePdfMarkup({ tool, color, drawings, highlights, onDraw, onErase, disabled: highlightDisabled });

  const zoomBy = useCallback((factor: number, pointer?: Point) => {
    zoomRequest.current = { factor: (zoomRequest.current?.factor ?? 1) * factor, pointer };
    if (zoomFrame.current) return;
    zoomFrame.current = requestAnimationFrame(() => {
      zoomFrame.current = 0;
      const request = zoomRequest.current;
      zoomRequest.current = undefined;
      const surface = scroll.current;
      const geometry = oldGeometry.current;
      if (!request || !surface || !geometry) return;
      const next = clamp(zoomValue.current * request.factor, minZoom, maxZoom);
      if (next === zoomValue.current) return;
      zoomAnchor.current = zoomOrigin(surface, geometry, oldMode.current.layout === "horizontal", request.pointer);
      zoomValue.current = next;
      setZoom(next);
      reportView.current?.({ ...oldMode.current, zoom: next });
    });
  }, []);

  const cancelZoom = useCallback(() => {
    cancelAnimationFrame(zoomFrame.current);
    zoomFrame.current = 0;
    zoomRequest.current = undefined;
    zoomAnchor.current = undefined;
  }, []);

  useEffect(() => cancelZoom, [cancelZoom]);

  const savedLayout = view?.layout;
  const savedFit = view?.fit;
  const savedZoom = view?.zoom;
  useLayoutEffect(() => {
    if (savedLayout) setLayout(savedLayout);
    if (savedFit) setFit(savedFit);
    if (savedZoom !== undefined && savedZoom !== zoomValue.current) {
      cancelZoom();
      zoomValue.current = savedZoom;
      setZoom(savedZoom);
    }
  }, [savedLayout, savedFit, savedZoom, cancelZoom]);

  useEffect(() => {
    let active = true;
    let task: PDFDocumentLoadingTask | undefined;
    setError("");
    setPageError(undefined);
    setDoc(undefined);
    setVisible([]);
    setSizes(new Map());
    setLoadedPages(new Map());
    requestedPages.current = new Set();
    Promise.all([client.readPdf(documentId, versionId), import("pdfjs-dist/legacy/build/pdf.mjs")]).then(async ([bytes, pdfjs]) => {
      if (!active) return;
      pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;
      task = pdfjs.getDocument({
        data: new Uint8Array(bytes),
        useSystemFonts: true,
        cMapUrl: new URL("cmaps/", pdfAssets).href,
        cMapPacked: true,
        standardFontDataUrl: new URL("standard_fonts/", pdfAssets).href,
        wasmUrl: new URL("wasm/", pdfAssets).href,
        iccUrl: new URL("iccs/", pdfAssets).href,
      });
      const proxy = await task.promise;
      const firstPage = await proxy.getPage(1);
      if (active) setDoc({ proxy, firstPage, pdfjs });
    }).catch(error => { if (active) setError(explain(error)); });
    return () => { active = false; if (task) void task.destroy().catch(() => undefined); };
  }, [documentId, versionId]);

  useEffect(() => { setPageInput(String(requestedPage)); }, [requestedPage]);
  useLayoutEffect(() => {
    const surface = scroll.current;
    if (!surface) return;
    function measure() {
      const width = surface!.clientWidth;
      const height = surface!.clientHeight;
      if (width && height) setArea(previous => previous.width === width && previous.height === height ? previous : { width, height });
    }
    const observer = new ResizeObserver(measure);
    observer.observe(surface);
    measure();
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (!highlightMode) return;
    const clearDrag = () => { highlightDrag.current = undefined; };
    const cancel = () => {
      clearDrag();
      cancelAnimationFrame(highlightFrame.current);
      highlightFrame.current = 0;
    };
    // A drag that leaves the reader must not carry over to another gesture.
    window.addEventListener("pointerup", clearDrag);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("blur", cancel);
    return () => {
      cancel();
      window.removeEventListener("pointerup", clearDrag);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("blur", cancel);
    };
  }, [highlightMode]);

  useEffect(() => {
    if (!doc) return;
    const requested = requestedPages.current;
    for (const number of visible) {
      if (number === 1 || requested.has(number)) continue;
      requested.add(number);
      void doc.proxy.getPage(number).then(page => {
        if (requested !== requestedPages.current) return;
        const viewport = page.getViewport({ scale: 1 });
        const first = doc.firstPage.getViewport({ scale: 1 });
        if (viewport.width !== first.width || viewport.height !== first.height) {
          setSizes(previous => new Map(previous).set(number, { width: viewport.width, height: viewport.height }));
        }
        setLoadedPages(previous => new Map(previous).set(number, page));
      }).catch(error => {
        if (requested === requestedPages.current) setPageError({ page: number, message: explain(error) });
      });
    }
  }, [doc, visible]);

  const geometry = useMemo(() => doc ? layoutPages(doc.proxy.numPages, sizes, doc.firstPage.getViewport({ scale: 1 }), area, layout, fit, zoom) : undefined,
    [doc, sizes, area, layout, fit, zoom]);
  const highlightsByPage = useMemo(() => {
    const grouped = new Map<number, PdfHighlight[]>();
    for (const highlight of highlights) {
      const existing = grouped.get(highlight.page);
      if (existing) existing.push(highlight);
      else grouped.set(highlight.page, [highlight]);
    }
    return grouped;
  }, [highlights]);
  const drawingsByPage = useMemo(() => {
    const grouped = new Map<number, PdfDrawing[]>();
    for (const drawing of drawings) {
      const existing = grouped.get(drawing.page);
      if (existing) existing.push(drawing);
      else grouped.set(drawing.page, [drawing]);
    }
    return grouped;
  }, [drawings]);
  const targetHighlight = highlightTarget && highlights.find(item => item.id === highlightTarget.id);
  const targetDrawing = drawingTarget && drawings.find(item => item.id === drawingTarget.id);
  const missingPage = doc && (requestedPage < 1 || requestedPage > doc.proxy.numPages);
  const selectedPageError = pageError?.page === requestedPage ? pageError.message : "";

  useEffect(() => {
    if (!active) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const element = event.target instanceof Element ? event.target : undefined;
      if (event.defaultPrevented || element?.closest("dialog[open]")) return;
      if (event.key === "Escape" && tool !== "select") {
        event.preventDefault();
        setTool("select");
        return;
      }
      if (!doc || missingPage || !event.ctrlKey || event.altKey || event.metaKey ||
          element?.closest("input,textarea,select,[contenteditable=true]")) return;
      const increase = event.key === "+" || event.key === "=" || event.code === "NumpadAdd";
      const decrease = event.key === "-" || event.key === "_" || event.code === "NumpadSubtract";
      if (!increase && !decrease) return;
      event.preventDefault();
      zoomBy(increase ? zoomStep : 1 / zoomStep);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [active, doc, missingPage, tool, zoomBy]);

  useLayoutEffect(() => {
    const surface = scroll.current;
    if (!surface || !geometry) return;
    const horizontal = layout === "horizontal";
    const modeChanged = oldMode.current.layout !== layout || oldMode.current.fit !== fit;
    const oldBox = oldGeometry.current?.pages[requestedPage - 1];
    const pageChanged = oldPageTarget.current !== pageTargetToken ||
      (handledPage.current !== requestedPage && lastReported.current !== requestedPage);
    const targetChanged = targetHighlight && oldTarget.current !== highlightTarget?.token;
    const drawingChanged = targetDrawing && oldDrawingTarget.current !== drawingTarget?.token;
    const targetBox = geometry.pages[(drawingChanged ? targetDrawing.page : targetChanged ? targetHighlight.page : requestedPage) - 1];
    if (targetBox) {
      if (targetChanged || drawingChanged || pageChanged || modeChanged || !oldBox) {
        const rect = targetChanged ? targetHighlight.rects[0] : undefined;
        const point = drawingChanged ? targetDrawing.points[0]
          : rect ? { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 } : undefined;
        surface.scrollTo({
          left: point ? targetBox.left + targetBox.width * point.x - area.width / 2
            : horizontal ? targetBox.left - padding : targetBox.width <= area.width
              ? targetBox.left + targetBox.width / 2 - area.width / 2 : targetBox.left - padding,
          top: point ? targetBox.top + targetBox.height * point.y - area.height / 2
            : horizontal && targetBox.height <= area.height ? targetBox.top + targetBox.height / 2 - area.height / 2 : targetBox.top - padding,
        });
        commandPosition.current = { left: surface.scrollLeft, top: surface.scrollTop };
      } else if (oldGeometry.current !== geometry) {
        const anchor = zoomAnchor.current;
        const anchoredPage = anchor && geometry.pages[anchor.page - 1];
        if (anchor && anchoredPage) {
          surface.scrollTo({
            left: anchoredPage.left + anchor.point.x * anchoredPage.width - anchor.viewport.x,
            top: anchoredPage.top + anchor.point.y * anchoredPage.height - anchor.viewport.y,
          });
        } else {
          const left = targetBox.left + (surface.scrollLeft + area.width / 2 - oldBox.left) * targetBox.width / oldBox.width - area.width / 2;
          const top = targetBox.top + (surface.scrollTop + area.height / 2 - oldBox.top) * targetBox.height / oldBox.height - area.height / 2;
          surface.scrollTo({ left, top });
        }
        commandPosition.current = { left: surface.scrollLeft, top: surface.scrollTop };
      }
    }
    if (oldGeometry.current !== geometry) zoomAnchor.current = undefined;
    if (handledPage.current !== requestedPage) lastReported.current = undefined;
    handledPage.current = requestedPage;
    oldTarget.current = targetHighlight ? highlightTarget?.token : undefined;
    oldDrawingTarget.current = targetDrawing ? drawingTarget?.token : undefined;
    oldGeometry.current = geometry;
    oldMode.current = { layout, fit };
    oldPageTarget.current = pageTargetToken;

    function update(report: boolean) {
      const x = surface!.scrollLeft;
      const y = surface!.scrollTop;
      const axisPosition = horizontal ? x : y;
      const axisSize = horizontal ? area.width : area.height;
      const center = axisPosition + axisSize / 2;
      const axisDistance = (box: PageBox) => Math.abs((horizontal ? box.left + box.width / 2 : box.top + box.height / 2) - center);
      const near = nearbyRows(geometry!, axisPosition - axisSize / 2, axisPosition + axisSize * 1.5);
      const mounted = [...near].sort((a, b) => axisDistance(a) - axisDistance(b)).slice(0, maxRenderedPages).map(box => box.page).sort((a, b) => a - b);
      setVisible(previous => previous.length === mounted.length && previous.every((page, index) => mounted[index] === page) ? previous : mounted);
      if (!report || missingPage || (commandPosition.current?.left === x && commandPosition.current?.top === y)) return;
      commandPosition.current = undefined;
      const current = lastReported.current ?? requestedPage;
      let bestPage = current;
      let bestArea = 0;
      for (const box of near) {
        const width = Math.max(0, Math.min(x + area.width, box.left + box.width) - Math.max(x, box.left));
        const height = Math.max(0, Math.min(y + area.height, box.top + box.height) - Math.max(y, box.top));
        const visibleArea = width * height;
        if (visibleArea > bestArea + 0.1 || (visibleArea > 0 && Math.abs(visibleArea - bestArea) <= 0.1 && box.page === current)) {
          bestPage = box.page;
          bestArea = visibleArea;
        }
      }
      if (bestPage !== current) {
        lastReported.current = bestPage;
        onPageChange(bestPage);
      }
    }

    let frame = 0;
    const onScroll = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => update(true));
    };
    const onWheel = (event: WheelEvent) => {
      if (event.ctrlKey && !missingPage) {
        event.preventDefault();
        const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? area.height : 1;
        const delta = clamp(event.deltaY * unit, -200, 200);
        if (delta) zoomBy(Math.exp(-delta * 0.0016), { x: event.clientX, y: event.clientY });
        return;
      }
      if (!horizontal || event.shiftKey || event.deltaX || !event.deltaY) return;
      const verticalRoom = surface.scrollHeight - surface.clientHeight - surface.scrollTop;
      if (event.deltaY < 0 ? surface.scrollTop > 1 : verticalRoom > 1) return;
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? area.width : 1;
      surface.scrollLeft += event.deltaY * unit;
      event.preventDefault();
    };
    update(false);
    surface.addEventListener("scroll", onScroll, { passive: true });
    surface.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      cancelAnimationFrame(frame);
      surface.removeEventListener("scroll", onScroll);
      surface.removeEventListener("wheel", onWheel);
    };
  }, [geometry, requestedPage, area, layout, fit, missingPage, onPageChange, targetHighlight, highlightTarget?.token,
    targetDrawing, drawingTarget?.token, pageTargetToken, zoomBy]);

  function activatePage(page: number) {
    if (page === requestedPage) return;
    lastReported.current = page;
    onPageChange(page);
  }

  function jump(input: number) {
    const next = doc && Number.isInteger(input) ? clamp(input, 1, doc.proxy.numPages) : requestedPage;
    if (next !== requestedPage) onPageChange(next);
    setPageInput(String(next));
  }

  function startHighlight(event: PointerEvent<HTMLDivElement>) {
    highlightDrag.current = undefined;
    if (!highlightMode || !onHighlight || highlightDisabled || highlightFrame.current || highlightPending.current
      || !event.isPrimary || event.button !== 0 || event.pointerType === "touch") return;
    const page = (event.target as Element).closest(".pdf-text-layer")?.closest<HTMLElement>("[data-pdf-page]");
    if (page) highlightDrag.current = { id: event.pointerId, page, x: event.clientX, y: event.clientY };
  }

  function chooseTool(next: PdfMarkupTool) {
    const selection = document.getSelection();
    if (next !== "select" && selection?.anchorNode && scroll.current?.contains(selection.anchorNode)) selection.removeAllRanges();
    setTool(next);
  }

  function finishHighlight(event: PointerEvent<HTMLDivElement>) {
    const drag = highlightDrag.current;
    highlightDrag.current = undefined;
    if (!drag || drag.id !== event.pointerId || !onHighlight || highlightDisabled
      || Math.hypot(event.clientX - drag.x, event.clientY - drag.y) < 3
      || document.elementFromPoint(event.clientX, event.clientY)?.closest("[data-pdf-page]") !== drag.page) return;
    // Read the selection after the browser finishes the pointer gesture.
    highlightFrame.current = requestAnimationFrame(() => {
      highlightFrame.current = 0;
      const selection = selectionIn(drag.page);
      if (!selection) return;
      highlightPending.current = true;
      setHighlightError("");
      document.getSelection()?.removeAllRanges();
      void Promise.resolve().then(() => onHighlight({ ...selection, color }))
        .catch(error => setHighlightError(explain(error)))
        .finally(() => { highlightPending.current = false; });
    });
  }

  const nextFit = fit === "width" ? "height" : "width";
  const FitIcon = fit === "width" ? MoveHorizontal : MoveVertical;
  return <>
    <div className="reader-tools pdf-tools">
      <div className="page-controls">
        <button type="button" className="icon-btn" aria-label="Previous page" title="Previous page" disabled={!doc || requestedPage <= 1} onClick={() => jump(requestedPage - 1)}><ChevronLeft /></button>
        <form className="page-form" onSubmit={event => { event.preventDefault(); jump(Number(pageInput)); }}>
          <label htmlFor={pageInputId}>Page</label>
          <input id={pageInputId} inputMode="numeric" value={pageInput} disabled={!doc}
            onChange={event => setPageInput(event.target.value)} onBlur={() => jump(pageInput.trim() ? Number(pageInput) : NaN)} />
          <span>of {doc?.proxy.numPages ?? "–"}</span>
        </form>
        <button type="button" className="icon-btn" aria-label="Next page" title="Next page" disabled={!doc || requestedPage >= doc.proxy.numPages} onClick={() => jump(requestedPage + 1)}><ChevronRight /></button>
      </div>
      <div className="pdf-layout" role="group" aria-label="Page layout">
        {layoutControls.map(({ value, label, Icon }) =>
          <button key={value} type="button" className="icon-btn" aria-label={label} title={label}
            aria-pressed={layout === value} disabled={!doc} onClick={() => {
              setLayout(value);
              onViewChange?.({ layout: value, fit, zoom });
            }}><Icon /></button>)}
      </div>
      <div className="zoom-controls" role="group" aria-label="Page zoom">
        <button type="button" className="icon-btn" aria-label="Zoom out" title="Zoom out (Ctrl+−)"
          disabled={!doc || zoom <= minZoom} onClick={() => zoomBy(1 / zoomStep)}><Minus /></button>
        <button type="button" className="icon-btn pdf-fit" aria-label={`Fit ${nextFit}`}
          title={`Fit ${nextFit}`} disabled={!doc} onClick={() => {
            cancelZoom();
            zoomValue.current = 1;
            setFit(nextFit);
            setZoom(1);
            onViewChange?.({ layout, fit: nextFit, zoom: 1 });
          }}><FitIcon /></button>
        <button type="button" className="icon-btn" aria-label="Zoom in" title="Zoom in (Ctrl++)"
          disabled={!doc || zoom >= maxZoom} onClick={() => zoomBy(zoomStep)}><Plus /></button>
      </div>
      <div className="pdf-actions">
        <button className="button button-outline cite-button" type="button" disabled={!onCite || citeDisabled || !doc || !!error || !!missingPage || !!selectedPageError}
          title={onCite ? undefined : "Open a managed Markdown note beside this PDF"} onClick={() => onCite?.(requestedPage)}><Link2 /> Cite page</button>
      </div>
      {(onHighlight || onDraw || onErase) && <PdfMarkupTools tool={tool} onToolChange={chooseTool}
        color={color} onColorChange={setColor} disabled={!doc || !!missingPage} />}
    </div>
    <div className="pdf-scroll pdf-reader-scroll" ref={scroll} role="region" aria-label="PDF pages" tabIndex={0}
      data-highlighting={highlightMode && !highlightDisabled || undefined} data-markup-tool={tool}
      onPointerDownCapture={event => { if (!markup.onPointerDown(event)) startHighlight(event); }}
      onPointerMove={markup.onPointerMove} onPointerUp={event => { markup.onPointerUp(event); finishHighlight(event); }}
      onPointerCancel={markup.onPointerCancel} onLostPointerCapture={markup.onLostPointerCapture}
      onDragStart={event => { if (highlightMode) event.preventDefault(); }}>
      {error && <p className="inline-error" role="alert">{error}</p>}
      {(highlightError || markup.error) && <p className="inline-error" role="alert">{highlightError || markup.error}</p>}
      {missingPage && <p className="inline-error" role="alert">Page {requestedPage} is unavailable in this version.</p>}
      {selectedPageError && <p className="inline-error" role="alert">{selectedPageError}</p>}
      {!error && !doc && <p className="reader-loading" role="status">Loading PDF…</p>}
      {geometry && doc && !missingPage && <div className="pdf-page-list" style={{ width: geometry.width, height: geometry.height }}>
        {visible.map(number => {
          const box = geometry.pages[number - 1];
          return box && <PdfPage key={number} doc={doc} box={box} page={number === 1 ? doc.firstPage : loadedPages.get(number)}
            highlights={highlightsByPage.get(number)?.filter(item => !markup.hiddenHighlightIds.has(item.id))}
            highlightTarget={highlightTarget?.id}
            drawings={(drawingsByPage.get(number) ?? noDrawings).filter(item => !markup.hiddenDrawingIds.has(item.id))}
            drawingTarget={drawingTarget?.id} draft={markup.draft?.page === number ? markup.draft : undefined}
            onActivate={activatePage} />;
        })}
      </div>}
    </div>
  </>;
}
