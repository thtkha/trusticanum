import { FilePlus2, Pencil, Trash2 } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import type { PdfDrawing, PdfDrawingKind, PdfHighlight } from "./client";
import "./document-preview.css";

export function AnnotationPanel({ highlights, error, disabled, onJump, onEditNote, onRemove, onSendToNote }: {
  highlights: PdfHighlight[] | undefined;
  error?: string;
  disabled: boolean;
  onJump: (highlight: PdfHighlight) => void;
  onEditNote: (highlight: PdfHighlight) => void;
  onRemove: (highlight: PdfHighlight) => void;
  onSendToNote?: (highlight: PdfHighlight) => void;
}) {
  return <section className="backlinks annotation-panel" aria-label="Highlights">
    <h4>Highlights</h4>
    {error ? <p role="alert">{error}</p> : !highlights ? <p role="status">Loading highlights…</p>
      : !highlights.length ? <p>Turn on the highlighter, then drag across PDF text.</p>
      : <>
        {!onSendToNote && <p>Open an editable Markdown note beside this PDF to send highlights.</p>}
        <ul>{highlights.map(highlight => <li key={highlight.id}>
          <div className="highlight-content">
            <button type="button" className="reference-link" onClick={() => onJump(highlight)}>
              <span className="highlight-swatch" style={{ backgroundColor: highlight.color }} aria-hidden="true" />
              <span>
                <small>Page {highlight.page}</small>
                <span className="highlight-quote">{highlight.quote}</span>
                {highlight.note && <span className="highlight-note">{highlight.note}</span>}
              </span>
            </button>
            <button type="button" className="reference-link send-highlight" disabled={disabled || !onSendToNote}
              onClick={() => onSendToNote?.(highlight)}><FilePlus2 aria-hidden="true" />Send to note</button>
          </div>
          <div className="annotation-actions">
            <button type="button" className="icon-btn" disabled={disabled}
              aria-label={`Edit highlight note on page ${highlight.page}`} title="Edit highlight note"
              onClick={() => onEditNote(highlight)}><Pencil aria-hidden="true" /></button>
            <button type="button" className="icon-btn" disabled={disabled}
              aria-label={`Remove highlight on page ${highlight.page}`} title="Remove highlight"
              onClick={() => onRemove(highlight)}><Trash2 aria-hidden="true" /></button>
          </div>
        </li>)}</ul>
      </>}
  </section>;
}

const drawingLabels: Record<PdfDrawingKind, string> = {
  pen: "Pen stroke",
  line: "Line",
  arrow: "Arrow",
  rectangle: "Rectangle",
  ellipse: "Ellipse",
  note: "Page note",
};

export function DrawingPanel({ drawings, disabled, onJump, onRemove }: {
  drawings: PdfDrawing[] | undefined;
  disabled: boolean;
  onJump: (drawing: PdfDrawing) => void;
  onRemove: (drawing: PdfDrawing) => void;
}) {
  if (!drawings?.length) return null;
  return <section className="backlinks annotation-panel" aria-label="Drawings and notes">
    <h4>Drawings and notes</h4>
    <ul>{drawings.map(drawing => <li key={drawing.id}>
      <button type="button" className="reference-link" onClick={() => onJump(drawing)}>
        <span className="highlight-swatch" style={{ backgroundColor: drawing.color }} aria-hidden="true" />
        <span>
          <small>Page {drawing.page}</small>
          <span className="highlight-quote">{drawingLabels[drawing.kind]}</span>
          {drawing.note && <span className="highlight-note">{drawing.note}</span>}
        </span>
      </button>
      <div className="annotation-actions">
        <button type="button" className="icon-btn" disabled={disabled}
          aria-label={`Remove ${drawingLabels[drawing.kind].toLowerCase()} on page ${drawing.page}`}
          title={`Remove ${drawingLabels[drawing.kind].toLowerCase()}`}
          onClick={() => onRemove(drawing)}><Trash2 aria-hidden="true" /></button>
      </div>
    </li>)}</ul>
  </section>;
}

export function PdfNoteDialog({ title, highlight, busy, error, onCancel, onSave }: {
  title: string;
  highlight?: PdfHighlight;
  busy: boolean;
  error: string;
  onCancel: () => void;
  onSave: (note: string | null) => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const inputId = useId();
  const [note, setNote] = useState(highlight?.note ?? "");
  useEffect(() => { ref.current?.showModal(); }, []);

  return <dialog ref={ref} className="entry-dialog highlight-dialog" aria-labelledby={titleId}
    onCancel={event => { event.preventDefault(); if (!busy) onCancel(); }}>
    <form onSubmit={event => {
      event.preventDefault();
      if (!busy && (highlight || note.trim())) onSave(note.trim() || null);
    }}>
      <h2 id={titleId}>{title}</h2>
      {highlight && <blockquote>{highlight.quote}</blockquote>}
      <label htmlFor={inputId}>{highlight ? "Note (optional)" : "Note"}</label>
      <textarea id={inputId} value={note} onChange={event => setNote(event.target.value)}
        autoFocus disabled={busy} maxLength={4000} rows={3} />
      {error && <p className="inline-error" role="alert">{error}</p>}
      <div className="dialog-actions">
        <button type="button" className="button button-outline" disabled={busy} onClick={onCancel}>Cancel</button>
        <button type="submit" className="button button-primary" disabled={busy || (!highlight && !note.trim())}>
          {busy ? "Saving…" : "Save note"}
        </button>
      </div>
    </form>
  </dialog>;
}
