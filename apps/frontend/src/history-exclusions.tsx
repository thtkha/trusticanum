import { FolderMinus, ShieldOff } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { explain } from "./client";
import { historyClient, type ExclusionAction, type ExclusionReview, type JournalStatus } from "./history-client";

type Review = { kind: "add"; folder: ExclusionReview }
  | { kind: "remove"; path: string; deviceId: string };

export function HistoryExclusions({ status, busy, perform, onBusy, projectName }: {
  status: JournalStatus;
  busy: boolean;
  perform: (action: ExclusionAction) => Promise<boolean>;
  onBusy: (busy: boolean) => void;
  projectName: (id: string) => string;
}) {
  const [review, setReview] = useState<Review>();
  const [error, setError] = useState("");
  const choosing = useRef(false);
  const confirmation = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const origin = useRef<HTMLButtonElement | null>(null);
  useEffect(() => {
    if (review) confirmation.current?.focus();
  }, [review]);
  const excluded = status.routes.filter(route => route.project_id === null);
  const hasProject = status.routes.some(route => route.project_id !== null);
  const targetCurrent = review?.kind === "remove"
    ? review.deviceId === status.device_id && excluded.some(route => route.path === review.path)
    : review?.kind === "add" && review.folder.device_id === status.device_id && status.routes.some(route =>
      route.project_id === review.folder.project_id && route.path === review.folder.project_folder);

  async function choose() {
    if (busy || choosing.current) return;
    choosing.current = true;
    onBusy(true);
    setError("");
    try {
      const folder = await historyClient.previewExclusion();
      if (folder) setReview({ kind: "add", folder });
    } catch (problem) {
      setError(explain(problem));
    } finally {
      choosing.current = false;
      onBusy(false);
    }
  }

  function closeReview() {
    const active = document.activeElement;
    setReview(undefined);
    requestAnimationFrame(() => {
      if (document.activeElement !== active && document.activeElement !== document.body) return;
      const button = origin.current?.isConnected ? origin.current : addButton.current;
      (button && !button.disabled ? button : heading.current)?.focus();
    });
  }

  return <section className="activity-section" aria-labelledby="history-exclusions-heading">
    <FolderMinus className="activity-section-icon" aria-hidden="true" />
    <div className="activity-section-content">
      <h2 id="history-exclusions-heading" tabIndex={-1} ref={heading}>Excluded folders</h2>
      <p>Block future recording in selected subfolders on this device. Existing evidence and queued uploads are unchanged.</p>
      {excluded.length > 0 && <ul className="activity-projects" aria-label="Excluded folders on this device">
        {excluded.map(route => <li key={route.path}>
          <span className="activity-project-label"><code>{route.path}</code></span>
          <button type="button" className="button button-outline" disabled={busy || !!review}
            aria-label={`Remove exclusion for ${route.path}`}
            onClick={event => {
              origin.current = event.currentTarget;
              setError("");
              setReview({ kind: "remove", path: route.path, deviceId: status.device_id });
            }}>Remove exclusion…</button>
        </li>)}
      </ul>}
      {!hasProject && <p>Approve a project for recording before adding a new exclusion.</p>}
      {!review && <button type="button" className="button button-outline" ref={addButton} disabled={busy || !hasProject}
        onClick={event => { origin.current = event.currentTarget; void choose(); }}><FolderMinus aria-hidden="true" /> Exclude a subfolder…</button>}
      {error && <p className="history-inline-error" role="alert">{error}</p>}
      {review && <div className="activity-review history-file-review" role="group" ref={confirmation} tabIndex={-1}
        aria-label={review.kind === "add" ? "Review folder exclusion" : "Review removal of folder exclusion"}>
        <p><code>{review.kind === "add" ? review.folder.path : review.path}</code></p>
        {review.kind === "add" ? <p>Block recording here and below in <strong>{projectName(review.folder.project_id)}</strong>?</p>
          : <p>Future recording may resume here if the parent project is approved and recording is enabled. Other exclusions stay in place.</p>}
        {!targetCurrent && <p role="alert">The device or folder permission changed. Cancel and review it again.</p>}
        <div className="activity-buttons">
          <button type="button" className="button button-primary" disabled={busy || !targetCurrent}
            onClick={() => void perform(review.kind === "add" ? { action: "exclude_folder", review: review.folder }
              : { action: "remove_exclusion", path: review.path, deviceId: review.deviceId })
              .then(ok => { if (ok) closeReview(); })}>
            {review.kind === "add" ? <><ShieldOff aria-hidden="true" /> Exclude folder</> : "Remove this exclusion"}
          </button>
          <button type="button" className="button button-outline" disabled={busy} onClick={closeReview}>Cancel</button>
        </div>
      </div>}
    </div>
  </section>;
}
