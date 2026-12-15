import { invoke } from "@tauri-apps/api/core";
import { FileClock } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import { explain } from "./client";
import type { JournalStatus, TranscriptFork } from "./history-client";

type Provider = "codex" | "claude";
interface Review {
  provider: Provider;
  file: string;
  folder: string;
  project_id: string;
  session_id: string;
  event_count: number;
  already_present: number;
  first_source_ms: number;
  last_source_ms: number;
  skipped_lines: number;
  redacted_events: number;
  new_complete_turns?: number;
  fork?: TranscriptFork;
  confirmation: string;
  publish_to: { host: string } | null;
}
interface Report { inserted: number; replayed: number; queued: number; fork?: TranscriptFork }

export function TranscriptImport({ status, busy, onBusy }: {
  status: JournalStatus;
  busy: boolean;
  onBusy: (busy: boolean) => void;
}) {
  const [provider, setProvider] = useState<Provider>("codex");
  const [projectPath, setPath] = useState("");
  const [publish, setPublish] = useState(false);
  const [review, setReview] = useState<Review>();
  const [error, setError] = useState("");
  const [report, setReport] = useState<Report>();
  const reviewHeading = useRef<HTMLHeadingElement>(null);
  const filePicker = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => { if (review) reviewHeading.current?.focus(); }, [review]);
  const folders = status.routes.filter(route => route.project_id !== null);
  const folder = projectPath || (folders.length === 1 ? folders[0].path : "");
  const eligible = !!folder && folders.some(route => route.path === folder) && !status.paused;
  const writable = status.delivery === "connected" && !status.receive_only;
  const blocked = busy || !eligible || (publish && !writable);
  async function choose() {
    if (blocked) return;
    onBusy(true);
    setError("");
    setReport(undefined);
    try {
      const proposed = await invoke<Review | null>("transcript_review", { provider, folder, publish });
      setReview(proposed ?? undefined);
    } catch (e) { setError(explain(e)); }
    finally { onBusy(false); }
  }
  async function apply(approved: Review) {
    if (blocked) return;
    onBusy(true);
    setError("");
    try {
      const { provider, file, folder, confirmation, publish_to } = approved;
      setReport(await invoke<Report>("transcript_import", { provider, file, folder, publish: !!publish_to, confirmation }));
      setPublish(false);
    } catch (e) { setError(explain(e)); }
    finally { setReview(undefined); onBusy(false); }
  }

  return <section className="activity-section" aria-labelledby="transcript-heading">
    <FileClock className="activity-section-icon" aria-hidden="true" />
    <div className="activity-section-content">
      <h2 id="transcript-heading">Import an earlier session</h2>
      <p>Review one JSONL transcript for an approved folder. Retained messages and tool results are marked as imported, with their original dates. This does not enable future recording.</p>
      {status.paused ? <p>Resume capture to import a session.</p> : !folders.length ? <p>Approve the session’s original folder first.</p> : !review ? <>
        <div className="transcript-fields">
          <label className="history-field"><span>Assistant</span>
            <select value={provider} disabled={busy} onChange={event => setProvider(event.target.value as Provider)}>
              <option value="codex">Codex</option><option value="claude">Claude Code</option>
            </select>
          </label>
          <label className="history-field"><span>Approved folder</span>
            <select value={folder} disabled={busy} onChange={event => setPath(event.target.value)}>
              <option value="">Choose a folder</option>
              {folders.map(route => <option key={route.path} value={route.path}>{route.path}</option>)}
            </select>
          </label>
        </div>
        {writable && <label className="history-check"><input type="checkbox" checked={publish} disabled={busy}
          onChange={event => setPublish(event.target.checked)} /> Also send this session to {status.workspace_id}, including any previously local entries</label>}
        <button type="button" className="button button-outline" ref={filePicker} disabled={blocked}
          onClick={() => void choose()}>Choose transcript to review…</button>
      </> : <div className="activity-review">
        <h3 ref={reviewHeading} tabIndex={-1}>Review import · {review.provider === "codex" ? "Codex" : "Claude Code"}</h3>
        <p><code>{review.file}</code> → <code>{review.folder}</code></p>
        <p>{new Date(review.first_source_ms).toLocaleString()} – {new Date(review.last_source_ms).toLocaleString()} · session <code>{review.session_id}</code></p>
        <p>{review.event_count} {review.fork ? "branch events" : "supported events"} · {review.already_present} already imported · {review.skipped_lines} skipped lines · {review.redacted_events} events with redactions.</p>
        {review.fork && <p>
          Verified {review.fork.inherited_turns} shared turns ({review.fork.inherited_events} events) in the imported parent session <code>{review.fork.parent_session_id}</code>.
          Those events stay in the parent and won’t be imported or queued again. Last inherited citation: <code>{review.fork.last_inherited_evidence}</code>.
        </p>}
        {!!review.new_complete_turns && <p>This review also verifies {review.new_complete_turns} complete turns for future local fork imports.</p>}
        <p>Plain text may contain secrets. {review.publish_to
          ? <>{review.fork ? "The branch's own entries" : "This session's entries"}, including previously local entries, will be queued for <strong>{review.publish_to.host}</strong>.</>
          : "New entries will stay on this device."} Dates describe available evidence, not continuous coverage.</p>
        <div className="activity-buttons">
          <button type="button" className="button button-primary" disabled={blocked || !review.publish_to && !review.new_complete_turns && review.event_count === review.already_present}
            onClick={() => void apply(review)}>{review.publish_to ? "Import and send" : "Import on this device"}</button>
          <button type="button" className="button button-outline" disabled={busy} onClick={() => {
            setReview(undefined);
            requestAnimationFrame(() => filePicker.current?.focus());
          }}>Cancel</button>
        </div>
      </div>}
      {error && <p role="alert" className="activity-warning">{error}</p>}
      {report && <p role="status">Imported {report.inserted} events · {report.replayed} already present · {report.queued} queued for upload.{report.fork && ` ${report.fork.inherited_events} inherited events remain in the parent session.`} Open History to read them.</p>}
    </div>
  </section>;
}
