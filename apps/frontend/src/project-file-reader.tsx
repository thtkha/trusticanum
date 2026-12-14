import { useEffect, useMemo, useState, type CSSProperties, type ReactNode } from "react";
import { client, explain, type ProjectFilePreview } from "./client";
import "./project-file-reader.css";

function renderSource({ text, highlights }: ProjectFilePreview): ReactNode {
  if (!highlights?.length) return text;
  const fragments: ReactNode[] = [];
  let position = 0;
  for (const { start, end, light, dark } of highlights) {
    if (start < position || end <= start || end > text.length) return text;
    if (start > position) fragments.push(text.slice(position, start));
    fragments.push(<span key={start} className="project-file-token"
      style={{ "--token-light": light, "--token-dark": dark } as CSSProperties}>{text.slice(start, end)}</span>);
    position = end;
  }
  if (position < text.length) fragments.push(text.slice(position));
  return fragments;
}

export function ProjectFileReader({ projectId, folder, path }: { projectId: string; folder: string; path: string }) {
  const [loaded, setLoaded] = useState<{ projectId: string; folder: string; path: string; preview?: ProjectFilePreview; error?: string }>();
  const result = loaded?.projectId === projectId && loaded.folder === folder && loaded.path === path ? loaded : undefined;
  const preview = result?.preview;
  const content = useMemo(() => preview && renderSource(preview), [preview]);

  useEffect(() => {
    let active = true;
    client.readProjectFile(projectId, path, folder).then(preview => {
      if (active) setLoaded({ projectId, folder, path, preview });
    }).catch(error => {
      if (active) setLoaded({ projectId, folder, path, error: explain(error) });
    });
    return () => { active = false; };
  }, [projectId, folder, path]);

  return <article className="document-pane project-file-reader">
    <header className="document-heading">
      <p className="doc-type">Read only</p>
      <h1>{path}</h1>
    </header>
    {!result && <p className="reader-loading" role="status">Loading file…</p>}
    {result?.error && <p className="inline-error" role="alert">{result.error}</p>}
    {result?.preview && <>
      {result.preview.truncated && <p className="project-file-preview-limit" role="status">Preview limited to the first 512 KiB.</p>}
      {result.preview.text ? <pre className="project-file-text" role="region" tabIndex={0} aria-label="File contents">{content}</pre>
        : <p className="reader-loading">This file is empty.</p>}
    </>}
  </article>;
}
