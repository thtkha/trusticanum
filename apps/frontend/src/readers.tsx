import { CodeXml, Columns2, Eye, Link2, Save } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { client, explain, type Document } from "./client";
import { findPdfCitations, MarkdownPreview, type PdfCitation } from "./markdown-preview";
import type { MarkdownView } from "./session";
import "./note-editor.css";

export { PdfReader } from "./pdf-reader";
export type { PdfCitation } from "./markdown-preview";

const markdownViews = [
  { view: "source", label: "Source", icon: CodeXml },
  { view: "preview", label: "Preview", icon: Eye },
  { view: "split", label: "Side by side", icon: Columns2 },
] as const;

export function NoteEditor({ doc, versionId, line, draft, saving, onDraft, onSave, onCitation, citationLabel,
  view, onViewChange, outlineTarget }: {
  outlineTarget: HTMLDivElement | null;
  doc: Document; versionId: string; line?: number; draft?: string; saving: boolean;
  onDraft: (content: string | undefined) => void; onSave: (content: string) => void;
  onCitation: (citation: PdfCitation) => void;
  citationLabel: (citation: PdfCitation) => string;
  view?: MarkdownView;
  onViewChange?: (view: MarkdownView) => void;
}) {
  const [loaded, setLoaded] = useState<{ key: string; text?: string; error?: string }>();
  const [localView, setLocalView] = useState<MarkdownView>(doc.managed ? "source" : "preview");
  const [removing, setRemoving] = useState(false);
  const [removeError, setRemoveError] = useState<{ key: string; message: string }>();
  const mode = view ?? localView;
  const showingSource = mode !== "preview";
  const showingPreview = mode !== "source";
  const textarea = useRef<HTMLTextAreaElement>(null);
  const sourcePosition = useRef<{ start: number; end: number; scrollTop: number; scrollLeft: number }>(undefined);
  const positionedSource = useRef<string>(undefined);
  const currentDraft = useRef<{ key: string; content: string }>(undefined);
  const editable = doc.kind === "markdown" && doc.managed && versionId === doc.version_id;
  const noteKey = `${doc.id}:${versionId}`;
  const base = loaded?.key === noteKey ? loaded.text : undefined;
  const error = loaded?.key === noteKey ? loaded.error : undefined;
  const value = editable ? draft ?? base : base;

  useLayoutEffect(() => {
    currentDraft.current = value === undefined ? undefined : { key: noteKey, content: value };
    return () => { currentDraft.current = undefined; };
  }, [noteKey, value]);

  useEffect(() => {
    let active = true;
    client.getNote(doc.id, versionId).then(text => { if (active) setLoaded({ key: noteKey, text }); })
      .catch(error => { if (active) setLoaded({ key: noteKey, error: explain(error) }); });
    return () => { active = false; };
  }, [doc.id, versionId, noteKey]);

  useEffect(() => {
    if (!showingSource || line === undefined || base === undefined || !textarea.current || draft !== undefined) return;
    const positionKey = `${noteKey}:${line}`;
    if (positionedSource.current === positionKey) return;
    positionedSource.current = positionKey;
    const surface = textarea.current;
    const lines = base.split("\n");
    const start = lines.slice(0, line - 1).reduce((offset, text) => offset + text.length + 1, 0);
    surface.focus();
    surface.setSelectionRange(start, start + (lines[line - 1]?.length ?? 0));
    const lineHeight = parseFloat(getComputedStyle(surface).lineHeight);
    surface.scrollTop = Math.max(0, (line - 3) * lineHeight);
  }, [line, base, draft, showingSource, noteKey]);

  useLayoutEffect(() => {
    const surface = textarea.current;
    const position = sourcePosition.current;
    if (showingSource && surface && position) {
      surface.setSelectionRange(position.start, position.end);
      surface.scrollTop = position.scrollTop;
      surface.scrollLeft = position.scrollLeft;
    }
  }, [showingSource]);

  function chooseView(next: MarkdownView) {
    if (next === mode) return;
    const surface = textarea.current;
    if (next === "preview" && surface) {
      sourcePosition.current = {
        start: surface.selectionStart, end: surface.selectionEnd,
        scrollTop: surface.scrollTop, scrollLeft: surface.scrollLeft,
      };
    }
    setLocalView(next);
    onViewChange?.(next);
  }

  function changeContent(content: string) {
    currentDraft.current = { key: noteKey, content };
    setRemoveError(undefined);
    onDraft(content === base ? undefined : content);
  }

  function replaceRenderedText(start: number, end: number, replacement: string) {
    const current = currentDraft.current;
    if (current?.key === noteKey && current.content === value) {
      // The next input or composition event must see updated source offsets.
      flushSync(() => changeContent(current.content.slice(0, start) + replacement + current.content.slice(end)));
    }
  }

  async function removeCitation(start: number) {
    const snapshot = currentDraft.current;
    if (snapshot?.key !== noteKey || snapshot.content !== value || removing) return;
    setRemoving(true);
    setRemoveError(undefined);
    try {
      const citationStart = new TextEncoder().encode(snapshot.content.slice(0, start)).length;
      const updated = await client.composeRemoveCitation(snapshot.content, citationStart);
      if (currentDraft.current?.key !== noteKey) return;
      if (currentDraft.current.content !== snapshot.content) throw new Error("The draft changed. Select the citation again.");
      changeContent(updated);
    } catch (error) {
      if (currentDraft.current?.key === noteKey) setRemoveError({ key: noteKey, message: explain(error) });
    } finally {
      setRemoving(false);
    }
  }

  const citations = findPdfCitations(value ?? "");
  return <div className="note-editor" onKeyDown={event => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") {
      event.preventDefault();
      if (editable && draft !== undefined && !saving) onSave(draft);
    }
  }}>
    <div className="reader-tools editor-tools">
      <div className="note-location">
        <h1 title={doc.title}>{doc.title}</h1>
        <span data-dirty={editable && draft !== undefined}>{editable
          ? draft !== undefined ? "Unsaved changes" : "Markdown"
          : versionId !== doc.version_id ? "Earlier version · Read only" : "Read only"}</span>
      </div>
      <div className="note-view-actions">
        <div className="markdown-view-options" role="group" aria-label="Markdown view">
          {markdownViews.map(({ view: choice, label, icon: Icon }) => <button key={choice} type="button" className="icon-btn"
            aria-label={label} title={label} aria-pressed={choice === mode} disabled={value === undefined}
            onClick={() => chooseView(choice)}><Icon aria-hidden /></button>)}
        </div>
        {editable && <button type="button" className={draft === undefined ? "button button-outline" : "button button-primary"}
          title="Save note (Ctrl+S)" aria-keyshortcuts="Control+s Meta+s" disabled={saving || draft === undefined}
          onClick={() => onSave(draft!)}>
          <Save /> {saving ? "Saving…" : "Save"}
        </button>}
      </div>
    </div>
    {error ? <p role="alert" className="inline-error">{error}</p> : null}
    {removeError?.key === noteKey && <p role="alert" className="inline-error">{removeError.message}</p>}
    {!error && value === undefined ? <p className="reader-loading" role="status">Loading document…</p> : null}
    {value !== undefined && <div className={`note-surfaces${mode === "split" ? " note-surfaces-split" : ""}`}>
      <textarea ref={textarea} className="note-input" aria-label={editable ? "Markdown editor" : "Document content"}
        hidden={!showingSource} value={value} readOnly={!editable || saving} spellCheck={false}
        onChange={event => changeContent(event.target.value)} />
      {showingPreview && <MarkdownPreview text={value} line={line} outlineTarget={outlineTarget} onCitation={onCitation}
        onReplace={mode === "preview" && editable && !saving ? replaceRenderedText : undefined}
        onRemoveCitation={mode === "preview" && editable && !saving && !removing
          ? start => { void removeCitation(start); } : undefined} />}
    </div>}
    {citations.size > 0 && <section className="note-citations" aria-label="Citations">
      <h2>Citations</h2>
      {[...citations].map(([key, citation]) => <button key={key} type="button"
        className="reference-link" onClick={() => onCitation(citation)}><Link2 /> {citationLabel(citation)}</button>)}
    </section>}
  </div>;
}
