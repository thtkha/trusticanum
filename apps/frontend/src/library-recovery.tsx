import { Archive, FileCheck2, HardDrive, RefreshCw, ShieldCheck } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { explain } from "./client";
import type { JournalStatus } from "./history-client";
import {
  recoveryClient, type Policy, type Preview, type Protection, type RecoveryOverview, type SavedLibrary, type Snapshot, type SnapshotFile, type VersionPreview,
} from "./recovery-client";
import "./library-recovery.css";

export type LibraryRecoveryContext = {
  path: string;
  switchBlocked?: string;
  openLibrary: (id: string, expectedPath: string) => Promise<void>;
};

const dateLabels = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const digestLabel = (digest: string) => digest.slice(0, 12) + "…";
const plural = (count: number, noun: string) => count === 1 ? noun : noun + "s";

function DateLabel({ value }: { value: number }) {
  const date = new Date(value);
  return Number.isFinite(date.getTime()) ? <time dateTime={date.toISOString()}>{dateLabels.format(date)}</time> : <>Unknown time</>;
}

function sizeLabel(bytes: number) {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toLocaleString(undefined, { maximumFractionDigits: 1 })} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 })} KiB`;
  return `${bytes.toLocaleString()} bytes`;
}

function restorePoint(protection: Protection | undefined | null) {
  const point = protection?.backup;
  return point?.server_id === protection?.server_id && point?.workspace_id === protection?.workspace_id ? point : undefined;
}

export function BackupInformation({ protection, knownAt, compact = false }: {
  protection?: Protection | null;
  knownAt?: number | null;
  compact?: boolean;
}) {
  if (!protection) return <p className="backup-state">Backup status not checked.</p>;
  const point = restorePoint(protection);
  const gap = Math.max(0, protection.events - (point?.events ?? 0));
  const newerLibrary = protection.library_sequence > (point?.library_sequence ?? 0);
  const problem = protection.backup_problem;
  const timing = knownAt != null && <>Last checked <DateLabel value={knownAt} />.</>;
  return <div className="backup-state">
    <p>{point
      ? <>Backup restore point: <strong><DateLabel value={point.created_at_ms} /></strong>.</>
      : <strong>No verified backup restore point reported.</strong>}
      {gap > 0
        ? <> {gap.toLocaleString()} confirmed {gap === 1 ? "event is" : "events are"} not covered.</>
        : protection.events > 0 && " All confirmed events are covered."}
      {newerLibrary && " The latest library snapshot is not covered."}
      {compact && timing && <> {timing}</>}</p>
    {!compact && <p>{timing} Confirmed by the workspace is not the same as included in an independent backup.</p>}
    {problem && <p className="backup-problem">
      <strong>Last failed backup attempt: <DateLabel value={problem.attempted_at_ms} />.</strong>
      {" "}{problem.message}{point && " The verified restore point above remains the last known backup."}
    </p>}
  </div>;
}

const versionLabels: Record<VersionPreview["status"], string> = {
  original_preserved: "Original preserved", reference_only: "Reference only",
  original_unavailable: "Original unavailable", metadata_only: "Metadata only",
};

function DocumentInventory({ preview, policy, onOriginalChange, disabled }: {
  preview: Preview;
  policy?: Policy;
  onOriginalChange?: (id: string, approved: boolean) => void;
  disabled?: boolean;
}) {
  const docs = new Map<string, VersionPreview[]>();
  for (const version of preview.versions_detail) {
    const list = docs.get(version.document_id);
    if (list) list.push(version);
    else docs.set(version.document_id, [version]);
  }
  const checked = new Set(policy?.originals);
  return <div className="library-inventory">
    <ul className="library-inventory-totals" aria-label="Snapshot inventory totals">
      <li><strong>{preview.documents.toLocaleString()}</strong> {plural(preview.documents, "document")}</li>
      <li><strong>{preview.versions.toLocaleString()}</strong> {plural(preview.versions, "version")}</li>
      <li><strong>{preview.projects.toLocaleString()}</strong> {plural(preview.projects, "project")}</li>
      <li><strong>{preview.records.toLocaleString()}</strong> {plural(preview.records, "project record")}</li>
      <li><strong>{preview.originals_preserved.toLocaleString()}</strong> {plural(preview.originals_preserved, "original")} preserved</li>
      <li><strong>{preview.reference_only.toLocaleString()}</strong> reference only</li>
      <li><strong>{preview.originals_unavailable.toLocaleString()}</strong> {plural(preview.originals_unavailable, "original")} unavailable</li>
    </ul>
    {preview.originals_unavailable > 0 && <p className="recovery-warning">Unavailable versions will not open as originals on a replacement device.</p>}
    {docs.size > 0 && <details className="activity-disclosure library-document-list" open={onOriginalChange ? true : undefined}>
      <summary>Document versions and original files</summary>
      <ul className="library-inventory-list">
        {[...docs].map(([id, versions]) => {
          const first = versions[0];
          const paths = preview.linked_paths?.[id];
          const linkEligible = preview.linked_paths ? !!paths?.length : versions.some(version => !version.managed && version.format !== null);
          const hasManaged = versions.some(version => version.managed);
          return <li key={id}>
            <div className="library-version-heading">
              <span><strong>{first.title}</strong>{paths?.length
                ? paths.map(path => <small key={path}>{path}</small>) : <small>{first.source}</small>}</span>
              {onOriginalChange && linkEligible ? <label className="history-check">
                <input type="checkbox" checked={checked.has(id)} disabled={disabled}
                  aria-label={`Include linked originals for ${first.title}`}
                  onChange={event => onOriginalChange(id, event.target.checked)} />
                Include linked originals
              </label> : hasManaged ? <small>Managed originals included when available</small> : null}
            </div>
            <ul className="library-versions">
              {versions.map(version => <li key={version.version_id}>
                <code title={version.version_id}>{digestLabel(version.version_id)}</code>
                <span data-version-state={version.status}>{versionLabels[version.status]}</span>
                {version.bytes != null && <small>{sizeLabel(version.bytes)}</small>}
              </li>)}
            </ul>
          </li>;
        })}
      </ul>
    </details>}
    {preview.git_detail.length > 0 && <details className="activity-disclosure">
      <summary>Git evidence ({preview.git_excerpts_preserved.toLocaleString()} {plural(preview.git_excerpts_preserved, "excerpt")} preserved · {preview.git_excerpts_unavailable.toLocaleString()} unavailable)</summary>
      <ul className="library-inventory-list">
        {preview.git_detail.map(item => <li key={item.reference}>
          <strong>{preview.project_titles[item.project_id] ?? item.project_id} · {item.subject}</strong>
          <small><code title={item.revision}>{digestLabel(item.revision)}</code>
            {item.path && <> · <code>{item.path}{item.line_start != null ? `:${item.line_start}${item.line_end ? `–${item.line_end}` : ""}` : ""}</code></>}
          </small>
          <span>{item.status === "excerpt_preserved" ? "Excerpt preserved" : item.status === "excerpt_unavailable" ? "Excerpt unavailable" : "Reference only"}</span>
        </li>)}
      </ul>
    </details>}
    {preview.content_sha256 && <p className="library-digest" title={preview.content_sha256}>Snapshot digest: <code>{digestLabel(preview.content_sha256)}</code></p>}
  </div>;
}

type ReviewedSnapshot = { hash: string; policy: Policy; base: string | null; serverId: string };
type RemoteInventory = { value: RecoveryOverview; checkedAt: number };
type RestoredCopy = { library: SavedLibrary; preview: Preview };

export function LibraryRecovery({ status, library, busy: outsideBusy, onBusy }: {
  status: JournalStatus;
  library: LibraryRecoveryContext;
  busy: boolean;
  onBusy: (busy: boolean) => void;
}) {
  const connected = status.delivery === "connected" && status.remote_host?.startsWith("https://");
  const serverId = connected ? status.server_id : null;
  const canPublish = Boolean(serverId) && status.receive_only !== true;
  const [inventory, setInventory] = useState<RemoteInventory>();
  const [refreshRequired, setRefreshRequired] = useState(false);
  const [libs, setLibs] = useState<SavedLibrary[]>();
  const [localError, setLocalError] = useState("");
  const [localRevision, setLocalRevision] = useState(0);
  const [policy, setPolicy] = useState<Policy>({ originals: [], git_excerpts: false });
  const [preview, setPreview] = useState<Preview>();
  const [previewPolicy, setPreviewPolicy] = useState<Policy>();
  const [reviewed, setReviewed] = useState<ReviewedSnapshot>();
  const [restored, setRestored] = useState<RestoredCopy>();
  const [verifiedLocal, setVerifiedLocal] = useState<SnapshotFile>();
  const [openReview, setOpenReview] = useState<SavedLibrary>();
  const [task, setTask] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const mounted = useRef(true);
  const working = useRef(false);
  const switchHeading = useRef<HTMLHeadingElement>(null);
  const localHeading = useRef<HTMLHeadingElement>(null);
  const fileReview = useRef<string | null>(null);
  const busy = outsideBusy || Boolean(task);

  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      onBusy(false);
      if (fileReview.current) void recoveryClient.cancelLocal(fileReview.current).catch(() => undefined);
    };
  }, []);

  useEffect(() => {
    let active = true;
    void recoveryClient.libraries().then(value => {
      if (active) { setLibs(value); setLocalError(""); }
    }, reason => {
      if (active) setLocalError(explain(reason));
    });
    return () => { active = false; };
  }, [library.path, localRevision]);

  useEffect(() => {
    if (openReview) switchHeading.current?.focus();
  }, [openReview]);

  useEffect(() => {
    if (verifiedLocal) localHeading.current?.focus();
  }, [verifiedLocal]);

  async function perform<T>(label: string, operation: () => Promise<T>, accept: (result: T) => void, reject?: () => void) {
    if (working.current || outsideBusy) return;
    working.current = true;
    onBusy(true);
    setTask(label);
    setError("");
    setNotice("");
    try {
      const value = await operation();
      if (mounted.current) accept(value);
    } catch (reason) {
      if (mounted.current) { setError(explain(reason)); reject?.(); }
    } finally {
      working.current = false;
      if (mounted.current) { setTask(""); onBusy(false); }
    }
  }

  function loadSnapshots() {
    if (!serverId) return;
    void perform("Checking backup and snapshots…", async () => {
      const value = await recoveryClient.overview(serverId);
      if (value.protection.server_id !== serverId || value.protection.workspace_id !== status.workspace_id) {
        throw new Error("The returned snapshots belong to a different workspace.");
      }
      return value;
    }, value => {
      setInventory({ value, checkedAt: Date.now() });
      setRefreshRequired(false);
      setReviewed(undefined);
    }, () => {
      setRefreshRequired(true);
      setReviewed(undefined);
    });
  }

  const localProtection = status.protection?.server_id === status.server_id && status.protection?.workspace_id === status.workspace_id
    ? status.protection : undefined;
  const liveInventory = inventory?.value.protection.server_id === serverId ? inventory : undefined;
  const cachedNewer = localProtection && (localProtection.checked_at_ms ?? 0) > (liveInventory?.checkedAt ?? 0);
  const protection = (cachedNewer ? localProtection : liveInventory?.value.protection) ?? localProtection;
  const knownAt = cachedNewer ? localProtection.checked_at_ms : liveInventory?.checkedAt ?? localProtection?.checked_at_ms;
  const snapshots = liveInventory?.value.snapshots;
  const base = snapshots?.[0]?.sha256 ?? null;
  const staleSnapshots = !!snapshots && ((localProtection?.library_sequence ?? 0) > (snapshots[0]?.sequence ?? 0));
  const needsReload = refreshRequired || staleSnapshots;
  const publishReady = Boolean(canPublish && serverId && snapshots && !needsReload
    && reviewed?.serverId === serverId && reviewed.base === base);
  const changedPolicy = preview != null && previewPolicy !== policy;
  const exportHash = !changedPolicy && preview?.content_sha256?.match(/^[a-f0-9]{64}$/)
    ? preview.content_sha256 : undefined;

  function reviewLibrary() {
    setReviewed(undefined);
    void perform("Checking the current library…", () => recoveryClient.preview(library.path, policy), value => {
      setPreview(value);
      setPreviewPolicy(policy);
      if (serverId && snapshots && !needsReload && value.content_sha256?.match(/^[a-f0-9]{64}$/))
        setReviewed({ hash: value.content_sha256, policy, serverId, base });
      setNotice("Review the inventory before saving or publishing. Nothing was sent or saved.");
    });
  }

  function setOriginal(id: string, enabled: boolean) {
    setReviewed(undefined);
    setNotice("");
    setPolicy(current => ({
      ...current,
      originals: enabled ? [...new Set([...current.originals, id])].sort() : current.originals.filter(value => value !== id),
    }));
  }

  function publish() {
    if (!publishReady || !reviewed || !serverId) return;
    setReviewed(undefined);
    void perform("Publishing the reviewed snapshot…",
      () => recoveryClient.publish(serverId, library.path, reviewed.policy, reviewed.hash, reviewed.base),
      value => {
        // The publish receipt confirms this specific snapshot, not the general
        // state of the receiver or an independent backup.
        setInventory(current => current && {
          ...current,
          value: {
            protection: { ...current.value.protection, library_sequence: Math.max(current.value.protection.library_sequence, value.sequence) },
            snapshots: [value, ...current.value.snapshots.filter(item => item.sha256 !== value.sha256)],
          },
        });
        setNotice("Snapshot confirmed by the workspace. Its independent backup status is separate.");
      },
      () => setRefreshRequired(true),
    );
  }

  function exportLocal() {
    if (!exportHash) return;
    void perform("Saving the reviewed snapshot to a file…",
      () => recoveryClient.exportLocal(library.path, policy, exportHash),
      value => {
        if (value) setNotice(`Saved a private library snapshot to ${value.path}. Nothing was sent.`);
      },
      () => { setPreviewPolicy(undefined); setReviewed(undefined); });
  }

  function verifyLocal() {
    setVerifiedLocal(undefined);
    fileReview.current = null;
    void perform("Checking the selected snapshot file…", () => recoveryClient.verifyLocal(), value => {
      if (!value) return;
      const digest = value.preview.content_sha256;
      if (!digest?.match(/^[a-f0-9]{64}$/)) { setError("The snapshot has no verified checksum."); return; }
      fileReview.current = digest;
      setVerifiedLocal(value);
    });
  }

  function cancelLocal() {
    const digest = fileReview.current;
    setVerifiedLocal(undefined);
    fileReview.current = null;
    if (digest) void recoveryClient.cancelLocal(digest).catch(() => undefined);
  }

  function acceptRestoration(value: RestoredCopy, source: string) {
    setRestored(value);
    setOpenReview(value.library.active ? undefined : value.library);
    setLocalRevision(previous => previous + 1);
    setNotice(`${source} verified and restored to a private library. No library was switched.`);
  }

  function restoreLocal() {
    const digest = fileReview.current;
    if (!digest) return;
    void perform("Verifying and rebuilding a new library copy…", async () => {
      const value = await recoveryClient.restoreLocal(digest);
      if (value.library.sha256 !== digest || value.preview.content_sha256 !== digest) {
        throw new Error("The recovered library does not match the reviewed file.");
      }
      return value;
    }, value => {
      cancelLocal();
      acceptRestoration(value, "Local snapshot");
    }, cancelLocal);
  }

  function restore(snapshot: Snapshot) {
    if (!serverId) return;
    void perform("Downloading and verifying the snapshot…",
      async () => {
        const value = await recoveryClient.restore(serverId, snapshot.sha256);
        if (value.library.sha256 !== snapshot.sha256 || value.preview.content_sha256 !== snapshot.sha256) {
          throw new Error("The recovered library does not match the selected snapshot.");
        }
        return value;
      },
      value => acceptRestoration(value, "Snapshot"),
    );
  }

  function chooseOpen() {
    if (!openReview || openReview.active || library.switchBlocked) return;
    const id = openReview.id;
    void perform("Opening the selected library…", () => library.openLibrary(id, library.path), () => {});
  }

  const sections = [
    { id: "library-backup", title: "Backup status" },
    { id: "library-save", title: "Save or publish" },
    { id: "library-restore", title: "Verify or restore" },
    { id: "library-open", title: "Open a library" },
  ];

  return <section className="library-recovery" aria-labelledby="library-recovery-heading">
    <header className="activity-settings-intro">
      <h2 id="library-recovery-heading" tabIndex={-1}>Library snapshots</h2>
      <dl className="recovery-identities">
        <div><dt>Active library</dt><dd><code>{library.path}</code></dd></div>
        <div><dt>Snapshot destination</dt><dd>{serverId
        ? <><strong>{status.workspace_id}</strong> · <code>{status.remote_host}</code>{status.receive_only && " (receive only)"}</>
        : status.remote_host && !status.remote_host.startsWith("https://")
          ? "This connection syncs activity only; snapshots require HTTPS."
          : "No HTTPS connection. Local library tools are still available."}</dd></div>
      </dl>
    </header>
    <nav className="recovery-index" aria-label="Library snapshot tools">
      {sections.map(({ id, title }) => <button key={id} type="button" disabled={busy} onClick={event => {
        const target = event.currentTarget.closest(".library-recovery")?.querySelector<HTMLElement>("#" + id);
        target?.focus({ preventScroll: true });
        target?.scrollIntoView({ block: "start" });
      }}>{title}</button>)}
    </nav>

    <div className="recovery-section">
      <h3 id="library-backup" tabIndex={-1}><ShieldCheck aria-hidden="true" /> Backup and remote snapshots</h3>
      <BackupInformation protection={protection} knownAt={knownAt} />
      {serverId && <button className="button button-outline" type="button" disabled={busy} onClick={loadSnapshots}>
        <RefreshCw aria-hidden="true" /> {snapshots ? "Reload snapshots and backup status" : "Check snapshots and backup status"}
      </button>}
      {needsReload && <p className="recovery-warning">Reload snapshots before reviewing another publication. The remote snapshot may have changed.</p>}
      {snapshots?.length === 0 && <p>No library snapshots in this workspace.</p>}
      {!!snapshots?.length && <ul className="recovery-rows" aria-label="Workspace library snapshots">
        {snapshots.map(snapshot => {
          const point = restorePoint(protection);
          const covered = point && snapshot.sequence <= point.library_sequence;
          return <li key={snapshot.sha256}>
            <div>
              <strong>Snapshot {snapshot.sequence.toLocaleString()} · <DateLabel value={snapshot.created_at_ms} /></strong>
              <small><code title={snapshot.sha256}>{digestLabel(snapshot.sha256)}</code> · {sizeLabel(snapshot.bytes)} · {covered ? "Included in backup" : "Not in this restore point"}</small>
            </div>
            <button type="button" className="button button-outline" disabled={busy || !serverId}
              aria-label={`Restore snapshot ${snapshot.sequence}`} onClick={() => restore(snapshot)}>Restore to a new library</button>
          </li>;
        })}
      </ul>}
    </div>

    <div className="recovery-section">
      <h3 id="library-save" tabIndex={-1}><Archive aria-hidden="true" /> Save or publish a library snapshot</h3>
      <p>Save a private file or choose to publish to the workspace. Project records, document metadata and extracted text always transfer, even when original files are reference only. Managed originals are included when available. Snapshots don’t include your activity journal or server settings.</p>
      <p>Select linked originals, then review again to check each version against its recorded hash. References alone do not preserve files. Git excerpts are optional; repositories and capture permissions are never copied.</p>
      <label className="history-check"><input type="checkbox" checked={policy.git_excerpts} disabled={busy}
        onChange={event => {
          setReviewed(undefined);
          setNotice("");
          setPolicy(current => ({ ...current, git_excerpts: event.target.checked }));
        }} /> Include pinned Git excerpts</label>
      <div className="activity-buttons">
        <button type="button" className="button button-outline" disabled={busy} onClick={reviewLibrary}>
          {preview ? "Review current copy policy" : "Preview what will be copied"}
        </button>
        <button type="button" className="button button-outline" disabled={busy || !exportHash} onClick={exportLocal}>Save reviewed snapshot to a file…</button>
        <button type="button" className="button button-primary" disabled={busy || !publishReady} onClick={publish}>Publish reviewed snapshot</button>
      </div>
      {!canPublish && <p>{status.receive_only
        ? "This device can restore existing snapshots but cannot publish them."
        : "Connect an HTTPS workspace with publishing permission to send a snapshot."}</p>}
      {canPublish && !snapshots && <p>Check snapshots and backup status before reviewing a publication.</p>}
      {changedPolicy &&
        <p className="recovery-warning">The inventory below is from the last preview. Review the current policy before saving or publishing.</p>}
      {!changedPolicy && preview && !reviewed && canPublish && snapshots && !needsReload &&
        <p>{preview.content_sha256 === base
          ? "This preview matches the latest workspace snapshot."
          : "Review the current copy policy against the updated workspace before publishing."}</p>}
      {preview && <DocumentInventory preview={preview} policy={policy} disabled={busy} onOriginalChange={setOriginal} />}
    </div>

    <div className="recovery-section">
      <h3 id="library-restore" tabIndex={-1}><FileCheck2 aria-hidden="true" /> Verify or restore a local snapshot</h3>
      <p>Check a saved file without switching libraries or connecting to a server. A checksum does not identify the source. Restore only copies you trust.</p>
      {!verifiedLocal && <button type="button" className="button button-outline" disabled={busy} onClick={verifyLocal}>Choose and verify a snapshot…</button>}
      {verifiedLocal && <div className="activity-review recovery-open-review">
        <h4 ref={localHeading} tabIndex={-1}>Snapshot verified</h4>
        <p>File: <code>{verifiedLocal.path}</code></p>
        <p>SHA-256: <code>{verifiedLocal.preview.content_sha256}</code></p>
        <DocumentInventory preview={verifiedLocal.preview} />
        <p>Restore creates a new, private library on this device. The currently open library and the source file stay unchanged.</p>
        <div className="activity-buttons">
          <button type="button" className="button button-primary" disabled={busy} onClick={restoreLocal}>Restore to a new library</button>
          <button type="button" className="button button-outline" disabled={busy} onClick={cancelLocal}>Done</button>
        </div>
      </div>}
    </div>

    <div className="recovery-section">
      <h3 id="library-open" tabIndex={-1}><HardDrive aria-hidden="true" /> Libraries saved on this device</h3>
      <p>Restoring creates a separate library here. Inspect the recovered inventory before opening it. Saved copies can be opened offline, and you can return to the original library here.</p>
      {localError && <p role="alert">{localError} <button type="button" className="button button-outline"
        disabled={busy} onClick={() => setLocalRevision(value => value + 1)}>Retry local list</button></p>}
      {!libs && !localError && <p role="status">Reading locally saved libraries…</p>}
      {libs && <ul className="recovery-rows" aria-label="Saved libraries">
        {libs.map(item => <li key={item.id}>
          <div>
            <strong>{item.sha256 ? "Recovered library" : "Original library"}{item.active ? " · Open now" : ""}</strong>
            <small><code>{item.path}</code></small>
            {item.sha256 && <small>Restored from <code title={item.sha256}>{digestLabel(item.sha256)}</code></small>}
          </div>
          {!item.active && <button type="button" className="button button-outline" disabled={busy}
            onClick={() => setOpenReview(item)}>Inspect before opening</button>}
        </li>)}
      </ul>}
      {openReview && <div className="activity-review recovery-open-review">
        <h4 tabIndex={-1} ref={switchHeading}>Review library switch</h4>
        <p>Open <code>{openReview.path}</code> instead of <code>{library.path}</code>. Trusticanum will reload, not replace or delete either library.</p>
        {openReview.sha256 && <p>Restore provenance: <code>{openReview.sha256}</code>. This identifies the source snapshot, not later edits to this copy.</p>}
        {restored?.library.id === openReview.id && <DocumentInventory preview={restored.preview} />}
        {library.switchBlocked && <p className="recovery-warning" role="status">{library.switchBlocked}</p>}
        <div className="activity-buttons">
          <button type="button" className="button button-primary" disabled={busy || Boolean(library.switchBlocked)} onClick={chooseOpen}>Open this library</button>
          <button type="button" className="button button-outline" disabled={busy} onClick={() => setOpenReview(undefined)}>Cancel</button>
        </div>
      </div>}
    </div>
    {(task || notice || error) && <div className="library-operation" role={error ? "alert" : "status"} data-error={Boolean(error)}>
      {task || error || notice}
    </div>}
  </section>;
}
