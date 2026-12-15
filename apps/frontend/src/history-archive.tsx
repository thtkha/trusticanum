import { Archive, Download, FileCheck2, Upload } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { explain } from "./client";
import { historyClient, type ArchiveReview, type JournalStatus } from "./history-client";

const eventsLabel = (events: number) => `${events.toLocaleString()} ${events === 1 ? "event" : "events"}`;

export function HistoryArchive({ status, busy, onBusy, onImported, projectName }: {
  status: JournalStatus;
  busy: boolean;
  onBusy: (busy: boolean) => void;
  onImported: () => void;
  projectName: (id: string) => string;
}) {
  const [project, setProject] = useState("");
  const [review, setReview] = useState<ArchiveReview>();
  const [trusted, setTrusted] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const operation = useRef(false);
  const ticket = useRef<number | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const verify = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (review) heading.current?.focus();
  }, [review]);
  useEffect(() => () => {
    if (ticket.current != null) void historyClient.cancelArchiveReview(ticket.current).catch(() => undefined);
  }, []);

  function clearReview() {
    if (ticket.current != null) void historyClient.cancelArchiveReview(ticket.current).catch(() => undefined);
    ticket.current = null;
    setReview(undefined);
    setTrusted(false);
  }

  async function perform(task: () => Promise<void>, progress: string) {
    if (busy || operation.current) return;
    operation.current = true;
    setError("");
    setMessage(progress);
    onBusy(true);
    try {
      await task();
    } catch (problem) {
      setMessage("");
      setError(explain(problem));
    } finally {
      operation.current = false;
      onBusy(false);
    }
  }

  const restoreNew = review?.restore_new && status.workspace_pending;
  const importReady = review?.target_workspace === status.workspace_id
    && (review.workspace_id === status.workspace_id || restoreNew);

  return <section className="activity-section" aria-labelledby="history-archive-heading">
    <Archive className="activity-section-icon" aria-hidden="true" />
    <div className="activity-section-content">
      <h2 id="history-archive-heading" tabIndex={-1}>History archive</h2>
      <p>Save a portable copy of activity on this device. Archives contain retained evidence in plain text, which may include sensitive text. Keep them private and outside project folders. Documents, device grants and recording settings aren’t included.</p>
      {!review && <div className="activity-connect-fields history-archive-actions">
        <label className="history-field"><span>Export scope</span>
          <select value={project} disabled={busy} onChange={event => setProject(event.target.value)}>
            <option value="">All history on this device</option>
            {status.projects.map(id => <option value={id} key={id}>{projectName(id)}</option>)}
          </select>
        </label>
        <button type="button" className="button button-outline" disabled={busy} onClick={() => void perform(async () => {
          const archive = await historyClient.exportArchive(status.device_id, status.workspace_id, project || undefined);
          setMessage(archive ? `Saved ${eventsLabel(archive.events)} to ${archive.path}` : "");
        }, "Choosing a destination and exporting…")}>
          <Download aria-hidden="true" /> Export archive…
        </button>
        <button type="button" ref={verify} className="button button-outline" disabled={busy} onClick={() => void perform(async () => {
          const inspected = await historyClient.verifyArchive();
          setMessage("");
          if (inspected) {
            ticket.current = inspected.selection;
            setReview(inspected);
          }
        }, "Choosing a file and verifying its checksum…")}>
          <FileCheck2 aria-hidden="true" /> Verify or import…
        </button>
      </div>}
      {review && <div className="activity-review history-file-review" role="group" aria-labelledby="history-archive-review">
        <h3 id="history-archive-review" ref={heading} tabIndex={-1}>Checksum verified</h3>
        <p><code>{review.path}</code></p>
        <p><strong>{review.workspace_id}</strong> · {review.project_id ? `Project ${review.project_id}` : "All projects"}
          {" · "}{eventsLabel(review.events)} · SHA-256 <code title={review.sha256}>{review.sha256.slice(0, 12)}…</code></p>
        <p>A valid checksum does not identify who made this archive. Only import an archive from a source you trust.</p>
        {!importReady ? <p role="status">This copy belongs to a different workspace. This device is set up for <strong>{status.workspace_id}</strong>. You can verify it here, but you can’t import it into this History.</p>
          : <>
            {restoreNew
              ? <p>This unused local History will take the name <strong>{review.workspace_id}</strong>. Restoring does not pair this device, approve folders or upload the archive.</p>
              : <p>Import adds activity to this device’s History without replacing existing events or uploading imported activity. Identical events are skipped. Conflicts prevent the entire import.</p>}
            {status.paused && <p className="activity-warning">Capture is paused. Resume it in Project recording before importing.</p>}
            <label className="history-check"><input type="checkbox" checked={trusted} disabled={busy}
              onChange={event => setTrusted(event.target.checked)} /> I trust the source of this copy.</label>
          </>}
        <div className="activity-buttons">
          {importReady && <button type="button" className="button button-primary" disabled={busy || status.paused || !trusted}
            onClick={() => void perform(async () => {
              // The native review can only be used once. Any failure needs
              // a fresh selection and verification.
              try {
                const result = await historyClient.importArchive(review.selection, review.sha256);
                setMessage(`Imported ${eventsLabel(result.inserted)}. Already on this device: ${result.replayed.toLocaleString()}.`);
                onImported();
              } finally {
                clearReview();
              }
            }, "Rechecking and importing activity…")}><Upload aria-hidden="true" />
            {restoreNew ? "Restore into new History" : "Import into this History"}</button>}
          <button type="button" className="button button-outline" disabled={busy}
            onClick={() => {
              clearReview();
              setMessage("");
              requestAnimationFrame(() => verify.current?.focus());
            }}>{importReady ? "Cancel" : "Done"}</button>
        </div>
      </div>}
      {message && <p role="status">{message}</p>}
      {error && <p className="history-inline-error" role="alert">{error}</p>}
    </div>
  </section>;
}
