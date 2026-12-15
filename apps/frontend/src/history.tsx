import {
  Activity, ArchiveRestore, ArrowLeft, CalendarDays, ChevronDown, ChevronRight, CircleCheck, Cloud, Copy, ExternalLink, FolderOpen, History, Pause,
  Play, RefreshCw, Search, Server, Settings2, Terminal, Unplug,
} from "lucide-react";
import { useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { client, explain, type Project } from "./client";
import {
  historyClient, type Coverage, type Delivery, type EventHeader, type EventKind, type EventSummary,
  type Evidence, type ExclusionAction, type JournalAction, type JournalEvent, type JournalStatus, type Pairing, type TimelineFilter, type TimelinePage,
} from "./history-client";
import { ActivityDisclosure, projectActivityScope, projectFolders, type HistoryScope } from "./project-activity";
import { BackupInformation, LibraryRecovery, type LibraryRecoveryContext } from "./library-recovery";
import { WorkspacePairing } from "./workspace-pairing";
import { TranscriptImport } from "./transcript-import";
import { EvidenceBrowser } from "./evidence-browser";
import { HistoryArchive } from "./history-archive";
import { HistoryExclusions } from "./history-exclusions";
import "./history.css";

const eventLabel: Record<EventKind, string> = {
  command: "Command", prompt: "User prompt", reply: "Assistant reply", patch: "Patch",
  tool: "Tool result", interruption: "Interruption",
};
const deliveryLabel: Record<Delivery, string> = {
  local_only: "Local only", pending: "Pending upload", confirmed: "Confirmed",
};
const coverageLabel: Record<Coverage, string> = {
  complete: "Complete", truncated: "Truncated", source_bounded: "Source-limited",
  unavailable: "Not available", tail_only: "Tail only", omitted_non_utf8: "Non-UTF-8 omitted",
};
const coverageNote: Record<Coverage, string | undefined> = {
  complete: undefined,
  truncated: "Part of the output is missing.",
  source_bounded: "The source limits what it supplies. This may not be the full output.",
  unavailable: "The source did not supply this text.",
  tail_only: "Only the last part of the stream was retained.",
  omitted_non_utf8: "This stream wasn't retained because it was not UTF-8.",
};
const sourceLabel = { run: "Command wrapper", record: "Submitted result", codex: "Codex hook", claude: "Claude Code hook",
  codex_transcript: "Imported Codex session", claude_transcript: "Imported Claude Code session" };
const readableTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const activityDay = new Intl.DateTimeFormat(undefined, { dateStyle: "full" });
const exactTime = new Intl.DateTimeFormat(undefined, {
  year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric",
  fractionalSecondDigits: 3, timeZoneName: "short",
});
const eventType = (header: EventHeader) => eventLabel[header.kind ?? "command"];
const shortId = (id: string) => id.length > 12 ? id.slice(0, 12) + "…" : id;

function Timestamp({ value, exact = false }: { value?: number | null; exact?: boolean }) {
  if (value == null) return <span className="history-muted">Not supplied</span>;
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return <span className="history-muted">Invalid timestamp</span>;
  const iso = date.toISOString();
  return <time dateTime={iso} title={iso}>{(exact ? exactTime : readableTime).format(date)}</time>;
}

// Group consecutive events without sorting: the backend's capture sequence
// remains authoritative even when an imported event has an older timestamp.
function activityRuns(events: EventSummary[]) {
  const groups: { label: string; events: EventSummary[] }[] = [];
  for (const event of events) {
    const instant = event.occurred_at_ms ?? event.observed_at_ms;
    const label = instant != null && Number.isFinite(new Date(instant).getTime())
      ? activityDay.format(instant) : "Date not supplied";
    const previous = groups.at(-1);
    if (previous?.label === label) previous.events.push(event);
    else groups.push({ label, events: [event] });
  }
  return groups;
}

function Badge({ children, tone = "quiet", title }: { children: ReactNode; tone?: "quiet" | "ok" | "caution" | "danger"; title?: string }) {
  return <span className="history-badge" data-tone={tone} title={title}>{children}</span>;
}

function Outcome({ event, kind }: { event: Pick<Evidence, "exit_code" | "signal" | "spawn_error" | "tool_reported_error">; kind?: EventKind }) {
  if (event.tool_reported_error) return <Badge tone="danger">Tool reported an error</Badge>;
  if (event.spawn_error) return <Badge tone="danger">Could not launch</Badge>;
  if (event.signal != null) return <Badge tone="danger">Signal {event.signal}</Badge>;
  if (event.exit_code != null) return event.exit_code === 0 ? <Badge tone="ok">Exit 0</Badge>
    : <Badge tone="danger">Failed · exit {event.exit_code}</Badge>;
  if (!kind || kind === "command" || kind === "tool") return <Badge>Exit not recorded</Badge>;
  return null;
}

function Flags({ event }: { event: Pick<Evidence, "redacted" | "stdout_state" | "stderr_state" | "text_state"> }) {
  // A normal prompt or patch does not have separate stdout/stderr. Their unavailability is explained in the detail view.
  const limits = new Set([event.text_state, event.stdout_state, event.stderr_state].filter(
    (state): state is Coverage => state != null && state !== "complete" && state !== "unavailable",
  ));
  return <>
    {event.redacted && <Badge tone="caution">Redacted</Badge>}
    {[...limits].map(limit => <Badge key={limit} tone="caution" title={coverageNote[limit]}>{coverageLabel[limit]}</Badge>)}
  </>;
}

function DeliveryBadge({ delivery = "local_only" }: { delivery?: Delivery }) {
  return <Badge tone={delivery === "confirmed" ? "ok" : delivery === "pending" ? "caution" : "quiet"}>
    {delivery === "confirmed" && <CircleCheck aria-hidden="true" />}{deliveryLabel[delivery]}
  </Badge>;
}

function BackupBadge({ included }: { included?: boolean }) {
  return included ? <Badge tone="ok" title="Included in the reported independent backup restore point">Included in backup</Badge> : null;
}

/** Clipboard fallback for webviews where the Clipboard API is unavailable. */
async function copyText(value: string, origin: HTMLElement) {
  try {
    await navigator.clipboard.writeText(value);
    return;
  } catch {
    const field = document.createElement("textarea");
    field.value = value;
    field.setAttribute("readonly", "");
    field.setAttribute("aria-label", "Temporary text to copy");
    field.style.cssText = "position:fixed;inset:0 auto auto 0;width:1px;height:1px;opacity:0";
    (origin.closest("dialog") ?? document.body).append(field);
    try {
      field.select();
      if (!document.execCommand("copy")) throw new Error("Clipboard unavailable");
    } finally {
      field.remove();
      origin.focus({ preventScroll: true });
    }
  }
}

function CopyButton({ value, label }: { value: string; label: string }) {
  const [notice, setNotice] = useState("");
  useEffect(() => {
    if (!notice) return;
    const timeout = window.setTimeout(() => setNotice(""), 3200);
    return () => window.clearTimeout(timeout);
  }, [notice]);
  return <span className="history-copy">
    <button className="button button-outline" type="button" onClick={async event => {
      const button = event.currentTarget;
      try { await copyText(value, button); setNotice("Copied"); }
      catch { setNotice("Copy unavailable"); }
    }}><Copy aria-hidden="true" /> {label}</button>
    <span role="status">{notice}</span>
  </span>;
}

const textPageSize = 24 * 1024;
// Don't split Unicode surrogate pairs when splitting retained text into display pages.
function safeEnd(value: string, index: number) {
  const bounded = Math.min(value.length, index);
  const next = value.charCodeAt(bounded);
  return next >= 0xdc00 && next <= 0xdfff ? bounded - 1 : bounded;
}

function EvidenceBlock({ title, text, coverage, bytes, prose }: {
  title: string; text?: string | null; coverage?: Coverage; bytes?: number | null; prose?: boolean;
}) {
  const [pages, setPages] = useState([0]);
  const start = pages.at(-1)!;
  const end = text ? safeEnd(text, start + textPageSize) : 0;
  const paged = !!text && text.length > textPageSize;
  const hasText = text != null && text.length > 0;
  return <section className="history-evidence-block" aria-label={title} data-prose={prose || undefined}>
    <header>
      <h3>{title}</h3>
      <div className="history-badges">
        {bytes != null && <span className="history-muted">{bytes.toLocaleString()} source bytes</span>}
        {coverage && coverage !== "complete" && <Badge tone="caution" title={coverageNote[coverage]}>{coverageLabel[coverage]}</Badge>}
      </div>
    </header>
    {hasText
      ? <pre tabIndex={0} aria-label={`${title} text`}>{text.slice(start, end)}</pre>
      : <p className="history-no-output">{coverage === "omitted_non_utf8" ? "This stream wasn't retained because it was not UTF-8."
        : coverage === "unavailable" || text == null ? "The source did not provide this text." : "No output retained."}</p>}
    {hasText && <footer>
      {paged && <div className="history-page-controls">
        <button type="button" className="button button-outline" disabled={pages.length === 1}
          onClick={() => setPages(previous => previous.slice(0, -1))}>Previous</button>
        <span aria-live="polite">Part {pages.length}</span>
        <button type="button" className="button button-outline" disabled={end >= text.length}
          onClick={() => setPages(previous => [...previous, end])}>Next</button>
      </div>}
      <CopyButton value={text} label="Copy retained text" />
    </footer>}
  </section>;
}

function EventDetail({ selected, event, error, projectLabel, onBack, onRetry }: {
  selected: EventSummary;
  event?: JournalEvent;
  error?: string;
  projectLabel: string;
  onBack: () => void;
  onRetry: () => void;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { heading.current?.focus({ preventScroll: true }); }, [selected.event_id]);
  const header = event?.header ?? selected;
  const { evidence } = event ?? {};
  const textTitle = header.kind === "prompt" ? "Prompt" : header.kind === "reply" ? "Reply"
    : header.kind === "patch" ? "Submitted patch" : header.kind === "command" ? "Recorded command"
    : header.kind === "interruption" ? "Interruption" : "Recorded input";
  const command = !header.kind || header.kind === "command";
  const standardOutput = evidence && (command || evidence.stdout || evidence.stdout_state && evidence.stdout_state !== "unavailable")
    ? <EvidenceBlock key="stdout" title="Standard output" text={evidence.stdout} coverage={evidence.stdout_state} bytes={evidence.stdout_bytes} /> : null;
  const standardError = evidence && (command || evidence.stderr || evidence.stderr_state && evidence.stderr_state !== "unavailable")
    ? <EvidenceBlock key="stderr" title="Standard error" text={evidence.stderr} coverage={evidence.stderr_state} bytes={evidence.stderr_bytes} /> : null;
  const failed = evidence && (evidence.spawn_error || evidence.signal != null || evidence.exit_code != null && evidence.exit_code !== 0);
  return <section className="history-evidence" aria-labelledby="history-evidence-heading">
    <div className="history-evidence-head">
      <button type="button" className="button button-outline history-detail-back" onClick={onBack}>
        <ArrowLeft aria-hidden="true" /> Timeline
      </button>
      <div className="history-evidence-heading">
        <h2 id="history-evidence-heading" tabIndex={-1} ref={heading}>{eventType(header)}</h2>
        <CopyButton value={header.event_id} label="Copy event ID" />
      </div>
      <p className="history-event-byline"><strong title={header.project_id}>{projectLabel}</strong>
        <span>{sourceLabel[header.source] ?? header.source}</span>
        <span>{header.occurred_at_ms == null ? "Observed " : ""}<Timestamp value={header.occurred_at_ms ?? header.observed_at_ms} exact /></span></p>
      <div className="history-badges">
        <DeliveryBadge delivery={selected.delivery} />
        <BackupBadge included={selected.backed_up} />
        <Outcome event={evidence ?? selected} kind={header.kind} />
        <Flags event={evidence ?? selected} />
      </div>
    </div>
    <details className="history-record-details">
      <summary>Record details <code title={header.event_id}>{shortId(header.event_id)}</code></summary>
      <dl className="history-provenance">
        <div><dt>Project ID</dt><dd><code>{header.project_id}</code></dd></div>
        <div><dt>Occurred</dt><dd><Timestamp value={header.occurred_at_ms} exact /></dd></div>
        <div><dt>Observed</dt><dd><Timestamp value={header.observed_at_ms} exact /></dd></div>
        {header.started_at_ms != null && <div><dt>Started</dt><dd><Timestamp value={header.started_at_ms} exact /></dd></div>}
        {evidence?.tool && <div><dt>Tool</dt><dd className="history-mono">{evidence.tool}</dd></div>}
        <div><dt>Actor</dt><dd>{header.actor ?? "Not supplied"}</dd></div>
        <div><dt>Session</dt><dd><code title={header.session_id}>{shortId(header.session_id)}</code></dd></div>
        {header.turn_id && <div><dt>Turn</dt><dd><code title={header.turn_id}>{shortId(header.turn_id)}</code></dd></div>}
        <div><dt>Device</dt><dd><code title={header.device_id}>{shortId(header.device_id)}</code></dd></div>
        {header.source_sequence != null && <div><dt>Source order</dt><dd>{header.source_sequence}</dd></div>}
      </dl>
    </details>
    {error ? <div className="history-inline-alert" role="alert">
      <p>{error}</p><button className="button button-outline" type="button" onClick={onRetry}>Retry evidence</button>
    </div> : !evidence ? <p className="history-muted history-evidence-message" role="status">Opening retained evidence…</p>
      : <div className="history-evidence-blocks" key={header.event_id}>
        {failed && !evidence.combined_output && standardError}
        {evidence.argv?.length > 0 && <EvidenceBlock title="Arguments · exact JSON" text={JSON.stringify(evidence.argv, null, 2)} />}
        {(evidence.text != null || evidence.text_state && evidence.text_state !== "unavailable") && <EvidenceBlock
          title={textTitle} text={evidence.text} coverage={evidence.text_state}
          prose={header.kind === "prompt" || header.kind === "reply" || header.kind === "interruption"} />}
        {evidence.spawn_error && <p className="history-muted">Launch error: <code>{evidence.spawn_error}</code></p>}
        {evidence.combined_output
          ? <EvidenceBlock title="Combined tool output" text={evidence.stdout} coverage={evidence.stdout_state} bytes={evidence.stdout_bytes} />
          : <>{standardOutput}{!failed && standardError}</>}
      </div>}
  </section>;
}

function Empty({ title, children, icon = <History aria-hidden="true" /> }: { title: string; children: ReactNode; icon?: ReactNode }) {
  return <div className="history-empty"><div className="history-empty-icon">{icon}</div>
    <h2>{title}</h2><div className="history-muted">{children}</div>
  </div>;
}

type SettingsJournalAction = Exclude<JournalAction, { action: "link_project" }>
  | ExclusionAction
  | { action: "pair_confirm"; review: Pairing; code: string; browseOnly: boolean }
  | { action: "open_workspace"; serverId: string; origin: string };
type SettingsAction = (action: SettingsJournalAction) => Promise<boolean>;
type SettingsProps = { status: JournalStatus; busy: boolean; perform: SettingsAction };
type SettingsSection = "projects" | "integrations" | "workspace" | "recovery";
const headingId = (section: SettingsSection) => section === "recovery"
  ? "history-archive-heading" : `activity-${section}-heading`;

function FirstActivity({ status, busy, showSettings }: {
  status: JournalStatus; busy: boolean; showSettings: (section: SettingsSection) => void;
}) {
  const connected = status.delivery === "connected";
  const recovering = connected && status.receive_only;
  const approved = status.routes.some(route => route.project_id !== null);
  const installed = status.integration.installed && status.codex_enabled || status.claude?.installed && status.claude_enabled;
  const next = connected && status.browse_only ? "You’re browsing online. Use Find evidence to explore your workspace or save a project’s activity for offline reading."
    : recovering ? "Use Sync now to check for activity. You don’t need a local project to read recovered history."
    : status.paused ? "Capture is paused. Resume it when you’re ready to record new activity."
    : !approved ? "Recording is off. Turn it on from a project overview or review several existing projects together."
    : !installed ? "Your project is ready. Set up Codex or Claude Code, or record a command from the approved folder with the CLI."
    : "Restart your assistant, review the Trusticanum entries in /hooks, then send a prompt in a new session in an approved folder.";
  return <Empty title={connected && status.browse_only ? "No local activity saved." : "No activity yet."}>
    <p>{next}</p>
    {!connected && <p>For remote recovery, connect to your workspace before recording.</p>}
    <div className="activity-buttons">
      {(!connected || recovering) && <button type="button" className={`button ${connected ? "button-outline" : "button-primary"}`} disabled={busy}
        onClick={() => showSettings("workspace")}><Cloud aria-hidden="true" />
        {status.remote_host ? "Manage connection" : "Connect workspace"}
      </button>}
      {!recovering && <button type="button" className={`button ${connected ? "button-primary" : "button-outline"}`} disabled={busy}
        onClick={() => showSettings(approved && !status.paused ? "integrations" : "projects")}>
        {approved && !status.paused ? <Terminal aria-hidden="true" /> : <FolderOpen aria-hidden="true" />}
        {status.paused ? "Recording settings" : !approved ? "Review project activity" : installed ? "Review assistant setup" : "Set up an assistant"}
      </button>}
    </div>
  </Empty>;
}

function projectName(id: string, projects: Project[], routes: JournalStatus["routes"]): string {
  const project = projects.find(item => item.id === id);
  if (project) return project.title;
  const route = routes.find(item => item.project_id === id);
  if (route) {
    const linked = projects.find(item => projectFolders(item).includes(route.path));
    return linked?.title ?? route.path.split("/").filter(Boolean).at(-1) ?? id;
  }
  return id;
}

function OpenInBrowser({ status, busy, perform }: SettingsProps) {
  const { remote_host: origin, server_id: serverId } = status;
  if (status.delivery !== "connected" || !origin?.startsWith("https://") || !serverId) return null;
  return <button type="button" className="button button-outline" disabled={busy}
    title="Open the paired workspace’s website in your default browser, if enabled on the server"
    onClick={() => void perform({ action: "open_workspace", serverId, origin })}>
    <ExternalLink aria-hidden="true" /> Open workspace in browser
  </button>;
}

function WorkspaceConnection({ status, busy, perform, visible }: SettingsProps & { visible: boolean }) {
  const [alias, setAlias] = useState("");
  const [receiveOnly, setReceiveOnly] = useState(false);
  const connected = status.delivery === "connected";
  function connect(event: FormEvent) {
    event.preventDefault();
    if (busy || !alias.trim()) return;
    void perform({ action: "connect", value: alias.trim(), receiveOnly });
  }

  return <section className="activity-section" aria-labelledby="activity-workspace-heading">
    <Cloud className="activity-section-icon" aria-hidden="true" />
    <div className="activity-section-content">
      <h2 id="activity-workspace-heading" tabIndex={-1}>Workspace connection</h2>
      <p>{connected
        ? <>Connected to <strong>{status.workspace_id}</strong> via <code>{status.remote_host}</code>. {status.browse_only
          ? "Browse only. Use Find evidence to search the workspace or save a project’s activity offline. Nothing uploads."
          : status.receive_only ? "This device retrieves history but does not upload its activity."
          : "New activity can be sent there. Previously local activity stays on this device."}</>
        : status.remote_host ? "This device is disconnected."
        : status.workspace_pending ? "Connect to an existing workspace to recover your history on this device. Get its HTTPS URL and a one-time code from the owner."
        : <>This device is already set up for <strong>{status.workspace_id}</strong>. Connect to a server for that workspace. Your existing local history stays here.</>}</p>
      {connected ? <>
        <OpenInBrowser status={status} busy={busy} perform={perform} />
        {status.browse_only ? <button type="button" className="button button-outline" disabled={busy}
          onClick={() => { if (status.remote_host) void perform({ action: "connect", value: status.remote_host, receiveOnly: true }); }}>
          Download all activity and start receiving updates
        </button> : <>
        <label className="history-check"><input type="checkbox" checked={status.auto_sync} disabled={busy || (!status.auto_sync && status.sync_running) || (!status.auto_sync && !status.can_install)}
          onChange={event => void perform({ action: event.target.checked ? "auto_on" : "auto_off" })} />
          Sync automatically</label>
        <p>{status.auto_sync ? status.sync_running
          ? "Automatic sync is running and retries when the server is unavailable."
          : "Automatic sync is on, but the background helper is not running."
          : status.sync_running ? "Stopping automatic sync. A transfer already in progress may finish."
          : "Automatic sync is off. You can still select Sync now."}</p>
        {status.auto_sync && !status.sync_running && status.can_install &&
          <button type="button" className="button button-outline" disabled={busy}
            onClick={() => void perform({ action: "auto_on" })}>Restart automatic sync</button>}
        {!status.can_install && !status.sync_running && <p>For automatic sync, use the packaged desktop app or run <code>trusticanum sync --on</code>.</p>}
        </>}
        <button type="button" className="button button-outline" disabled={busy} onClick={() => void perform({ action: "disconnect" })}>
          <Unplug aria-hidden="true" /> Unlink this device
        </button>
        <p>Unlinking stops sync. Approved recording can still save new work locally. It doesn’t delete history or revoke your server grant.</p>
      </> : status.remote_host ? <>
        <p>Saved connection: <code>{status.remote_host}</code>. New activity stays on this device while disconnected.</p>
        <button type="button" className="button button-primary" disabled={busy} onClick={() => {
          if (status.remote_host) void perform({ action: status.browse_only ? "browse_connect" : "connect", value: status.remote_host });
        }}>Reconnect</button>
      </> : visible && <WorkspacePairing busy={busy} confirm={(review, code, browseOnly) => perform({ action: "pair_confirm", review, code, browseOnly })} />}
      <details className="activity-disclosure">
        <summary>Advanced connection options</summary>
        <p>HTTPS uses public certificate authorities by default. For a server with a private CA, an administrator must provision <code>TRUSTICANUM_CA_FILE</code> on this device before pairing.</p>
        <h3>SSH connection</h3>
        <p>Give the workspace administrator this device ID and your SSH <strong>public</strong> key. They must grant this device access and provide an OpenSSH alias with a verified host key. Keep your private key on this device.</p>
        <div className="history-device-id"><code>{status.device_id}</code>
          <CopyButton value={status.device_id} label="Copy device ID" />
        </div>
        <p>Current local workspace ID: <code>{status.workspace_id}</code>. Existing history is not relabeled when you connect.</p>
        {!connected && !status.remote_host && <form className="activity-connect-form workspace-ssh-form" onSubmit={connect}>
          <div className="activity-connect-fields">
            <label className="history-field"><span>Workspace SSH alias</span>
              <input value={alias} onChange={event => setAlias(event.target.value)} placeholder="e.g. team-history" disabled={busy}
                required maxLength={253} autoComplete="off" autoCapitalize="none" spellCheck={false} />
            </label>
            <button type="submit" className="button button-outline" disabled={busy || !alias.trim()}>Connect via SSH</button>
          </div>
          <label className="history-check"><input type="checkbox" checked={receiveOnly} disabled={busy}
            onChange={event => setReceiveOnly(event.target.checked)} /> Receive only via SSH</label>
        </form>}
      </details>
      <details className="activity-disclosure">
        <summary>Unlinking, archiving, and deleting history</summary>
        <dl className="workspace-retention-help">
          <div>
            <dt>Unlink this device</dt>
            <dd>Stops sync without revoking server access. The pinned workspace, local library, cached history and pending uploads are kept. Activity that is still set to record stays local. Reconnect to the same workspace to send pending work.</dd>
          </div>
          <div>
            <dt>Archive project</dt>
            <dd>Use the project menu to stop project-approved recording and hide the project from the active list. Previous evidence and records stay available.</dd>
          </div>
          <div>
            <dt>Delete local history</dt>
            <dd>For an advanced local-only deletion preview, run <code>trusticanum journal delete-local</code>. The preview deletes nothing. Local deletion doesn’t erase server copies or backups.</dd>
          </div>
        </dl>
      </details>
      <p>Confirmation means the workspace received a record, not that it has a separate backup.</p>
    </div>
  </section>;
}

function CaptureProjects({ status, busy, perform, projects, projectsError, initialReview }: SettingsProps & {
  projects: Project[] | undefined;
  projectsError: string;
  initialReview: boolean;
}) {
  const [review, setReview] = useState(initialReview);
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const allLinked = (projects ?? []).flatMap(project => projectFolders(project).map(path => ({ project, path })));
  const attached = allLinked.filter(item => item.project.archived_at_ms == null);
  const manual = projects && !projectsError ? status.routes.filter(route => route.project_id !== null
    && !allLinked.some(item => item.path === route.path && item.project.id === route.project_id)) : [];
  const candidates = attached.map(({ project, path }) => ({
    project, path, key: JSON.stringify([project.id, path]), scope: projectActivityScope(project, status.routes, path),
  }));
  const changes = candidates.flatMap(({ project, path, key, scope }) => {
    return selected.has(key) && scope.kind === "off" ? [{project_id: project.id, path}] : [];
  });
  const selectedCount = selected.size;
  const onePerProject = new Set(changes.map(item => item.project_id)).size === changes.length;
  const unit = onePerProject ? "project" : "folder";
  const stale = selectedCount !== changes.length;
  const overlapping = changes.some((item, index) => changes.slice(0, index).some(other =>
    item.path === other.path || item.path.startsWith(other.path + "/") || other.path.startsWith(item.path + "/")));

  function closeReview() {
    setSelected(new Set());
    setReview(false);
  }

  return <section className="activity-section" aria-labelledby="activity-projects-heading">
    <FolderOpen className="activity-section-icon" aria-hidden="true" />
    <div className="activity-section-content">
      <h2 id="activity-projects-heading" tabIndex={-1}>Project recording</h2>
      <p>Use a project’s overview or context menu to change recording for one folder, or review multiple existing projects here. Turning off recording preserves previous activity.</p>
      {!review ? <button type="button" className="button button-outline" disabled={busy}
        onClick={() => setReview(true)}>Review project activity…</button>
        : <form className="activity-review activity-batch-review" aria-label="Review activity for existing projects"
          onSubmit={event => {
            event.preventDefault();
            if (!busy && changes.length && !stale && !overlapping)
              void perform({ action: "link_projects", projects: changes }).then(ok => { if (ok) closeReview(); });
          }}>
          <h3>Choose existing projects</h3>
          <ActivityDisclosure status={status} />
          {projectsError ? <p role="alert">Couldn’t load Projects: {projectsError}</p> : projects == null
            ? <p>Loading projects…</p>
            : !candidates.length && <p>No projects have a working folder. Add a project from Projects first.</p>}
          {candidates.length > 0 && <ul className="activity-projects">
            {candidates.map(({ project, path, key, scope }) => {
              const allowed = scope.kind === "owned" || scope.kind === "manual" || scope.kind === "inherited";
              const blocked = scope.kind !== "off";
              return <li key={key}>
                <label className="history-check activity-batch-choice"><input type="checkbox" checked={!blocked && selected.has(key)}
                  disabled={busy || blocked} onChange={event => {
                    const checked = event.target.checked;
                    setSelected(current => {
                      const next = new Set(current);
                      if (checked) next.add(key);
                      else next.delete(key);
                      return next;
                    });
                  }} />
                  <span className="activity-project-label"><strong>{project.title}</strong><small>{path}</small></span>
                </label>
                {blocked && <Badge>{scope.kind === "excluded" ? "Excluded" : scope.kind === "overlap"
                  ? "Subfolder already covered" : allowed ? "Already allowed" : "Unavailable"}</Badge>}
              </li>;
            })}
          </ul>}
          {(stale || overlapping) && <p className="activity-warning" role="status">{stale
            ? "A selected folder or permission changed. Reset the selection and review the current paths."
            : "Selected folders overlap. Choose one folder per scope."}</p>}
          <div className="activity-buttons">
            <button type="submit" className="button button-primary" disabled={busy || !changes.length || stale || overlapping}>
              {changes.length ? `Allow recording for ${changes.length} ${changes.length === 1 ? unit : unit + "s"}` : "Allow recording"}</button>
            {stale && <button type="button" className="button button-outline" disabled={busy} onClick={() => setSelected(new Set())}>Reset selection</button>}
            <button type="button" className="button button-outline" disabled={busy} onClick={closeReview}>Cancel</button>
          </div>
        </form>}
      <div className="activity-buttons">
        <button type="button" className="button button-outline" disabled={busy || (!status.routes.some(route => route.project_id !== null) && !status.paused)}
          onClick={() => void perform({ action: status.paused ? "resume" : "pause" })}>
          {status.paused ? <Play aria-hidden="true" /> : <Pause aria-hidden="true" />}
          {status.paused ? "Resume capture" : "Pause capture"}
        </button>
      </div>
      <p>Pausing recording on this device does not stop workspace sync.</p>
      {manual.length > 0 && <details className="activity-disclosure">
        <summary>Advanced folder permissions</summary>
        <p>These are separate folder approvals. Review the exact path before stopping recording.</p>
        <ul className="activity-projects">
          {manual.map(route => {
            const id = route.project_id!;
            const name = projectName(id, projects ?? [], [route]);
            return <li key={route.path}>
              <span className="activity-project-label"><strong>{name}</strong><small>{route.path}</small></span>
              <button type="button" className="button button-outline" disabled={busy}
                aria-label={`Stop recording ${name} at ${route.path}`}
                onClick={() => void perform({ action: "unlink_project", value: id, expectedFolder: route.path })}>Stop recording</button>
            </li>;
          })}
        </ul>
      </details>}
    </div>
  </section>;
}

function AssistantConnection({ status, busy, perform, provider }: SettingsProps & { provider: "codex" | "claude" }) {
  const [reviewInstall, setReviewInstall] = useState(false);
  const codex = provider === "codex";
  const name = codex ? "Codex" : "Claude Code";
  const consent = codex ? status.codex_enabled : status.claude_enabled;
  const setup = codex ? status.integration : status.claude;
  if (!setup) return null;
  const { installed, detected, problem, last_event_ms: lastActivity } = setup;
  const hasFolders = status.routes.some(route => route.project_id !== null);
  const enabled = installed && consent;
  const observed = enabled && !status.paused && hasFolders && lastActivity != null;
  const badge = !installed ? "Not set up" : !enabled ? "Disabled" : status.paused ? "Paused"
    : !hasFolders ? "No project selected" : observed ? "Activity observed" : "Awaiting first activity";
  const heading = codex ? "activity-integrations-heading" : "activity-claude-heading";
  return <section className="activity-section" aria-labelledby={heading}>
    <Terminal className="activity-section-icon" aria-hidden="true" />
    <div className="activity-section-content">
      <h2 id={heading} tabIndex={-1}>{name} integration <Badge tone={observed ? "ok" : enabled ? "caution" : "quiet"}>{badge}</Badge></h2>
      {!installed && !detected && <p>{name} wasn’t found on this app’s PATH. If you already use it in a terminal, you can still set up its hooks.</p>}
      {problem && <p className="activity-warning">{problem}</p>}
      <p>Record future prompts, replies, {codex ? "patches and supported command output" : "interruptions and supported foreground Bash results in new main sessions"} in the folders you allow. Captured text is stored in plain text. Existing conversations are not imported.</p>
      {enabled && (lastActivity != null
        ? <p>Last activity observed on this device: <Timestamp value={lastActivity} />.</p>
        : <ol className="activity-steps">
          <li>Restart {name}, open <code>/hooks</code> and review the Trusticanum entries there.</li>
          <li>Start a new session in a selected project and send a non-sensitive prompt.</li>
          <li>Check here for the time of the first activity recorded on this device.</li>
        </ol>)}
      {!installed && !status.can_install && <p>Install with a stable headless launcher: <code>trusticanum integrate {provider}</code>. Then restart {name} and review its hooks in <code>/hooks</code>.</p>}
      {status.can_install && !installed && (reviewInstall ? <div className="activity-review">
        <p>Install Trusticanum hooks in your {name} user configuration and allow capture for selected folders? This does not change which folders are approved or trust hooks on your behalf.</p>
        <div className="activity-buttons">
          <button type="button" className="button button-primary" disabled={busy}
            onClick={() => void perform({ action: `${provider}_install` }).then(ok => { if (ok) setReviewInstall(false); })}>Install and allow</button>
          <button type="button" className="button button-outline" disabled={busy} onClick={() => setReviewInstall(false)}>Cancel</button>
        </div>
      </div> : <button type="button" className="button button-primary" disabled={busy}
        onClick={() => setReviewInstall(true)}>Set up {name}</button>)}
      {(installed || consent) && <div className="activity-buttons">
        {consent ? <button type="button" className="button button-outline" disabled={busy}
          onClick={() => void perform({ action: `${provider}_off` })}>Disable {name} capture</button>
          : installed && <button type="button" className="button button-outline" disabled={busy}
            onClick={() => void perform({ action: `${provider}_on` })}>Allow {name} capture again</button>}
        {installed && <button type="button" className="button button-outline" disabled={busy}
          onClick={() => void perform({ action: `${provider}_uninstall` })}>Remove Trusticanum hooks</button>}
      </div>}
      {enabled && status.capture_gaps > 0 && <p className="activity-warning">Some activity was skipped. Check selected folders and redaction settings, then start a fresh session in the intended project.</p>}
    </div>
  </section>;
}

function ActivitySettings({ status, busy, perform, projects, projectsError, hidden, initialReview, library, section,
  onRecoveryBusy, onSelectSection, onImported }: SettingsProps & {
  projects?: Project[];
  projectsError: string;
  hidden: boolean;
  initialReview: boolean;
  library?: LibraryRecoveryContext;
  section: SettingsSection;
  onRecoveryBusy: (busy: boolean) => void;
  onSelectSection: (section: SettingsSection) => void;
  onImported: () => void;
}) {
  const label = (id: string) => projectName(id, projects ?? [], status.routes);
  const scroll = useRef<HTMLDivElement>(null);
  const entries = [
    { key: "projects", title: "Project recording", icon: FolderOpen },
    { key: "workspace", title: "Workspace connection", icon: Cloud },
    { key: "integrations", title: "Assistant integrations", icon: Terminal },
    { key: "recovery", title: library ? "Library & recovery" : "History archive", icon: ArchiveRestore },
  ] as const;
  return <div className="history-settings" hidden={hidden} aria-label="Activity settings">
    <nav className="activity-settings-nav" aria-label="Settings areas">
      {entries.map(({ key, title, icon: Icon }) => <button key={key} type="button" aria-current={section === key ? "page" : undefined}
        aria-controls={`activity-page-${key}`} disabled={busy} onClick={() => {
          if (section !== key) { onSelectSection(key); scroll.current?.scrollTo(0, 0); }
        }}>
        <Icon aria-hidden="true" /> <span>{title}</span> <ChevronRight className="activity-nav-arrow" aria-hidden="true" />
      </button>)}
      <p>Nothing is recorded or uploaded until you opt in.</p>
    </nav>
    <div className="activity-settings-scroll" ref={scroll}>
      <div className="activity-settings-content">
        <div id="activity-page-projects" hidden={section !== "projects"}>
          <CaptureProjects status={status} busy={busy} perform={perform} projects={projects} projectsError={projectsError} initialReview={initialReview} />
          <HistoryExclusions status={status} busy={busy} perform={perform} onBusy={onRecoveryBusy} projectName={label} />
        </div>
        <div id="activity-page-workspace" hidden={section !== "workspace"}>
          <WorkspaceConnection status={status} busy={busy} perform={perform} visible={!hidden && section === "workspace"} />
        </div>
        <div id="activity-page-integrations" hidden={section !== "integrations"}>
          <AssistantConnection provider="codex" status={status} busy={busy} perform={perform} />
          <AssistantConnection provider="claude" status={status} busy={busy} perform={perform} />
          <TranscriptImport status={status} busy={busy} onBusy={onRecoveryBusy} />
        </div>
        <div id="activity-page-recovery" hidden={section !== "recovery"}>
          {!hidden && section === "recovery" && <>
            <HistoryArchive key={status.device_id} status={status} busy={busy} onBusy={onRecoveryBusy}
              onImported={onImported} projectName={label} />
            {library && <LibraryRecovery key={JSON.stringify([library.path, status.server_id, status.delivery])}
              status={status} busy={busy} onBusy={onRecoveryBusy} library={library} />}
          </>}
        </div>
      </div>
    </div>
  </div>;
}

const actionProgress: Record<SettingsJournalAction["action"], string> = {
  connect: "Connecting workspace…", sync: "Syncing history…", disconnect: "Disconnecting…",
  pair_confirm: "Connecting workspace…", browse_connect: "Reconnecting for online browsing…",
  claude_install: "Installing Claude Code hooks…", claude_uninstall: "Removing Claude Code hooks…",
  claude_off: "Disabling Claude Code capture…", claude_on: "Allowing Claude Code capture…",
  pause: "Pausing capture…", resume: "Resuming capture…", link_projects: "Updating project capture…", unlink_project: "Updating folder capture…",
  codex_install: "Installing Codex hooks…", codex_uninstall: "Removing Trusticanum hooks…",
  codex_off: "Disabling Codex capture…", codex_on: "Allowing Codex capture…",
  auto_on: "Enabling automatic sync…", auto_off: "Disabling automatic sync…",
  exclude_folder: "Excluding the reviewed subfolder…", remove_exclusion: "Removing the folder exclusion…",
  open_workspace: "Opening the paired workspace in your browser…",
};
const actionDone: Record<SettingsJournalAction["action"], string> = {
  connect: "Workspace connected.", sync: "Sync finished.", pause: "Capture paused. History and workspace sync remain available.",
  pair_confirm: "Workspace connected.", browse_connect: "Online browsing connected.",
  claude_install: "Hooks installed. Restart Claude Code and review them in /hooks.", claude_uninstall: "Claude Code hooks removed.",
  claude_off: "Claude Code capture disabled.", claude_on: "Claude Code capture allowed. Start a fresh session.",
  resume: "Capture resumed for allowed folders.", disconnect: "Device unlinked. New work stays on this device.",
  link_projects: "Recording allowed for selected projects.",
  unlink_project: "Folder capture stopped. Existing history is unchanged.",
  codex_install: "Hooks installed. Restart Codex and review them in /hooks.", codex_uninstall: "Trusticanum hooks removed.",
  codex_off: "Codex capture disabled.", codex_on: "Codex capture allowed. Trust the installed hooks in Codex if prompted.",
  auto_on: "Automatic sync enabled.", auto_off: "Automatic sync disabled. You can still sync manually.",
  exclude_folder: "Folder excluded from future recording. Existing activity is unchanged.",
  remove_exclusion: "Folder exclusion removed. Recording follows the parent project’s current settings.",
  open_workspace: "Workspace address opened in your browser. Sign in there if prompted.",
};

interface ListState { scope: string; page?: TimelinePage; loading: boolean; error?: string }
type Dates = { since: string; through: string };
const emptyDates: Dates = { since: "", through: "" };

function localMidnight(value: string, nextDay = false): number | undefined {
  if (!value) return undefined;
  const [year, month, day] = value.split("-").map(Number);
  const date = new Date(0);
  date.setFullYear(year, month - 1, day + (nextDay ? 1 : 0));
  date.setHours(0, 0, 0, 0);
  return date.getTime();
}

function DateFilter({ applied, onApply }: { applied: Dates; onApply: (range: Dates) => void }) {
  const [draft, setDraft] = useState(applied);
  return <details className="history-date-filter">
    <summary><CalendarDays aria-hidden="true" /> Date range
      {(applied.since || applied.through) && <span>{applied.since && applied.through
        ? `${applied.since} – ${applied.through}` : applied.since ? `From ${applied.since}` : `Through ${applied.through}`}</span>}
      <ChevronDown className="history-date-arrow" aria-hidden="true" />
    </summary>
    <form onSubmit={event => {
      event.preventDefault();
      onApply(draft);
    }}>
      <label className="history-field"><span>From date</span>
        <input type="date" value={draft.since} max={draft.through || undefined}
          onChange={event => setDraft(value => ({ ...value, since: event.target.value }))} />
      </label>
      <label className="history-field"><span>Through date</span>
        <input type="date" value={draft.through} min={draft.since || undefined}
          onChange={event => setDraft(value => ({ ...value, through: event.target.value }))} />
      </label>
      <p>Dates are inclusive in your local time zone.</p>
      <div className="history-date-actions">
        <button type="button" className="button button-outline" disabled={!draft.since && !draft.through && !applied.since && !applied.through}
          onClick={() => { setDraft(emptyDates); onApply(emptyDates); }}>Clear dates</button>
        <button type="submit" className="button button-primary">Apply dates</button>
      </div>
    </form>
  </details>;
}

export function HistoryDialog({ onClose, initialSettings = false, focusSection, initialScope, library, returnLabel = "Workspace" }: {
  onClose: () => void;
  initialSettings?: boolean;
  focusSection?: SettingsSection;
  initialScope?: HistoryScope;
  library?: LibraryRecoveryContext;
  returnLabel?: string;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const listScroll = useRef<HTMLDivElement>(null);
  const lastRow = useRef<HTMLButtonElement | null>(null);
  const life = useRef(true);
  const revision = useRef(0);
  const statusRevision = useRef(0);
  const statusSnapshot = useRef<JournalStatus | undefined>(undefined);
  const operating = useRef(false);
  const [status, setStatus] = useState<JournalStatus>();
  const ready = !!status;
  useEffect(() => {
    if (ready && initialSettings && focusSection) {
      const heading = dialog.current?.querySelector<HTMLElement>(
        `#${headingId(focusSection)}`,
      );
      heading?.focus({ preventScroll: true });
      heading?.closest("section")?.scrollIntoView({ block: "nearest" });
    }
  }, [ready, initialSettings, focusSection]);
  const [statusError, setStatusError] = useState("");
  const [task, setTask] = useState("");
  const [notice, setNotice] = useState("");
  const [actionError, setActionError] = useState("");
  const [settings, setSettings] = useState(initialSettings);
  const [recall, setRecall] = useState(false);
  const [settingsSection, setSettingsSection] = useState<SettingsSection>(focusSection ?? "projects");
  const [recoveryBusy, setRecoveryBusy] = useState(false);
  const [projects, setProjects] = useState<Project[]>();
  const [projectsError, setProjectsError] = useState("");
  const [projectsRefresh, setProjectsRefresh] = useState(0);
  const [project, setProject] = useState(initialScope?.id ?? "");
  const [queryInput, setQueryInput] = useState("");
  const [query, setQuery] = useState("");
  const [dates, setDates] = useState(emptyDates);
  const [generation, setGeneration] = useState(0);
  const [timeline, setTimeline] = useState<ListState>();
  const [selected, setSelected] = useState<EventSummary>();
  const [detail, setDetail] = useState<{ id: string; event?: JournalEvent; error?: string }>();
  const [detailRetry, setDetailRetry] = useState(0);
  const selectedId = selected?.event_id;
  const selectedProjectId = selected?.project_id;
  const workspaceId = status?.workspace_id;
  const sinceMs = localMidnight(dates.since);
  const untilMs = localMidnight(dates.through, true);
  const filters: TimelineFilter = { project: project || undefined, query: query || undefined, sinceMs, untilMs };
  const scope = JSON.stringify([workspaceId, status?.device_id, project, query, sinceMs, untilMs]);
  const visible = timeline?.scope === scope ? timeline : undefined;
  const loadedEvents = useEffectEvent((currentScope: string) => {
    return timeline?.scope === currentScope ? timeline.page?.events.length ?? 0 : 0;
  });

  function acceptStatus(next: JournalStatus, force = false) {
    const previous = statusSnapshot.current;
    statusSnapshot.current = next;
    if (previous && (previous.workspace_id !== next.workspace_id || previous.device_id !== next.device_id)) {
      setSelected(undefined);
    }
    if (force || !previous || previous.latest_event_id !== next.latest_event_id || previous.events !== next.events
      || previous.pending !== next.pending || previous.confirmed !== next.confirmed
      || previous.protection?.backup?.id !== next.protection?.backup?.id) {
      setGeneration(value => value + 1);
    }
    setStatus(next);
    setStatusError("");
  }

  useLayoutEffect(() => {
    life.current = true;
    const node = dialog.current;
    if (node && !node.open) node.showModal();
    title.current?.focus({ preventScroll: true });
    return () => { life.current = false; ++statusRevision.current; };
  }, []);

  const poll = useEffectEvent(async () => {
    if (operating.current || document.hidden) return;
    const token = statusRevision.current;
    try {
      const next = await historyClient.status();
      if (life.current && token === statusRevision.current) acceptStatus(next);
    } catch (error) {
      if (life.current && token === statusRevision.current) setStatusError(explain(error));
    }
  });

  useEffect(() => {
    let current = true;
    let timer: number | undefined;
    async function check() {
      await poll();
      if (current) timer = window.setTimeout(check, 3000);
    }
    void check();
    return () => { current = false; window.clearTimeout(timer); };
  }, []);

  useEffect(() => {
    let current = true;
    void client.listProjects().then(items => {
      if (current) { setProjects(items); setProjectsError(""); }
    }, error => { if (current) setProjectsError(explain(error)); });
    return () => { current = false; };
  }, [projectsRefresh]);

  useEffect(() => {
    if (!workspaceId || (status.events === 0 && !project)) return;
    const token = ++revision.current;
    const previousCount = loadedEvents(scope);
    async function fetchTimeline(): Promise<TimelinePage> {
      const request = { project: project || undefined, query: query || undefined, sinceMs, untilMs };
      let page = await historyClient.list(request);
      // Re-read already loaded pages so a new event or delivery receipt does
      // not discard older rows, their scroll position, or their current badges.
      while (revision.current === token && page.next_before != null && page.events.length < previousCount) {
        const next = await historyClient.list({ ...request, before: page.next_before });
        if (next.next_before === page.next_before) break;
        page = { events: [...page.events, ...next.events], next_before: next.next_before };
      }
      return page;
    }
    setTimeline(value => ({ scope, loading: true, page: value?.scope === scope ? value.page : undefined }));
    void fetchTimeline().then(page => {
      if (revision.current === token) setTimeline({ scope, page, loading: false });
    }, error => {
      if (revision.current === token) setTimeline(value => ({ ...value, scope, loading: false, error: explain(error) }));
    });
    return () => { ++revision.current; };
  }, [workspaceId, scope, project, query, sinceMs, untilMs, generation, status?.events]);

  useEffect(() => { listScroll.current?.scrollTo(0, 0); }, [scope]);

  useEffect(() => {
    if (selectedId == null || selectedProjectId == null) return;
    let active = true;
    void historyClient.get(selectedId, selectedProjectId).then(event => {
      if (active) setDetail({ id: selectedId, event });
    }, error => {
      if (active) setDetail({ id: selectedId, error: explain(error) });
    });
    return () => { active = false; };
  }, [selectedId, selectedProjectId, detailRetry]);

  async function more() {
    const before = visible?.page?.next_before;
    if (before == null || visible?.loading) return;
    const token = ++revision.current;
    setTimeline(value => ({ ...value, scope, loading: true, error: undefined }));
    try {
      const next = await historyClient.list({ ...filters, before });
      if (revision.current !== token) return;
      setTimeline(value => ({ scope, loading: false, page: {
        events: [...value?.page?.events ?? [], ...next.events], next_before: next.next_before,
      } }));
    } catch (error) {
      if (revision.current === token) setTimeline(value => ({ ...value, scope, loading: false, error: explain(error) }));
    }
  }

  async function perform(action: SettingsJournalAction): Promise<boolean> {
    if (operating.current) return false;
    operating.current = true;
    ++statusRevision.current;
    setTask(actionProgress[action.action]);
    setActionError("");
    setNotice("");
    try {
      if (action.action === "open_workspace") {
        await historyClient.openWorkspace(action.serverId, action.origin);
        if (life.current) setNotice(actionDone.open_workspace);
        return true;
      }
      const next = action.action === "pair_confirm"
        ? await historyClient.pairConfirm(action.review, action.code, action.browseOnly)
        : action.action === "exclude_folder" ? await historyClient.excludeFolder(action.review)
        : action.action === "remove_exclusion" ? await historyClient.removeExclusion(action.path, action.deviceId)
        : await historyClient.action(action);
      if (!life.current) return false;
      acceptStatus(next, action.action === "sync");
      const syncFailed = action.action === "sync" && next.last_error != null;
      if (!syncFailed) setNotice(actionDone[action.action]);
      return !syncFailed;
    } catch (error) {
      // The HTTPS review form owns a fixed pairing error; never render an
      // arbitrary message from a request carrying the one-time credential.
      if (life.current && action.action !== "pair_confirm") setActionError(explain(error));
      return false;
    } finally {
      operating.current = false;
      if (life.current) setTask("");
    }
  }

  async function refresh() {
    if (operating.current) return;
    operating.current = true;
    ++statusRevision.current;
    setTask("Refreshing history…");
    setActionError("");
    setNotice("");
    try {
      const next = await historyClient.status();
      if (!life.current) return;
      acceptStatus(next, true);
      setProjectsRefresh(value => value + 1);
      setNotice(settings ? "Activity settings refreshed." : "History refreshed.");
    } catch (error) {
      if (life.current) setStatusError(explain(error));
    } finally {
      operating.current = false;
      if (life.current) setTask("");
    }
  }

  function applyQuery(value: string) {
    setQuery(value.trim());
    if (query !== value.trim()) setSelected(undefined);
  }

  function leaveDetail() {
    setSelected(undefined);
    requestAnimationFrame(() => {
      if (lastRow.current?.isConnected) lastRow.current.focus();
      else search.current?.focus();
    });
  }

  const active = selectedId ? visible?.page?.events.find(event => event.event_id === selectedId) ?? selected : undefined;
  const evidence = detail?.id === selectedId ? detail : undefined;
  const waiting = Boolean(task) || recoveryBusy;
  const connected = status?.delivery === "connected";
  const knownRemote = connected || Boolean(status?.remote_host);
  const hasFolders = status?.routes.some(route => route.project_id !== null);
  const claudeActive = status?.claude?.installed && status.claude_enabled;
  const captureState = status?.paused ? "Capture paused"
    : !hasFolders ? "No projects selected"
      : claudeActive && status?.integration.installed && status.codex_enabled
        ? status.claude?.last_event_ms != null || status.integration.last_event_ms != null ? "Assistant activity observed" : "Awaiting assistant activity"
        : claudeActive ? status?.claude?.last_event_ms == null ? "Awaiting Claude Code activity" : "Claude Code activity observed"
      : status?.integration.installed && status.codex_enabled
        ? status.integration.last_event_ms == null ? "Awaiting Codex activity" : "Codex activity observed"
        : "Codex not recording";
  const captureObserved = captureState.endsWith("activity observed");
  const displayed = visible?.page?.events;
  const runs = useMemo(() => displayed ? activityRuns(displayed) : [], [displayed]);
  const labelFor = (id: string) => initialScope?.id === id ? initialScope.label : projectName(id, projects ?? [], status?.routes ?? []);
  const scopedIds = [...new Set([...(project ? [project] : []), ...(status?.projects ?? [])])];
  const showEmpty = status?.events === 0 && !project;
  const historyLabel = initialSettings ? "View history" : "Back to history";

  function showSettings(section?: SettingsSection) {
    const trigger = document.activeElement;
    setNotice("");
    setSettings(true);
    if (section) setSettingsSection(section);
    setProjectsRefresh(value => value + 1);
    requestAnimationFrame(() => {
      if (!dialog.current?.open || (document.activeElement !== trigger && document.activeElement !== document.body)) return;
      const target = section && dialog.current?.querySelector<HTMLElement>(
        `#${headingId(section)}`,
      );
      if (target) {
        target.focus({ preventScroll: true });
        target.closest("section")?.scrollIntoView({ block: "nearest" });
      } else title.current?.focus({ preventScroll: true });
    });
  }

  return <><dialog ref={dialog} className="history-dialog" id="trusticanum-history" aria-labelledby="history-title" onClose={onClose}
    onCancel={event => { if (recoveryBusy) event.preventDefault(); }}>
    <div className="history-frame">
      <header className="history-topline">
        <button type="button" className="history-return" aria-label={`Back to ${returnLabel}`}
          title={`Back to ${returnLabel}`} disabled={recoveryBusy}
          onClick={() => dialog.current?.close()}>
          <ArrowLeft aria-hidden="true" /><span>{returnLabel}</span>
        </button>
        <div className="history-title">
          <h1 id="history-title" tabIndex={-1} ref={title}>{settings ? "Activity settings" : "History"}</h1>
        </div>
        <div className="history-top-actions">
          {!settings && <button type="button" className="button button-outline" aria-haspopup="dialog"
            disabled={waiting} onClick={() => setRecall(true)}><Search /> Find evidence</button>}
          <button type="button" className="icon-btn" title={settings ? "Refresh activity settings" : "Refresh history"}
            aria-label={settings ? "Refresh activity settings" : "Refresh history"}
            disabled={waiting} onClick={() => void refresh()}><RefreshCw aria-hidden="true" /></button>
          {status && <button className="button button-outline history-settings-toggle" type="button"
            aria-label={settings ? historyLabel : "Activity settings"} title={settings ? historyLabel : "Activity settings"}
            disabled={waiting} onClick={() => {
              if (!settings) { showSettings(); return; }
              setNotice("");
              setSettings(false);
              requestAnimationFrame(() => title.current?.focus({ preventScroll: true }));
            }}>
            {settings ? initialSettings ? <History aria-hidden="true" /> : <ArrowLeft aria-hidden="true" /> : <Settings2 aria-hidden="true" />}
            <span>{settings ? historyLabel : "Settings"}</span>
          </button>}
        </div>
      </header>

      {status && <div className="history-state">
        <div className="history-state-main">
          {connected ? <Cloud aria-hidden="true" /> : <Server aria-hidden="true" />}
          <div><strong>{connected ? status.workspace_id : "On this device"}</strong>
            {connected && <small title={status.remote_host ?? undefined}>{status.remote_host}</small>}
          </div>
        </div>
        <div className="history-badges">
          {!connected && <DeliveryBadge />}
          {knownRemote && <>
            {!connected && <Badge>Unlinked</Badge>}
            {connected && status.receive_only && <Badge>{status.browse_only ? "Browse only" : "Receive only"}</Badge>}
            {connected && !status.browse_only && <Badge tone={status.auto_sync && !status.sync_running ? "caution" : "quiet"}>
              {!status.auto_sync ? status.sync_running ? "Stopping auto sync" : "Manual sync" : status.sync_running ? "Auto sync active" : "Auto sync inactive"}
            </Badge>}
            <Badge tone={status.pending ? "caution" : "quiet"}>{status.pending.toLocaleString()} pending</Badge>
            <Badge tone="ok">{status.confirmed.toLocaleString()} confirmed</Badge>
          </>}
          <Badge tone={captureObserved ? "ok" : status.paused ? "caution" : "quiet"}>{captureState}</Badge>
          {status.capture_gaps > 0 && <Badge tone="caution">{status.capture_gaps.toLocaleString()} capture {status.capture_gaps === 1 ? "gap" : "gaps"}</Badge>}
        </div>
        <div className="history-state-actions">
          {!settings && <OpenInBrowser status={status} busy={waiting} perform={perform} />}
          {connected && !status.browse_only && <button type="button" className="button button-outline" disabled={waiting} onClick={() => void perform({ action: "sync" })}>
            <RefreshCw aria-hidden="true" /> Sync now
          </button>}
          {!settings && (hasFolders || status.paused) && <button type="button" className="button button-outline" disabled={waiting}
            onClick={() => void perform({ action: status.paused ? "resume" : "pause" })}>
            {status.paused ? <Play aria-hidden="true" /> : <Pause aria-hidden="true" />}{status.paused ? "Resume capture" : "Pause capture"}
          </button>}
          {!settings && knownRemote && library && <button type="button" className="button button-outline" disabled={waiting}
            onClick={() => showSettings("recovery")}>Library &amp; recovery</button>}
        </div>
        {knownRemote && <div className="history-sync-meta">
          <span>{status.browse_only ? "Full sync is off" : status.last_synced_at_ms == null ? "No successful sync yet" : <>Last sync <Timestamp value={status.last_synced_at_ms} /></>}</span>
          {status.last_confirmed_event_id &&
            <span>Last receipt <code title={status.last_confirmed_event_id}>{shortId(status.last_confirmed_event_id)}</code></span>}
        </div>}
        {!settings && knownRemote && <BackupInformation protection={status.protection} knownAt={status.protection?.checked_at_ms} compact />}
      </div>}

      {(statusError || actionError || connected && status?.last_error) && <div className="history-alert" role="alert">
        {statusError || actionError || `Sync: ${status?.last_error}`}
      </div>}
      {(task || notice) && <div className="history-notice" role="status">{task || notice}</div>}

      <div className="history-body">
        {!status ? <Empty title={statusError ? "Can’t open activity" : "Opening activity…"} icon={<Activity aria-hidden="true" />}>
          <p role="status">{statusError ? "Use Refresh to try again." : "Reading activity on this device."}</p>
        </Empty> : <>
          <ActivitySettings status={status} busy={waiting} perform={perform} projects={projects} projectsError={projectsError} hidden={!settings}
            initialReview={focusSection === "projects"} library={library} section={settingsSection}
            onRecoveryBusy={setRecoveryBusy} onSelectSection={setSettingsSection}
            onImported={() => { void refresh(); }} />
          {!settings && showEmpty && <FirstActivity status={status} busy={waiting} showSettings={showSettings} />}
          <div className="history-split" data-detail={!!active} hidden={settings || showEmpty}>
              <section className="history-timeline" aria-label="Timeline">
                <div className="history-timeline-tools">
                  <label className="history-field history-project-filter"><span>Project</span>
                    <select value={project} onChange={event => { setProject(event.target.value); setSelected(undefined); }}>
                      <option value="">All projects</option>
                      {scopedIds.map(id => <option key={id} value={id}>{labelFor(id)}</option>)}
                    </select>
                    <ChevronDown aria-hidden="true" />
                  </label>
                  <form className="history-search" role="search" aria-label="Search History" onSubmit={event => {
                    event.preventDefault(); applyQuery(queryInput);
                  }}>
                    <label className="history-field"><span>Find in evidence</span>
                      <input type="search" ref={search} value={queryInput} placeholder="Error, command, or text" maxLength={1024}
                        onChange={event => { setQueryInput(event.target.value); if (!event.target.value) applyQuery(""); }} />
                    </label>
                    <button className="button button-outline" type="submit" title="Find in history" aria-label="Find in history">
                      <Search aria-hidden="true" />
                    </button>
                  </form>
                  <DateFilter applied={dates} onApply={range => {
                    if (range.since !== dates.since || range.through !== dates.through) {
                      setDates(range);
                      setSelected(undefined);
                    }
                  }} />
                </div>
                <div className="history-timeline-caption"><h2>Timeline</h2><span role="status">{!visible?.page && visible?.loading
                  ? "Reading…" : query ? `Results for “${query}”` : "Newest recorded first"}</span></div>
                <div className="history-timeline-scroll" ref={listScroll} aria-busy={visible?.loading}>
                  {visible?.error && <div className="history-inline-alert" role="alert"><p>{visible.error}</p>
                    <button type="button" className="button button-outline" onClick={() => setGeneration(value => value + 1)}>Retry timeline</button>
                  </div>}
                  {runs.length ? runs.map(group => <section key={group.events[0].event_id}
                    className="history-day-group" aria-label={group.label}>
                    <h3 className="history-day"><CalendarDays aria-hidden="true" /> {group.label}</h3>
                    <ol className="history-event-list">
                    {group.events.map(row => <li key={row.event_id}>
                      <button type="button" className="history-event" data-selected={selectedId === row.event_id}
                        aria-current={selectedId === row.event_id ? "true" : undefined} onClick={event => {
                          lastRow.current = event.currentTarget;
                          setSelected(row);
                        }}>
                        <span className="history-event-top"><strong>{eventType(row)}</strong>
                          <Timestamp value={row.occurred_at_ms ?? row.observed_at_ms} />
                        </span>
                        <span className="history-event-preview">
                          {row.argv_preview?.length ? <code>{JSON.stringify(row.argv_preview)}</code>
                            : row.text_preview || <span className="history-muted">Open evidence</span>}
                        </span>
                        <span className="history-event-scope"><span title={row.project_id}>{labelFor(row.project_id)} · <code>{shortId(row.event_id)}</code></span>
                          <ChevronRight aria-hidden="true" /></span>
                        <span className="history-badges">
                          <Outcome event={row} kind={row.kind} /><DeliveryBadge delivery={row.delivery} />
                          <BackupBadge included={row.backed_up} /><Flags event={row} />
                        </span>
                      </button>
                    </li>)}
                    </ol>
                  </section>) : !visible?.loading && displayed && <div className="history-list-empty">
                    <p><strong>{query || dates.since || dates.through ? "No matching activity."
                      : project ? "No activity recorded in this scope yet." : "No recorded activity."}</strong></p>
                    {(query || dates.since || dates.through) && <p>Try a shorter phrase or a wider date range.</p>}
                  </div>}
                  {visible?.page?.next_before != null && <div className="history-more">
                    <button type="button" className="button button-outline" disabled={visible.loading} onClick={() => void more()}>
                      {visible.loading ? "Reading…" : "Load older events"}
                    </button>
                  </div>}
                </div>
              </section>
              {active ? <EventDetail key={active.event_id} selected={active} event={evidence?.event} error={evidence?.error} projectLabel={labelFor(active.project_id)}
                onBack={leaveDetail} onRetry={() => { setDetail(undefined); setDetailRetry(value => value + 1); }} />
                : <div className="history-evidence history-evidence-empty">
                  <Empty title="Evidence on record">
                    <p>Select an event to inspect its retained input and output, source, and delivery status.</p>
                  </Empty>
                </div>}
            </div>
          </>}
      </div>
      <footer className="history-footer"><span>Trusticanum · read-only evidence</span>
        {status && <span>{status.events.toLocaleString()} recorded {status.events === 1 ? "event" : "events"}</span>}
      </footer>
    </div>
  </dialog>
  {recall && <EvidenceBrowser initialQuery={queryInput} online={status?.browse_only} returnLabel="History"
    scope={project ? { id: project, label: labelFor(project) } : undefined}
    onClose={() => { setRecall(false); void refresh(); }} />}
  </>;
}
