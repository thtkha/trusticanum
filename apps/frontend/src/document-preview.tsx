import { useEffect, useRef, useState } from "react";
import { client, explain, type PdfDrawing, type PdfHighlight, type PreviewSection } from "./client";
import "./document-preview.css";

type RetainedAnnotations = {
  error?: string;
  data?: { highlights: PdfHighlight[]; drawings: PdfDrawing[] };
};

const markKind = {
  pen: "Pen stroke", line: "Line", arrow: "Arrow", rectangle: "Rectangle", ellipse: "Ellipse", note: "Page note",
};

function retainedPages(sections: PreviewSection[], annotations?: RetainedAnnotations, requested?: number) {
  const pages = new Map<number, { sections: PreviewSection[]; highlights: PdfHighlight[]; drawings: PdfDrawing[] }>();
  function page(number: number) {
    let entry = pages.get(number);
    if (!entry) {
      entry = { sections: [], highlights: [], drawings: [] };
      pages.set(number, entry);
    }
    return entry;
  }
  for (const section of sections) if (section.page != null) page(section.page).sections.push(section);
  for (const highlight of annotations?.data?.highlights ?? []) page(highlight.page).highlights.push(highlight);
  for (const drawing of annotations?.data?.drawings ?? []) page(drawing.page).drawings.push(drawing);
  if (requested != null) page(requested);
  return [...pages.entries()].sort(([a], [b]) => a - b);
}

export function DocumentPreview({ documentId, versionId, target, retained, pdf, annotations }: {
  documentId: string;
  versionId: string;
  target?: { sectionId?: string; line?: number; page?: number; token?: number };
  retained?: boolean;
  pdf?: boolean;
  annotations?: RetainedAnnotations;
}) {
  const [sections, setSections] = useState<PreviewSection[]>();
  const [error, setError] = useState("");
  const targetRef = useRef<HTMLElement>(null);

  useEffect(() => {
    let current = true;
    client.readPreview(documentId, versionId)
      .then(items => { if (current) setSections(items); })
      .catch(error => { if (current) setError(explain(error)); });
    return () => { current = false; };
  }, [documentId, versionId]);

  const targetSection = sections?.find(section => target?.sectionId === section.id
    || (target?.line !== undefined && section.line_start !== null
      && section.line_end !== null && target.line >= section.line_start && target.line <= section.line_end));
  const targetLine = targetSection?.line_start && target?.line !== undefined
    ? target.line - targetSection.line_start : undefined;

  const targetPage = pdf ? target?.page ?? targetSection?.page : undefined;
  useEffect(() => {
    targetRef.current?.scrollIntoView({ block: "start" });
  }, [sections, targetPage, targetSection, targetLine, target?.token]);

  if (!retained) {
    if (error) return <p className="document-notice" role="alert">{error}</p>;
    if (!sections) return <p className="document-notice" role="status">Loading preview…</p>;
    if (sections.length === 0) return <p className="document-notice">No readable text in this document.</p>;
  }
  const pages = pdf ? retainedPages(sections ?? [], annotations, targetPage ?? undefined) : [];

  return <>
    {retained && <div className="document-notice retained-original">
      <strong>Original not preserved · Read only</strong>
      <span>{pdf ? "Showing saved page text and annotations, not the original PDF." : "Showing saved text, not the original file."}</span>
    </div>}
    <div className="document-preview" tabIndex={0} role="region" aria-label={retained ? "Saved evidence preview" : "Document preview"}>
    {retained && error && <p role="alert">{error}</p>}
    {retained && !error && !sections && <p role="status">Loading saved text…</p>}
    {pdf && annotations?.error && <p role="alert">Could not read saved annotations: {annotations.error}</p>}
    {pdf && !annotations?.data && !annotations?.error && <p role="status">Loading saved annotations…</p>}
    {pdf && pages.map(([number, page]) => <section key={number}
      ref={number === targetPage ? targetRef : undefined} data-target={number === targetPage ? "true" : undefined}>
      <h2>Page {number}</h2>
      {page.sections.length ? page.sections.map(section => <p key={section.id}>{section.text}</p>)
        : sections && <p className="saved-page-notice">No page text was retained.</p>}
      {page.highlights.length > 0 && <ul className="saved-page-marks" aria-label={`Retained highlights on page ${number}`}>
        {page.highlights.map(highlight => <li key={highlight.id}>
          <blockquote><span className="highlight-swatch" style={{ backgroundColor: highlight.color }} aria-hidden="true" />{highlight.quote}</blockquote>
          {highlight.note && <p>{highlight.note}</p>}
        </li>)}
      </ul>}
      {page.drawings.length > 0 && <ul className="saved-page-marks" aria-label={`Retained drawings and notes on page ${number}`}>
        {page.drawings.map(drawing => <li key={drawing.id}>
          <strong>{markKind[drawing.kind]}</strong>
          {drawing.note ? <p>{drawing.note}</p> : <p className="saved-page-notice">Placement requires the original PDF.</p>}
        </li>)}
      </ul>}
    </section>)}
    {retained && sections && !sections.length && (!pdf || pages.length === 0)
      && <p className="saved-page-notice">No readable text was retained.</p>}
    {!pdf && sections?.map(section => {
      if (section.line_start !== null) {
        const lines = section.text.split("\n");
        const offset = section === targetSection ? targetLine : undefined;
        if (offset === undefined) return <pre key={section.id}>{section.text}</pre>;
        return <pre key={section.id}>{lines.slice(0, offset).join("\n")}{offset > 0 && "\n"}
          <mark ref={targetRef}>{lines[offset]}</mark>{offset < lines.length - 1 && "\n"}{lines.slice(offset + 1).join("\n")}</pre>;
      }

      const body = section.text.trim();
      const heading = section.heading;
      const text = heading && (body === heading || body.startsWith(`${heading}\n`))
        ? body.slice(heading.length).trimStart() : body;
      return <section key={section.id} ref={section === targetSection ? targetRef : undefined}
        data-target={section === targetSection ? "true" : undefined}>
        {heading && <h2>{heading}</h2>}
        {text && <p>{text}</p>}
      </section>;
    })}
    </div>
  </>;
}
