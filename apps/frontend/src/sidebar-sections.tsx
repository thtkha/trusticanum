import { useEffect, useRef, useState, type ReactNode } from "react";

type SectionId = "projects" | "folder" | "collections";
type SectionWeights = Record<SectionId, number>;
type Section = { id: SectionId; title: string; visible: boolean; content: ReactNode };
const initialWeights: SectionWeights = { projects: 24, folder: 44, collections: 32 };

function readWeights(key: string): SectionWeights {
  try {
    const saved = JSON.parse(localStorage.getItem(key) ?? "null");
    if (saved && Object.keys(initialWeights).every(id =>
      Number.isFinite(saved[id]) && saved[id] > 0 && saved[id] < 100)) return saved as SectionWeights;
  } catch {
    // The layout remains available when browser storage is disabled.
  }
  return initialWeights;
}

export function SidebarSections({ library, sections }: { library: string; sections: Section[] }) {
  const key = `sidebar-sections:${library}`;
  const [layout, setLayout] = useState(() => ({ key, weights: readWeights(key) }));
  const weights = layout.key === key ? layout.weights : readWeights(key);
  const elements = useRef(new Map<SectionId, HTMLElement>());
  const visible = sections.filter(section => section.visible);
  const rows = visible.map(section => `minmax(42px, ${weights[section.id]}fr)`).join(" 1px ");

  useEffect(() => {
    if (!library || layout.key !== key) return;
    try { localStorage.setItem(key, JSON.stringify(layout.weights)); } catch {}
  }, [key, layout, library]);

  function resize(above: SectionId, below: SectionId, pixels: number, original?: { height: number; total: number }) {
    const height = original?.height ?? elements.current.get(above)?.offsetHeight ?? 0;
    const total = original?.total ?? height + (elements.current.get(below)?.offsetHeight ?? 0);
    if (!total) return;
    const min = Math.min(64, total / 3);
    const portion = Math.max(min, Math.min(total - min, height + pixels)) / total;
    const combined = weights[above] + weights[below];
    setLayout({ key, weights: { ...weights, [above]: combined * portion, [below]: combined * (1 - portion) } });
  }

  return <div className="sidebar-sections" style={{ gridTemplateRows: rows }}>
    {sections.map((section, index) => {
      const next = section.visible ? sections.slice(index + 1).find(item => item.visible) : undefined;
      return <SidebarSectionSlot key={section.id} section={section} next={next}
        portion={next ? weights[section.id] / (weights[section.id] + weights[next.id]) : 0}
        setElement={element => {
          if (element) elements.current.set(section.id, element);
          else elements.current.delete(section.id);
        }}
        measure={() => {
          const height = elements.current.get(section.id)?.offsetHeight ?? 0;
          return { height, total: height + (next ? elements.current.get(next.id)?.offsetHeight ?? 0 : 0) };
        }}
        resize={(pixels, start) => { if (next) resize(section.id, next.id, pixels, start); }} />;
    })}
  </div>;
}

function SidebarSectionSlot({ section, next, portion, setElement, measure, resize }: {
  section: Section; next?: Section; portion: number; setElement: (element: HTMLElement | null) => void;
  measure: () => { height: number; total: number };
  resize: (pixels: number, start?: { height: number; total: number }) => void;
}) {
  const drag = useRef<{ y: number; height: number; total: number } | null>(null);
  return <>
    <section className="sidebar-section" data-section={section.id} aria-label={section.title}
      ref={setElement} hidden={!section.visible}>{section.content}</section>
    {next && <div className="splitter sidebar-section-splitter" role="separator" aria-orientation="horizontal"
      tabIndex={0} aria-label={`Resize ${section.title} and ${next.title}`}
      aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(portion * 100)}
      onPointerDown={event => {
        if (!event.isPrimary || event.button !== 0) return;
        event.preventDefault();
        event.currentTarget.focus({ preventScroll: true });
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { y: event.clientY, ...measure() };
      }}
      onPointerMove={event => {
        if (drag.current && event.currentTarget.hasPointerCapture(event.pointerId)) {
          resize(event.clientY - drag.current.y, drag.current);
        }
      }}
      onLostPointerCapture={() => { drag.current = null; }}
      onKeyDown={event => {
        const step = event.key === "ArrowUp" ? -16 : event.key === "ArrowDown" ? 16
          : event.key === "Home" ? -measure().total : event.key === "End" ? measure().total : undefined;
        if (step === undefined) return;
        event.preventDefault();
        resize(step);
      }} />}
  </>;
}

export function SidebarSectionHeader({ title, icon, count, children }: {
  title: string; icon: ReactNode; count?: number; children?: ReactNode;
}) {
  return <header className="sidebar-section-header">
    {icon}<h2 title={title}>{title}</h2>
    {count !== undefined && <span className="sidebar-list-count">{count}</span>}
    {children && <div className="sidebar-list-modes">{children}</div>}
  </header>;
}
