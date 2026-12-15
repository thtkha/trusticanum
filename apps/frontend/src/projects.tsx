import { Activity, Archive, ArchiveRestore, BookOpen, ChevronDown, ChevronLeft, ChevronRight, ClipboardCheck,
  FileText, FolderKanban, FolderOpen, GitBranch, History, Link2, ListFilter, MoreHorizontal, Plus, Search,
  Square, Trash2, Unlink2, X } from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useEffectEvent, useId, useLayoutEffect, useRef, useState, type FormEvent,
  type KeyboardEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  client, explain, type Document, type Project, type ProjectRecord, type RecordCapture, type RecordInput, type RecordKind, type RecordStatus,
} from "./client";
import { ContextMenu, contextMenuTrigger, type MenuAnchor } from "./context-menu";
import { historyClient, type JournalAction, type JournalStatus } from "./history-client";
import { parsePdfCitation, type PdfCitation } from "./markdown-preview";
import { ActivityDestination, ActivityDisclosure, projectActivityScope, projectFolders, projectHistoryScope, projectRecording, type HistoryScope } from "./project-activity";
import { isGitReference, projectGit, type GitExcerpt, type GitRepository } from "./project-git";
import type { HandoffDestination } from "./project-handoff";
import { SidebarSectionHeader } from "./sidebar-sections";
import "./projects.css";

const ProjectHandoff = lazy(() => import("./project-handoff"));
const pageSize = 20;
const recordKindLabels: Record<RecordKind, string> = { decision: "Decision", iteration: "Iteration" };
const statusLabels: Record<RecordStatus, string> = { proposed: "Proposed", accepted: "Accepted", superseded: "Superseded" };
const captureLabels: Record<RecordCapture, string> = {
  unspecified: "Timing unspecified", at_the_time: "Recorded at the time", reported_later: "Reported later",
  inferred: "Inferred from evidence", rationale_unknown: "Rationale unknown",
};

type Selection = { id: string; version: string | null };
type Criteria = { query: string; revision: string | null };
type Draft = { kind: RecordKind; record?: ProjectRecord };
type ProjectPage = "records" | "files" | "activity" | "handoff";
const projectPages = [
  { id: "records", label: "Records", icon: BookOpen },
  { id: "files", label: "Files", icon: FolderOpen },
  { id: "activity", label: "Activity", icon: Activity },
  { id: "handoff", label: "Handoff", icon: ClipboardCheck },
] as const;

function handoffDestination(status: JournalStatus | undefined): HandoffDestination | undefined {
  if (status?.delivery !== "connected" || !status.server_id || !status.remote_host?.startsWith("https://")) return;
  return {
    server: status.server_id,
    workspace: status.workspace_id,
    origin: status.remote_host,
    canPublish: !status.receive_only && !status.browse_only,
  };
}

type ProjectPanelsProps = {
  visible: boolean;
  projectFilesRevision: number;
  onOpenPdf: (citation: PdfCitation) => void;
  onOpenDocument: (document: Document, project: Project) => void;
  onDocumentMenu: (document: Document, anchor: MenuAnchor) => void;
  onRegisterFiles: (project: Project) => Promise<void>;
  onRegisterPaths: () => void;
  onProjectFilesChanged: () => void;
};

export function Projects({ activeProjectId, navigationContainer, projectsRevision, activityVisible, onProjectOpen, onProjectSelected,
  onRemoveProject, onSetupCodex, onReviewActivity, onOpenActivity, ...detailProps }: ProjectPanelsProps & {
  activeProjectId?: string;
  navigationContainer?: HTMLDivElement | null;
  projectsRevision: number;
  activityVisible: boolean;
  onProjectOpen: (project: Project) => void;
  onProjectSelected: (project: Project | undefined) => void;
  onRemoveProject: (project: Project) => void;
  onSetupCodex: (origin?: HTMLElement) => void;
  onReviewActivity: (origin?: HTMLElement) => void;
  onOpenActivity: (scope: HistoryScope, origin?: HTMLElement) => void;
}) {
  const { visible } = detailProps;
  const [projects, setProjects] = useState<Project[]>();
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useState("");
  const [creationError, setCreationError] = useState("");
  const [choosingFolder, setChoosingFolder] = useState(false);
  const [newProjectDirectory, setNewProjectDirectory] = useState<string>();
  const [projectMenu, setProjectMenu] = useState<{ project: Project; anchor: MenuAnchor }>();
  const closeProjectMenu = useCallback(() => setProjectMenu(undefined), []);
  const activeProjects = projects?.filter(item => item.archived_at_ms == null);
  const archivedProjects = projects?.filter(item => item.archived_at_ms != null) ?? [];
  const project = activeProjects?.find(item => item.id === activeProjectId);
  const shouldRefresh = Boolean(navigationContainer) || visible || Boolean(activeProjectId);
  const [archivedOpen, setArchivedOpen] = useState(false);
  const [archiveReview, setArchiveReview] = useState<{ project: Project; origin: HTMLButtonElement }>();
  const [archiveBusy, setArchiveBusy] = useState(false);
  const [archiveFeedback, setArchiveFeedback] = useState<{ text: string; error?: boolean }>();
  const projectLabelId = useId();
  const archiveListId = useId();
  const archiveToggle = useRef<HTMLButtonElement>(null);
  const archiveRevision = useRef(0);
  const changingArchive = useRef(false);
  const [activity, setActivity] = useState<JournalStatus>();
  const [activityError, setActivityError] = useState("");
  const handoff = handoffDestination(activityError ? undefined : activity);
  const [actionError, setActionError] = useState<{ project: string; message: string }>();
  const [activityBusy, setActivityBusy] = useState(false);
  const [approval, setApproval] = useState<{ project: Project; folder: string; origin?: HTMLElement }>();
  const activityRevision = useRef(0);
  const changingActivity = useRef(false);

  const syncSelectedProject = useEffectEvent((items: Project[], requestedProjectId: string | undefined) => {
    if (!activeProjectId) return;
    const updated = items.find(item => item.id === activeProjectId && item.archived_at_ms == null);
    if (updated || activeProjectId === requestedProjectId) onProjectSelected(updated);
  });

  useEffect(() => {
    if (!shouldRefresh || changingArchive.current) return;
    let active = true;
    const revision = archiveRevision.current;
    setError("");
    client.listProjects().then(items => {
      if (active && revision === archiveRevision.current) {
        setProjects(items);
        syncSelectedProject(items, activeProjectId);
      }
    }).catch(error => { if (active && revision === archiveRevision.current) setError(explain(error)); });
    return () => { active = false; };
  }, [shouldRefresh, refresh, projectsRevision]);

  useEffect(() => {
    if (!shouldRefresh) return;
    const onFocus = () => setRefresh(value => value + 1);
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [shouldRefresh]);

  useEffect(() => {
    if (!activityVisible) return;
    let active = true;
    let timer: number | undefined;
    async function check() {
      if (!document.hidden && !changingActivity.current) {
        const token = activityRevision.current;
        try {
          const value = await historyClient.status();
          if (active && token === activityRevision.current) { setActivity(value); setActivityError(""); }
        } catch (reason) {
          if (active && token === activityRevision.current) setActivityError(explain(reason));
        }
      }
      if (active) timer = window.setTimeout(check, 3000);
    }
    void check();
    return () => { active = false; window.clearTimeout(timer); };
  }, [activityVisible, projectsRevision, refresh]);

  async function changeActivity(action: JournalAction) {
    if (changingActivity.current) return;
    changingActivity.current = true;
    ++activityRevision.current;
    setActivityBusy(true);
    setActionError(undefined);
    try {
      setActivity(await historyClient.action(action));
      setActivityError("");
    } finally {
      changingActivity.current = false;
      setActivityBusy(false);
    }
  }

  function reviewProject(item: Project, folder: string, origin?: HTMLElement) {
    if (activity && !activityError && projectActivityScope(item, activity.routes, folder).kind === "off") {
      setActionError(undefined);
      setApproval({ project: item, folder, origin });
    }
  }

  function closeApproval() {
    const origin = approval?.origin;
    const projectId = approval?.project.id;
    setApproval(undefined);
    requestAnimationFrame(() => {
      if (origin?.isConnected && !(origin instanceof HTMLButtonElement && origin.disabled)) origin.focus({ preventScroll: true });
      else {
        const panel = document.querySelector<HTMLElement>(".project-activity");
        if (panel?.dataset.projectId === projectId) panel?.querySelector<HTMLButtonElement>("[data-activity-toggle]")?.focus({ preventScroll: true });
      }
    });
  }

  async function stopProject(item: Project, folder: string) {
    if (!activity || activityError) return;
    const scope = projectActivityScope(item, activity.routes, folder);
    if (scope.kind !== "owned") return;
    try {
      await changeActivity({ action: "unlink_project", value: scope.route.project_id, expectedFolder: scope.route.path });
    } catch (reason) {
      setActionError({ project: item.id, message: explain(reason) });
    }
  }

  async function changeProjectArchive(item: Project, archived: boolean, origin?: HTMLButtonElement) {
    if (changingArchive.current) return;
    changingArchive.current = true;
    ++archiveRevision.current; // An older project list must not undo the committed move.
    setArchiveBusy(true);
    setArchiveFeedback(undefined);
    try {
      const folders = projectFolders(item);
      const needsFolderSet = folders.length > 1 || folders[0] !== (item.working_directory ?? undefined);
      const updated = await client.setProjectArchived(item.id, archived, item.working_directory, needsFolderSet ? folders : undefined);
      setProjects(items => items?.map(item => item.id === updated.id ? updated : item));
      if (archived && item.id === activeProjectId) onProjectSelected(undefined);
      setArchiveReview(undefined);
      setArchiveFeedback({ text: archived ? `Archived ${updated.title}.` : `Restored ${updated.title}.` });
      requestAnimationFrame(() => {
        if (!navigationContainer?.isConnected
          || (!archived && document.activeElement !== origin && document.activeElement !== document.body)) return;
        const target = archived ? archiveToggle.current
          : [...navigationContainer.querySelectorAll<HTMLButtonElement>(".project-navigation-item")]
            .find(button => button.dataset.projectId === updated.id);
        if (target?.getClientRects().length) target.focus({ preventScroll: true });
      });
    } finally {
      changingArchive.current = false;
      setArchiveBusy(false);
      setRefresh(value => value + 1);
    }
  }

  function closeArchiveReview() {
    const origin = archiveReview?.origin;
    setArchiveReview(undefined);
    requestAnimationFrame(() => { if (origin?.isConnected) origin.focus({ preventScroll: true }); });
  }

  const menuScope = projectMenu && activity ? projectActivityScope(projectMenu.project, activity.routes) : undefined;
  const menuFolders = projectFolders(projectMenu?.project);

  async function changeFolder(item: Project, directory: string, action: "link" | "replace" | "unlink") {
    const updated = await (action === "link" ? client.addProjectFolder(item.id, directory)
      : action === "replace" ? client.setProjectDirectory(item.id, directory)
        : client.removeProjectFolder(item.id, directory));
    ++archiveRevision.current; // Ignore an older list received while the folder was changing.
    setProjects(items => items?.map(item => item.id === updated.id ? updated : item));
    if (item.id === activeProjectId) {
      onProjectSelected(updated);
      detailProps.onProjectFilesChanged();
    }
    setRefresh(value => value + 1);
    return updated;
  }

  async function chooseNewProjectFolder() {
    setChoosingFolder(true);
    setCreationError("");
    try {
      const directory = await client.chooseProjectDirectory();
      if (directory) setNewProjectDirectory(directory);
    } catch (reason) {
      setCreationError(explain(reason));
    } finally {
      setChoosingFolder(false);
    }
  }

  return <>
    {navigationContainer && createPortal(<>
      <SidebarSectionHeader title="Projects" icon={<FolderKanban aria-hidden />} count={activeProjects?.length}>
        <button type="button" className="icon-btn" title="Review project activity" aria-label="Review project activity"
          onClick={event => onReviewActivity(event.currentTarget)}><Activity aria-hidden="true" /></button>
        <button type="button" className="icon-btn" disabled={choosingFolder} title="New project" aria-label="New project"
          onClick={() => void chooseNewProjectFolder()}><Plus /></button>
      </SidebarSectionHeader>
      <nav className="sidebar-section-contents" aria-label="Project list">
      {creationError && <p className="project-navigation-message project-error" role="alert">{creationError}</p>}
      {error && <p className="project-navigation-message project-error" role="alert">{error}</p>}
      {actionError && actionError.project !== project?.id && <p className="project-navigation-message project-error" role="alert">{actionError.message}</p>}
      {archiveFeedback && <p className={`project-navigation-message${archiveFeedback.error ? " project-error" : ""}`}
        role={archiveFeedback.error ? "alert" : "status"}>{archiveFeedback.text}</p>}
      {!projects && !error && <p className="project-navigation-message" role="status">Loading projects…</p>}
      {!!activeProjects?.length && <ul className="project-list">
        {activeProjects.map(item => <li key={item.id} className="project-navigation-row">
          <button type="button" className="project-navigation-item" aria-current={item.id === activeProjectId ? "true" : undefined}
            data-project-id={item.id}
            aria-label={`Open project ${item.title}`} aria-describedby={`${projectLabelId}-${item.id}`}
            title={item.working_directory ?? undefined} onClick={() => onProjectOpen(item)}
            {...contextMenuTrigger(anchor => setProjectMenu({ project: item, anchor }))}>
            <FolderOpen aria-hidden />
            <strong>{item.title}</strong>
          </button>
          <small className="project-navigation-path" id={`${projectLabelId}-${item.id}`}>{projectFolderLabel(item)}</small>
          <button type="button" className="icon-btn project-navigation-menu" aria-label={`Actions for ${item.title}`}
            aria-haspopup="menu" title={`Actions for ${item.title}`}
            onClick={event => {
              const { right, bottom } = event.currentTarget.getBoundingClientRect();
              setProjectMenu({ project: item, anchor: { trigger: event.currentTarget, x: right, y: bottom } });
            }}><MoreHorizontal aria-hidden="true" /></button>
        </li>)}
      </ul>}
      {activeProjects?.length === 0 && <p className="small-empty">{archivedProjects.length ? "No active projects." : "No projects yet."}</p>}
      {!!archivedProjects.length && <div className="project-archive">
        <button ref={archiveToggle} type="button" className="project-archive-toggle"
          aria-expanded={archivedOpen} aria-controls={archiveListId} onClick={() => setArchivedOpen(open => !open)}>
          <ChevronRight className="project-archive-chevron" aria-hidden="true" />
          <strong>Archived projects</strong> <span>{archivedProjects.length}</span>
        </button>
        <ul id={archiveListId} className="project-list" hidden={!archivedOpen}>
          {archivedProjects.map(item => <li key={item.id} className="project-archive-row">
            <strong title={item.title}>{item.title}</strong>
            <div className="project-archive-actions">
              <button type="button" aria-label={`View activity history for ${item.title}`}
                onClick={event => onOpenActivity(projectHistoryScope(item, undefined), event.currentTarget)}>
                <History aria-hidden="true" /> History
              </button>
              <button type="button" aria-label={`Restore ${item.title}`} disabled={archiveBusy}
                onClick={event => void changeProjectArchive(item, false, event.currentTarget)
                  .catch(reason => setArchiveFeedback({ text: explain(reason), error: true }))}>
                <ArchiveRestore aria-hidden="true" /> Restore
              </button>
            </div>
          </li>)}
        </ul>
      </div>}
      </nav>
    </>, navigationContainer)}
    {projectMenu && <ContextMenu label={`Actions for ${projectMenu.project.title}`} anchor={projectMenu.anchor} onClose={closeProjectMenu}
      groups={[
        { items: [
          { label: "Open project", icon: <FolderKanban />, select: () => onProjectOpen(projectMenu.project) },
          { label: "Open working folder", icon: <FolderOpen />, disabled: !menuFolders.length,
            select: () => {
              void client.openProjectDirectory(projectMenu.project.id).catch(reason => setError(explain(reason)));
            } },
        ] },
        { items: [
          { label: menuFolders.length === 1 && menuScope?.kind === "inherited" ? "View parent folder history" : "View activity history", icon: <History />,
            disabled: !activity || !!activityError, select: () => onOpenActivity(projectHistoryScope(projectMenu.project, menuFolders.length === 1 ? menuScope : undefined), projectMenu.anchor.trigger) },
          ...(menuFolders.length !== 1 ? [] : menuScope?.kind === "owned" ? [{
            label: "Stop recording activity", icon: <Square />, disabled: activityBusy || !!activityError,
            select: () => void stopProject(projectMenu.project, menuFolders[0]),
          }] : [{
            label: "Record activity…", icon: <Activity />, disabled: activityBusy || !!activityError || menuScope?.kind !== "off",
            select: () => reviewProject(projectMenu.project, menuFolders[0], projectMenu.anchor.trigger),
          }]),
        ] },
        { items: [{ label: "Archive project…", icon: <Archive />, disabled: archiveBusy,
          select: () => setArchiveReview({ project: projectMenu.project, origin: projectMenu.anchor.trigger }) }] },
        { items: [{ label: "Remove project", icon: <Trash2 />, danger: true, select: () => onRemoveProject(projectMenu.project) }] },
      ]} />}
    <section className="projects-workspace" aria-label={project ? "Project overview" : "Projects"} hidden={!visible}>
      {project ? <ProjectDetail key={project.id} project={project} refresh={refresh} projectsRevision={projectsRevision} handoff={handoff}
        onFolderChange={(directory, action) => changeFolder(project, directory, action).then(() => {})} {...detailProps}
        activityPanel={<ProjectActivity project={project} status={activity} statusError={activityError}
          actionError={actionError?.project === project.id ? actionError.message : ""} busy={activityBusy}
          onReview={(folder, origin) => reviewProject(project, folder, origin)} onStop={folder => void stopProject(project, folder)}
          onOpen={onOpenActivity} onSetupCodex={onSetupCodex} />} />
        : <div className="project-selection-prompt">
          <FolderKanban aria-hidden="true" />
          <h1>{activeProjects?.length === 0 && !archivedProjects.length ? "Start a project" : "Projects"}</h1>
          <p>{!projects && !error ? "Loading projects…"
            : activeProjects?.length === 0 && !archivedProjects.length
              ? "Link a folder you already use. Its files stay in place, and recording stays off until you approve it."
              : activeProjects?.length === 0 ? "Start a new project or restore one from the archive."
                : "Open a project from the sidebar to read its records or browse its working folders."}</p>
          {activeProjects?.length === 0 && <div className="project-actions">
            <button type="button" className="button button-primary" disabled={choosingFolder} onClick={() => void chooseNewProjectFolder()}>
              <FolderOpen aria-hidden="true" /> {choosingFolder ? "Choosing folder…" : "Choose a working folder"}
            </button>
            {!!archivedProjects.length && <button type="button" className="button button-outline" onClick={() => {
              setArchivedOpen(true);
              archiveToggle.current?.focus();
            }}>Show archived projects</button>}
          </div>}
        </div>
      }
    </section>
    {newProjectDirectory !== undefined && navigationContainer && <ProjectForm initialDirectory={newProjectDirectory}
      onUseExisting={async (project, folder) => {
        const updated = projectFolders(project).includes(folder) ? project : await changeFolder(project, folder, "link");
        setNewProjectDirectory(undefined);
        onProjectOpen(updated);
      }}
      onCancel={() => setNewProjectDirectory(undefined)} onSave={async (title, brief, directory) => {
      const created = await client.createProject(title, brief, directory);
      setProjects(previous => [...(previous ?? []).filter(item => item.id !== created.id), created]);
      setNewProjectDirectory(undefined);
      setRefresh(value => value + 1);
      onProjectOpen(created);
    }} />}
    {approval && activity && <ProjectDialog label={`Record activity for ${approval.project.title}?`}
      submitLabel="Allow recording" onCancel={closeApproval} submitDisabled={!!activityError || activityBusy}
      onSubmit={async () => {
        await changeActivity({ action: "link_project", value: approval.project.id, expectedFolder: approval.folder });
        closeApproval();
      }}>
      <div className="project-activity-review">
        <p>Folder: <code>{approval.folder}</code></p>
        <ActivityDisclosure status={activity} />
      </div>
    </ProjectDialog>}
    {archiveReview && <ProjectDialog label={`Archive ${archiveReview.project.title}?`}
      submitLabel="Archive project" onCancel={closeArchiveReview} submitDisabled={archiveBusy}
      onSubmit={() => changeProjectArchive(archiveReview.project, true)}>
      <div className="project-activity-review">
        {projectFolders(archiveReview.project).map(folder => <p key={folder}>Folder: <code>{folder}</code></p>)}
        <p>Move this project out of the active list. Your files, links, decisions, iterations and recorded activity stay intact.</p>
        <p>Stops recording approved through this project on this device. Separate folder approvals, including a parent folder, and recording on other devices are unchanged.</p>
        <p>Restore it from Archived projects at any time. Restoring it does not turn recording back on.</p>
      </div>
    </ProjectDialog>}
  </>;
}

const recordedTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

type ProjectActivityProps = {
  project: Project;
  status?: JournalStatus;
  statusError: string;
  actionError: string;
  busy: boolean;
  onOpen: (scope: HistoryScope, origin?: HTMLElement) => void;
  onReview: (folder: string, origin: HTMLElement) => void;
  onStop: (folder: string) => void;
  onSetupCodex: (origin?: HTMLElement) => void;
};

function ProjectActivity(props: ProjectActivityProps) {
  const { project, status, statusError, actionError, onOpen } = props;
  const folders = projectFolders(project);
  const multiple = folders.length > 1;
  return <section className="project-activity" aria-label="Project activity" data-project-id={project.id}>
    <div className="project-view-heading">
      <div><h2>Activity</h2><p className="project-intro">Review recording permission and open the activity already captured for this project.</p></div>
      {multiple && <button type="button" className="button button-outline" disabled={!status || !!statusError}
        onClick={event => onOpen(projectHistoryScope(project, undefined), event.currentTarget)}>
        <History aria-hidden="true" /> View project history
      </button>}
    </div>
    {statusError || actionError ? <p className="project-error" role="alert">{actionError || statusError}</p> : null}
    {(folders.length ? folders : [undefined]).map(folder =>
      <FolderRecording key={folder ?? ""} {...props} folder={folder} multiple={multiple} />)}
    {multiple && <p className="project-activity-destination">Recording permission is separate for each folder. Recorded activity shares one project history.</p>}
  </section>;
}

function FolderRecording({ project, status, statusError, busy, onOpen, onReview, onStop, onSetupCodex, folder, multiple }: ProjectActivityProps & {
  folder?: string;
  multiple: boolean;
}) {
  const scope = status ? projectActivityScope(project, status.routes, folder) : undefined;
  const state = status && scope ? projectRecording(status, scope) : undefined;
  const time = state?.at == null ? undefined : new Date(state.at);
  const recordedAt = time && Number.isFinite(time.getTime()) ? time : undefined;
  const block = !scope ? "" : scope.kind === "unlinked" ? "Link a working folder to allow recording."
    : scope.kind === "excluded" ? `This folder is excluded by ${scope.route.path}.`
      : scope.kind === "inherited" ? `Recording is managed by the parent folder ${scope.route.path}. Its history includes the parent’s other activity.`
        : scope.kind === "manual" ? "This folder already has a separate approval. Manage it under Advanced folder permissions in Activity settings."
          : scope.kind === "overlap" ? `A subfolder already has its own approval: ${scope.route.path}. Approvals cannot overlap.` : "";

  return <div className="project-activity-folder">
    <div className="project-activity-header">
      <div className="project-activity-heading">
        {multiple ? <><FolderOpen aria-hidden="true" /><code title={folder}>{folder}</code></> : <strong>Recording</strong>}
        <span className="project-activity-state" data-tone={statusError ? "caution" : state?.tone} role="status">
          {statusError ? "Unavailable" : scope?.kind === "excluded" ? "Excluded" : scope?.kind === "unlinked" ? "No folder linked"
            : multiple && state?.label === "Last recorded" ? "Recording enabled" : state?.label ?? "Checking…"}
          {!multiple && recordedAt && <> <time dateTime={recordedAt.toISOString()}>{recordedTime.format(recordedAt)}</time></>}
        </span>
      </div>
      <div className="project-actions">
        {folder && (scope?.kind === "off" || scope?.kind === "owned") && <button type="button" className="button button-outline"
          data-activity-toggle disabled={busy || !!statusError}
          onClick={event => scope.kind === "owned" ? onStop(folder) : onReview(folder, event.currentTarget)}>
          {scope.kind === "owned" ? "Stop recording" : "Record activity…"}
        </button>}
        {state?.label === "Setup needed" && <button type="button" className="button button-outline" disabled={busy || !!statusError}
          onClick={event => onSetupCodex(event.currentTarget)}>{status?.claude?.detected ? "Set up an assistant" : "Set up Codex"}</button>}
        {(!multiple || scope?.kind === "inherited" || scope?.kind === "manual") && <button type="button" className="button button-outline" disabled={!scope || !!statusError}
          onClick={event => onOpen(projectHistoryScope(project, scope), event.currentTarget)}>
          <History aria-hidden="true" />{scope?.kind === "inherited" ? "View parent folder history" : "View history"}
        </button>}
      </div>
    </div>
    {block && <p>{block}</p>}
    {folder && scope?.kind === "off" && <p>Recording is off. Review what will be captured and where it will go before allowing it.</p>}
    {state?.label === "Setup needed" && <p>Recording is allowed for this folder. Set up an assistant once for this device to start capturing its activity.</p>}
    {state?.label === "Waiting for first activity" && <p>Start a new session in an approved folder with an enabled assistant. The status changes when activity is recorded.</p>}
    {status && scope && state?.label !== "Off" && <p className="project-activity-destination"><ActivityDestination status={status} />
      {status.delivery === "connected" && !status.receive_only && " Confirmation and backup are separate from recording."}
    </p>}
  </div>;
}

type FolderChange = (path: string, action: "link" | "replace" | "unlink") => Promise<void>;

function ProjectDetail({ project, visible, refresh, projectsRevision, projectFilesRevision, onFolderChange, onOpenPdf, onOpenDocument, onDocumentMenu, activityPanel, handoff,
  onRegisterFiles, onRegisterPaths, onProjectFilesChanged }: ProjectPanelsProps & {
  project: Project;
  refresh: number;
  projectsRevision: number;
  activityPanel: ReactNode;
  handoff?: HandoffDestination;
  onFolderChange: FolderChange;
}) {
  const projectId = project.id;
  const [recordRefresh, setRecordRefresh] = useState(0);
  const [error, setError] = useState("");
  const [listError, setListError] = useState("");
  const [detailError, setDetailError] = useState("");
  const [records, setRecords] = useState<ProjectRecord[]>();
  const [offset, setOffset] = useState(0);
  const [query, setQuery] = useState("");
  const [revision, setRevision] = useState("");
  const [criteria, setCriteria] = useState<Criteria>();
  const [view, setView] = useState<ProjectPage>("records");
  const [missing, setMissing] = useState(false);
  const [selected, setSelected] = useState<Selection>();
  const [detail, setDetail] = useState<{ record: ProjectRecord; versions: ProjectRecord[] }>();
  const [draft, setDraft] = useState<Draft>();
  const [recordFeedback, setRecordFeedback] = useState("");
  const [repositories, setRepositories] = useState<{ projectId: string; folderKey: string; items: GitRepository[] }>();
  const [linkOpen, setLinkOpen] = useState(false);
  const [showGit, setShowGit] = useState<string>();
  const viewId = useId();
  const pages = projectPages.filter(item => item.id !== "handoff" || handoff);
  const activeView = view === "handoff" && !handoff ? "records" : view;
  const scroll = useRef<HTMLDivElement>(null);
  const viewScroll = useRef<Partial<Record<ProjectPage, number>>>({});
  const recordRegion = useRef<HTMLElement>(null);
  const restoreVersionFocus = useRef(false);
  const folders = projectFolders(project);
  const folderKey = JSON.stringify(folders);
  const availableRepositories = repositories?.projectId === projectId && repositories.folderKey === folderKey
    ? repositories.items : undefined;
  const linked = availableRepositories ?? [];
  const localRepositories = linked.filter(repository => repository.working_directory === true);
  const otherRepositories = linked.filter(repository => repository.working_directory !== true);
  const longBrief = project.brief.length > 220 || project.brief.split("\n", 4).length > 2;

  useLayoutEffect(() => {
    if (scroll.current) scroll.current.scrollTop = viewScroll.current[activeView] ?? 0;
  }, [activeView]);

  useEffect(() => {
    if (!visible || !projectId) return;
    let active = true;
    setError("");
    projectGit.repositories(projectId).then(items => {
      if (active) setRepositories({ projectId, folderKey, items });
    }).catch(error => {
      if (active) {
        setRepositories({ projectId, folderKey, items: [] });
        setError(explain(error));
      }
    });
    return () => { active = false; };
  }, [visible, projectId, folderKey, refresh, recordRefresh]);

  useEffect(() => {
    if (!visible || !projectId) return;
    let active = true;
    setRecords(undefined);
    setMissing(false);
    setListError("");
    const loading = criteria
      ? client.getProjectContext(projectId, criteria.query, criteria.revision, pageSize)
      : client.listProjectRecords(projectId, offset, pageSize).then(records => ({ records, missing: false }));
    loading.then(result => {
      if (active) {
        setRecords(result.records);
        setMissing(result.missing);
        if (criteria && result.records[0]) {
          setSelected(current => result.records.some(record => record.id === current?.id
            && record.version_id === current.version) ? current
            : { id: result.records[0].id, version: result.records[0].version_id });
        } else if (result.records[0]) {
          setSelected(current => current ?? { id: result.records[0].id, version: null });
        }
      }
    }).catch(error => { if (active) setListError(explain(error)); });
    return () => { active = false; };
  }, [visible, projectId, criteria, offset, refresh, recordRefresh]);

  useEffect(() => {
    if (!visible || !projectId || !selected) return;
    let active = true;
    setDetail(undefined);
    setDetailError("");
    Promise.all([
      client.getProjectRecord(projectId, selected.id, selected.version),
      client.listProjectRecordVersions(projectId, selected.id),
    ]).then(([record, versions]) => {
      if (active) setDetail({ record, versions });
    }).catch(error => { if (active) setDetailError(explain(error)); });
    return () => { active = false; };
  }, [visible, projectId, selected, refresh, recordRefresh]);

  useEffect(() => {
    if (!restoreVersionFocus.current || (!detail && !detailError)) return;
    restoreVersionFocus.current = false;
    if (!visible || activeView !== "records" || document.activeElement !== document.body) return;
    const metadata = recordRegion.current?.querySelector<HTMLDetailsElement>(".project-record-metadata");
    if (metadata) metadata.open = true;
    recordRegion.current?.querySelector<HTMLElement>("[data-record-focus]")?.focus({ preventScroll: true });
  }, [detail, detailError, visible, activeView]);

  function selectRecord(id: string, version: string | null = null) {
    setDetail(undefined);
    setSelected({ id, version });
  }

  function editRecord(next: Draft) {
    setRecordFeedback("");
    setDraft(next);
  }

  function clearSearch() {
    setQuery("");
    setRevision("");
    setCriteria(undefined);
    setRecords(undefined);
    setOffset(0);
    setRecordRefresh(value => value + 1);
  }

  function submitSearch(event: FormEvent) {
    event.preventDefault();
    if (!query.trim() && !revision.trim()) {
      clearSearch();
      return;
    }
    setSelected(undefined);
    setDetail(undefined);
    setCriteria({ query: query.trim(), revision: revision.trim() || null });
  }

  function chooseView(page: ProjectPage) {
    if (activeView === page) return;
    if (scroll.current) viewScroll.current[activeView] = scroll.current.scrollTop;
    setView(page);
  }

  function tabKey(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const next = event.key === "Home" ? 0 : event.key === "End" ? pages.length - 1
      : event.key === "ArrowRight" ? (index + 1) % pages.length
        : event.key === "ArrowLeft" ? (index + pages.length - 1) % pages.length : -1;
    if (next < 0) return;
    event.preventDefault();
    const buttons = event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>('[role="tab"]');
    chooseView(pages[next].id);
    buttons?.[next].focus({ preventScroll: true });
  }

  const showingRecords = Boolean(selected || detail || records?.length || (!criteria && offset > 0));
  return <>
    <header className="project-toolbar">
      <div className="project-identity">
        <h1>{project.title}</h1>
        {project.brief && !longBrief && <p className="project-summary project-text">{project.brief}</p>}
      </div>
      <div className="project-tabs" role="tablist" aria-label="Project sections">
        {pages.map(({ id, label, icon: Icon }, index) => <button key={id} type="button"
          id={`${viewId}-${id}-tab`} role="tab" aria-selected={activeView === id} aria-controls={`${viewId}-${id}`}
          tabIndex={activeView === id ? 0 : -1} onClick={() => chooseView(id)} onKeyDown={event => tabKey(event, index)}>
          <Icon aria-hidden="true" /><span>{label}</span>
        </button>)}
      </div>
    </header>
    <div className="projects-scroll" ref={scroll}>
      <section className="project-view" id={`${viewId}-records`} role="tabpanel"
        aria-labelledby={`${viewId}-records-tab`} hidden={activeView !== "records"}>
        {longBrief && <details className="project-brief project-record-metadata">
          <summary><ChevronRight aria-hidden="true" /> Project brief</summary>
          <p className="project-text">{project.brief}</p>
        </details>}
        <div className="project-view-heading">
          <div>
            <h2>Project history</h2>
            <p className="project-intro">Decisions, iterations and the evidence behind them.</p>
          </div>
          <div className="project-actions">
            <button type="button" className="button button-outline" onClick={() => editRecord({ kind: "iteration" })}><Plus /> New iteration</button>
            <button type="button" className="button button-primary" onClick={() => editRecord({ kind: "decision" })}><Plus /> New decision</button>
          </div>
        </div>
        {recordFeedback && <p className="project-save-feedback" role="status">{recordFeedback}</p>}
        <form className="project-search" role="search" aria-label="Project context" onSubmit={submitSearch}>
          <label>
            <span>Find context</span>
            <input value={query} onChange={event => setQuery(event.target.value)} placeholder="Code path, issue, or behavior" />
          </label>
          <button type="submit" className="button button-outline"><Search /> Find context</button>
          {criteria && <button type="button" className="icon-btn" aria-label="Clear project search" title="Clear project search" onClick={clearSearch}><X /></button>}
          <details className="project-search-filter">
            <summary><ListFilter aria-hidden="true" /><span>{revision ? `Revision: ${revision}` : "Filter by revision"}</span><ChevronDown aria-hidden="true" /></summary>
            <label>
              <span>Revision (optional)</span>
              <input value={revision} onChange={event => setRevision(event.target.value)} placeholder="Commit or release" />
            </label>
          </details>
        </form>
        {criteria && records && !listError && <p className="project-search-status" role="status">
          {criteria.query ? <>Search: <strong>{criteria.query}</strong></> : "Search by revision"}
          {criteria.revision && <> · Revision: <code>{criteria.revision}</code></>}
        </p>}
        {listError && <div className="project-list-empty">
          <p className="project-error" role="alert">{listError}</p>
          <button type="button" className="button button-outline" onClick={() => setRecordRefresh(value => value + 1)}>Retry records</button>
        </div>}
        {!records && !listError && <p className="project-loading" role="status">Loading records…</p>}
        {records?.length === 0 && !showingRecords && <div className="project-list-empty">
          {criteria ? <Search aria-hidden="true" /> : <BookOpen aria-hidden="true" />}
          <h3>{criteria ? "No matching records" : "No decisions or iterations recorded yet."}</h3>
          <p>{criteria ? "Try a different query or remove the revision filter." : "Record what changed and why. Add references to the files, evidence or earlier decisions that support it."}</p>
          {criteria && <button type="button" className="button button-outline" onClick={clearSearch}>Clear search</button>}
        </div>}
        {showingRecords && <div className="project-records">
          <section className="project-record-index" aria-label={criteria ? "Context results" : "Project records"}>
            <h3>{criteria ? "Context results" : "Records"}</h3>
            {records?.length === 0 && <p className="project-empty">No records on this page.</p>}
            {missing && <p className="project-empty">The records contain no matching rationale.</p>}
            <ul className="project-record-list">
              {records?.map(record => <li key={record.version_id}>
                <button type="button" className="project-record-item" aria-pressed={selected?.id === record.id
                  && (selected.version === null || selected.version === record.version_id)}
                  onClick={() => selectRecord(record.id, criteria ? record.version_id : null)}>
                  <FileText aria-hidden="true" />
                  <span><strong>{record.title}</strong>
                    <small>{recordKindLabels[record.kind]} · {statusLabels[record.status]}{record.revision ? ` · ${record.revision}` : ""}</small>
                  </span>
                </button>
              </li>)}
            </ul>
            {!criteria && records && (offset > 0 || records.length === pageSize) && <div className="project-pagination">
              <button type="button" className="icon-btn" aria-label="Previous records" disabled={offset === 0} onClick={() => setOffset(value => value - pageSize)}><ChevronLeft /></button>
              <span>Page {offset / pageSize + 1}</span>
              <button type="button" className="icon-btn" aria-label="Next records" disabled={records.length < pageSize} onClick={() => setOffset(value => value + pageSize)}><ChevronRight /></button>
            </div>}
          </section>
          <section ref={recordRegion} className="project-record-detail" aria-label="Record details">
            {detailError && <div>
              <p className="project-error" role="alert">{detailError}</p>
              {selected && <button type="button" data-record-focus className="button button-outline" onClick={() => selectRecord(selected.id, selected.version)}>Retry record</button>}
            </div>}
            {!detail && !detailError && <p className="project-empty" role={selected ? "status" : undefined}>
              {selected ? "Loading record…" : "Select a record to see its rationale and evidence."}</p>}
            {detail && <RecordDetail record={detail.record} versions={detail.versions} selectedVersion={selected?.version}
              onVersion={version => {
                restoreVersionFocus.current = true;
                selectRecord(detail.record.id, version);
              }} onOpenRecord={selectRecord} onOpenPdf={onOpenPdf} onOpenGit={setShowGit}
              onEdit={() => editRecord({ kind: detail.record.kind, record: detail.record })} />}
          </section>
        </div>}
      </section>
      <section className="project-view" id={`${viewId}-files`} role="tabpanel"
        aria-labelledby={`${viewId}-files-tab`} hidden={activeView !== "files"}>
        <div className="project-view-heading"><div>
          <h2>Project files</h2><p className="project-intro">Working folders show what’s on disk. Registered files show what’s in the library for this project.</p>
        </div></div>
        <ProjectFiles project={project} visible={visible && activeView === "files"} revision={projectFilesRevision}
          localRepositories={localRepositories} refresh={refresh + recordRefresh} onFolderChange={onFolderChange}
          onRegister={() => onRegisterFiles(project)} onRegisterPaths={onRegisterPaths}
          onOpenDocument={document => onOpenDocument(document, project)} onDocumentMenu={onDocumentMenu}
          onFilesChanged={onProjectFilesChanged} />
        {(error || otherRepositories.length > 0 || ((!folders.length || availableRepositories !== undefined) && !localRepositories.length)) &&
          <section className="project-file-section" aria-label="Git repositories">
            <div className="project-files-heading"><h3>Git repositories</h3>
              {(!folders.length || availableRepositories !== undefined) && !localRepositories.length &&
                <button type="button" className="button button-outline" onClick={() => setLinkOpen(true)}><GitBranch /> Link Git repository</button>}
            </div>
            {error && <p className="project-error" role="alert">{error}</p>}
            {otherRepositories.length > 0 && <ul className="project-git-repositories">
              {otherRepositories.map(repo => <li key={repo.id}><GitBranch aria-hidden="true" /><code>{repo.path}</code></li>)}
            </ul>}
            {!error && otherRepositories.length === 0 && <p className="project-empty">Optional. Link a repository to retain specific commits or source lines as evidence.</p>}
          </section>}
      </section>
      <section className="project-view" id={`${viewId}-activity`} role="tabpanel"
        aria-labelledby={`${viewId}-activity-tab`} hidden={activeView !== "activity"}>{activityPanel}</section>
      {handoff && <section className="project-view" id={`${viewId}-handoff`} role="tabpanel"
        aria-labelledby={`${viewId}-handoff-tab`} hidden={activeView !== "handoff"}>
        <div className="project-view-heading"><div>
          <h2>Handoff</h2><p className="project-intro">Compare this project with the workspace before someone else takes over.</p>
        </div></div>
        <Suspense fallback={<p role="status">Loading handoff tools…</p>}>
          <ProjectHandoff key={JSON.stringify([handoff.server, handoff.workspace, handoff.origin, handoff.canPublish])}
            project={project.id} destination={handoff} revision={`${refresh}:${projectsRevision}:${recordRefresh}`} />
        </Suspense>
      </section>}
    </div>
    {linkOpen && <ProjectDialog label="Link Git repository" submitLabel="Link repository" onCancel={() => setLinkOpen(false)}
      onSubmit={async data => {
        await projectGit.link(project.id, field(data, "path"));
        setLinkOpen(false);
        setRecordRefresh(value => value + 1);
      }}>
      <label>Existing repository path<input name="path" autoFocus required placeholder="/absolute/path/to/repository" /></label>
    </ProjectDialog>}
    {showGit && <GitEvidenceDialog projectId={project.id} reference={showGit} onClose={() => setShowGit(undefined)} />}
    {draft && <RecordForm draft={draft} records={records ?? []} repositories={linked} projectId={project.id}
      onCancel={() => setDraft(undefined)}
      onSave={async (input, actor) => {
        const created = await client.recordProject(project.id, draft.kind, input, actor);
        setRecordFeedback(draft.record ? "New version saved." : `${recordKindLabels[draft.kind]} saved.`);
        setDraft(undefined);
        clearSearch();
        selectRecord(created.id);
      }} />}
  </>;
}

function ProjectFiles({ project, visible, revision, refresh, localRepositories, onFolderChange, onRegister,
  onRegisterPaths, onOpenDocument, onDocumentMenu, onFilesChanged }: {
  project: Project;
  visible: boolean;
  revision: number;
  refresh: number;
  localRepositories: GitRepository[];
  onFolderChange: FolderChange;
  onRegister: () => Promise<void>;
  onRegisterPaths: () => void;
  onOpenDocument: (document: Document) => void;
  onDocumentMenu: (document: Document, anchor: MenuAnchor) => void;
  onFilesChanged: () => void;
}) {
  const [fileSet, setFileSet] = useState<{ folderKey: string; documents: Document[] }>();
  const [error, setError] = useState("");
  const [loadingError, setLoadingError] = useState("");
  const [directoryDialog, setDirectoryDialog] = useState<"link" | "replace">();
  const [unlinkFolder, setUnlinkFolder] = useState<string>();
  const [attachOpen, setAttachOpen] = useState(false);
  const [registering, setRegistering] = useState(false);
  const folders = projectFolders(project);
  const folderKey = JSON.stringify(folders);
  const documents = fileSet?.folderKey === folderKey ? fileSet.documents : undefined;

  useEffect(() => {
    if (!visible) return;
    let active = true;
    setLoadingError("");
    client.listProjectDocuments(project.id).then(items => {
      if (active) setFileSet({ folderKey, documents: items });
    }).catch(reason => {
      if (active) setLoadingError(explain(reason));
    });
    return () => { active = false; };
  }, [visible, project.id, folderKey, revision, refresh]);

  function act(action: () => Promise<void>) {
    setError("");
    void action().catch(reason => setError(explain(reason)));
  }

  return <div className="project-files">
    {(error || loadingError) && <p className="project-error" role="alert">{error || loadingError}</p>}
    <section className="project-file-section" aria-label="Registered files">
      <div className="project-files-heading">
        <h3>Registered files{documents ? <span> {documents.length}</span> : ""}</h3>
        <button type="button" className="button button-primary" disabled={registering} onClick={() => act(async () => {
          setRegistering(true);
          try { await onRegister(); } finally { setRegistering(false); }
        })}><Plus aria-hidden="true" /> {registering ? "Registering…" : "Register files"}</button>
      </div>
      {!documents && !loadingError && <p className="project-empty" role="status">Loading registered files…</p>}
      {documents?.length === 0 && <p className="project-empty">{folders.length
        ? "Open a supported file in the folder tree to register it."
        : "Register files or attach documents already in your workspace."}</p>}
      {!!documents?.length && <ul className="project-file-list">
        {documents.map(document => {
          const memberRoot = folders.find(folder => relativePath(document.source_path, folder) !== null);
          const relative = relativePath(document.source_path, memberRoot ?? null);
          const description = folders.length > 1 && relative !== null && memberRoot
            ? `${folderTitle(memberRoot)}/${relative}` : relative ?? document.source_path ?? "Workspace document";
          const detachLabel = `Remove ${document.title} from project`;
          return <li key={document.id}>
            <button type="button" className="project-file" title={document.source_path ?? document.title}
              onClick={() => onOpenDocument(document)} {...contextMenuTrigger(anchor => onDocumentMenu(document, anchor))}>
              <FileText aria-hidden />
              <span><strong>{document.title}</strong><small>{description}</small></span>
            </button>
            {relative === null && <button type="button" className="icon-btn" aria-label={detachLabel} title={detachLabel}
              onClick={() => act(async () => {
                await client.setProjectDocument(project.id, document.id, false);
                onFilesChanged();
              })}><Unlink2 aria-hidden="true" /></button>}
          </li>;
        })}
      </ul>}
      <details className="project-file-options">
        <summary><ChevronRight aria-hidden="true" /> Add by path or from your library</summary>
        <div className="project-actions">
          <button type="button" className="button button-outline" disabled={!documents}
            onClick={() => setAttachOpen(true)}><Link2 aria-hidden="true" /> Attach registered file</button>
          <button type="button" className="button button-outline" disabled={registering} onClick={onRegisterPaths}>
            Register paths
          </button>
        </div>
      </details>
    </section>
    <section className="project-file-section project-folders" aria-label="Working folders">
      <div className="project-files-heading">
        <h3>Working folders <span>{folders.length}</span></h3>
        <button type="button" className="button button-outline" onClick={() => setDirectoryDialog("link")}>
          <Plus /> {folders.length ? "Link another folder" : "Link folder"}
        </button>
      </div>
      {!folders.length && <p className="project-empty">Link an existing folder on this device to browse its files.</p>}
      {folders.map(folder => <div className="project-files-location" key={folder}>
        <FolderOpen aria-hidden />
        <div>
          <code>{folder}</code>
          {localRepositories.some(repo => repo.path === folder)
            && <p className="project-working-repository"><GitBranch aria-hidden /> Git repository</p>}
        </div>
        <div className="project-actions">
          <button type="button" className="button button-outline" aria-label={folders.length === 1 ? "Open folder" : `Open folder ${folder}`}
            onClick={() => act(() => client.openProjectDirectory(project.id, folder))}>Open folder</button>
          {project.working_directory === folder && <button type="button" className="button button-outline" onClick={() => setDirectoryDialog("replace")}>
            Change folder
          </button>}
          <button type="button" className="icon-btn" title="Unlink folder" aria-label={folders.length === 1 ? "Unlink folder" : `Unlink folder ${folder}`}
            onClick={() => setUnlinkFolder(folder)}><Unlink2 /></button>
        </div>
      </div>)}
    </section>
    {directoryDialog && <DirectoryDialog directory={directoryDialog === "replace" ? project.working_directory : null}
      onCancel={() => setDirectoryDialog(undefined)} onSave={async path => {
      await onFolderChange(path, directoryDialog);
      setDirectoryDialog(undefined);
    }} />}
    {unlinkFolder && <ProjectDialog label="Unlink working folder?" submitLabel="Unlink folder" onCancel={() => setUnlinkFolder(undefined)}
      onSubmit={async () => {
        await onFolderChange(unlinkFolder, "unlink");
        setUnlinkFolder(undefined);
      }}>
      <p><code>{unlinkFolder}</code></p>
      <p className="project-empty">Stops recording approved through this project for this folder only. Files and recorded activity stay.</p>
    </ProjectDialog>}
    {attachOpen && documents && <AttachProjectFile documents={documents} onCancel={() => setAttachOpen(false)}
      onAttach={async documentId => {
        await client.setProjectDocument(project.id, documentId, true);
        setAttachOpen(false);
        onFilesChanged();
      }} />}
  </div>;
}

function relativePath(path: string | null, root: string | null): string | null {
  if (!path || !root) return null;
  const separator = root.startsWith("/") ? "/" : "\\";
  const prefix = root.endsWith(separator) ? root : root + separator;
  return path.startsWith(prefix) ? path.slice(prefix.length) : null;
}

function AttachProjectFile({ documents, onCancel, onAttach }: {
  documents: Document[];
  onCancel: () => void;
  onAttach: (documentId: string) => Promise<void>;
}) {
  const [available, setAvailable] = useState<Document[]>();
  const [error, setError] = useState("");

  useEffect(() => {
    let active = true;
    client.listDocuments().then(items => {
      if (active) setAvailable(items);
    }).catch(reason => { if (active) setError(explain(reason)); });
    return () => { active = false; };
  }, []);

  const alreadyLinked = new Set(documents.map(document => document.id));
  const choices = available?.filter(document => !alreadyLinked.has(document.id));
  return <ProjectDialog label="Attach registered file" submitLabel="Attach file" onCancel={onCancel}
    submitDisabled={!choices?.length} onSubmit={data => onAttach(field(data, "document"))}>
    {error && <p className="project-error" role="alert">{error}</p>}
    {!available && !error && <p role="status">Loading documents…</p>}
    {choices?.length === 0 && <p className="project-empty">No other workspace documents to attach.</p>}
    {!!choices?.length && <label>Document
      <select name="document" defaultValue="" required autoFocus>
        <option value="" disabled>Choose a document</option>
        {choices.map(document => <option key={document.id} value={document.id}>
          {document.title}{document.source_path ? ` · ${document.source_path}` : ""}
        </option>)}
      </select>
    </label>}
  </ProjectDialog>;
}

function RecordDetail({ record, versions, selectedVersion, onVersion, onEdit, onOpenRecord, onOpenPdf, onOpenGit }: {
  record: ProjectRecord;
  versions: ProjectRecord[];
  selectedVersion: string | null | undefined;
  onVersion: (version: string | null) => void;
  onEdit: () => void;
  onOpenRecord: (id: string) => void;
  onOpenPdf: (citation: PdfCitation) => void;
  onOpenGit: (reference: string) => void;
}) {
  const current = record.version_id === versions[0]?.version_id;
  const date = new Date(record.created_at);
  return <>
    <div className="project-detail-heading">
      <div>
        <h2>{record.title}</h2>
        <p className="project-record-byline"><span>{recordKindLabels[record.kind]}</span>
          <strong className="project-record-state" data-status={record.status}>{statusLabels[record.status]}</strong>
          <span>{record.actor}</span>
          {Number.isFinite(date.getTime()) ? <time dateTime={record.created_at} title={record.created_at}>{recordedTime.format(date)}</time> : <span>{record.created_at}</span>}
        </p>
      </div>
      {current && <button type="button" className="button button-outline" onClick={onEdit}>Edit record</button>}
    </div>
    {!current && <p className="project-version-notice"><History aria-hidden="true" /> You’re reading an earlier version.
      <button type="button" className="project-reference" onClick={() => onVersion(null)}>Open current version</button>
    </p>}
    <div className="project-evidence project-evidence-lead">
      <h3>{record.kind === "decision" ? "Decision" : "What changed"}</h3>
      <p className="project-text">{record.summary}</p>
    </div>
    {(record.rationale || record.capture === "rationale_unknown") && <div className="project-evidence">
      <h3>Rationale</h3>
      {record.capture && record.capture !== "unspecified" && <p className="project-rationale-origin">{captureLabels[record.capture]}</p>}
      {record.rationale && <p className="project-text">{record.rationale}</p>}
    </div>}
    <EvidenceList label="References" items={record.references} onOpenPdf={onOpenPdf} onOpenRecord={onOpenRecord} onOpenGit={onOpenGit} />
    <EvidenceList label="Verification" items={record.verification} onOpenPdf={onOpenPdf} />
    <EvidenceList label="Open work" items={record.open_work} onOpenPdf={onOpenPdf} />
    <EvidenceList label="Alternatives" items={record.alternatives} onOpenPdf={onOpenPdf} />
    <details className="project-record-metadata">
      <summary><ChevronRight aria-hidden="true" /> Versions and record details <small>{versions.length} saved</small></summary>
      <label className="project-detail-version">
        <span>Record version</span>
        <select data-record-focus value={selectedVersion ?? ""} onChange={event => onVersion(event.target.value || null)}>
          <option value="">Current</option>
          {versions.map(version => <option value={version.version_id} key={version.version_id}>
            {version.revision ? `${version.revision} · ` : ""}{version.version_id.slice(0, 10)} · {version.actor}
          </option>)}
        </select>
      </label>
      <dl className="project-provenance">
        <div><dt>Record ID</dt><dd><code>{record.id}</code></dd></div>
        <div><dt>Evidence origin</dt><dd>{captureLabels[record.capture ?? "unspecified"]}{record.occurred_on ? ` · ${record.occurred_on}` : ""}</dd></div>
        {record.revision && <div><dt>Revision</dt><dd><code>{record.revision}</code></dd></div>}
        {record.supersedes && <div><dt>Supersedes</dt><dd><button type="button" className="project-reference"
          onClick={() => onOpenRecord(record.supersedes!)}>{record.supersedes}</button></dd></div>}
      </dl>
    </details>
  </>;
}

function EvidenceList({ label, items, onOpenPdf, onOpenRecord, onOpenGit }: {
  label: string;
  items: string[];
  onOpenPdf: (citation: PdfCitation) => void;
  onOpenRecord?: (id: string) => void;
  onOpenGit?: (reference: string) => void;
}) {
  if (!items.length) return null;
  return <div className="project-evidence">
    <h3>{label}</h3>
    <ul>{items.map((item, index) => {
      const citation = parsePdfCitation(item);
      const recordId = onOpenRecord && /^(?:record:)?([a-f0-9]{32})$/.exec(item)?.[1];
      return <li key={index}>{citation
        ? <button className="project-reference" type="button" title={item} onClick={() => onOpenPdf(citation)}>Open cited PDF page {citation.page}</button>
        : onOpenGit && isGitReference(item) ? <button type="button" className="project-reference" title={item}
          onClick={() => onOpenGit(item)}>Open pinned Git evidence</button>
        : recordId ? <button className="project-reference" type="button" title={item}
          onClick={() => onOpenRecord?.(recordId)}>Open record {recordId.slice(0, 10)}</button> : item}</li>;
    })}</ul>
  </div>;
}

function GitEvidenceDialog({ projectId, reference, onClose }: { projectId: string; reference: string; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [evidence, setEvidence] = useState<GitExcerpt>();
  const [error, setError] = useState("");
  useEffect(() => {
    const modal = dialog.current;
    modal?.showModal();
    let active = true;
    projectGit.open(projectId, reference).then(result => { if (active) setEvidence(result); })
      .catch(error => { if (active) setError(explain(error)); });
    return () => { active = false; modal?.close(); };
  }, [projectId, reference]);
  return <dialog ref={dialog} className="entry-dialog project-dialog project-git-dialog" aria-label="Pinned Git evidence"
    onCancel={event => { event.preventDefault(); onClose(); }}>
    <h2>Pinned Git evidence</h2>
    {error && <p className="project-error" role="alert">{error}</p>}
    {!evidence && !error && <p role="status">Opening commit…</p>}
    {evidence && <>
      <p className="project-text">{evidence.subject}</p>
      <p className="project-meta">Commit <code>{evidence.revision}</code></p>
      {evidence.path && <p className="project-meta"><code>{evidence.path}:{evidence.line_start}{evidence.line_start !== evidence.line_end ? `–${evidence.line_end}` : ""}</code></p>}
      {evidence.text !== null && <pre className="project-git-source"><code>{evidence.text}</code></pre>}
    </>}
    <div className="dialog-actions"><button className="button button-outline" type="button" onClick={onClose}>Close</button></div>
  </dialog>;
}

function ProjectDialog({ label, submitLabel, submitDisabled = false, onCancel, onSubmit, children }: {
  label: string;
  submitLabel: string;
  submitDisabled?: boolean;
  onCancel: () => void;
  onSubmit: (data: FormData) => Promise<void>;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    const modal = ref.current;
    modal?.showModal();
    return () => modal?.close();
  }, []);
  return <dialog ref={ref} className="entry-dialog project-dialog" aria-labelledby={titleId}
    onCancel={event => { event.preventDefault(); if (!saving) onCancel(); }}>
    <form onSubmit={event => {
      event.preventDefault();
      if (saving || submitDisabled) return;
      setSaving(true);
      setError("");
      onSubmit(new FormData(event.currentTarget)).catch(error => setError(explain(error))).finally(() => setSaving(false));
    }}>
      <h2 id={titleId}>{label}</h2>
      <fieldset disabled={saving}>{children}</fieldset>
      {error && <p className="project-error" role="alert">{error}</p>}
      <div className="dialog-actions">
        <button type="button" className="button button-outline" onClick={onCancel} disabled={saving}>Cancel</button>
        <button className="button button-primary" type="submit" disabled={saving || submitDisabled}>{saving ? "Saving…" : submitLabel}</button>
      </div>
    </form>
  </dialog>;
}

function folderTitle(path: string) {
  const separator = path.startsWith("/") ? /\// : /[/\\]/;
  return path.split(separator).filter(Boolean).at(-1)?.slice(0, 200) ?? "";
}

function projectFolderLabel(project: Project) {
  const folders = projectFolders(project);
  if (folders.length > 1) return `${folders.length} working folders`;
  return folders[0] ? folderTitle(folders[0]) || folders[0] : "No folder linked";
}

function ProjectForm({ initialDirectory, onCancel, onSave, onUseExisting }: {
  initialDirectory: string;
  onCancel: () => void;
  onSave: (title: string, brief: string, directory: string) => Promise<void>;
  onUseExisting: (project: Project, folder: string) => Promise<void>;
}) {
  const [directory, setDirectory] = useState(initialDirectory);
  const [title, setTitle] = useState(() => folderTitle(initialDirectory));
  const [suggestions, setSuggestions] = useState<{ folder: string; projects: Project[] }>();
  const [existingError, setExistingError] = useState("");
  const [linking, setLinking] = useState(false);
  const matches = suggestions?.folder === directory ? suggestions.projects : [];

  useEffect(() => {
    let active = true;
    client.suggestProjectsForFolder(directory).then(projects => {
      if (active) setSuggestions({ folder: directory, projects });
    }).catch(() => { /* An optional local hint must not prevent creating a project. */ });
    return () => { active = false; };
  }, [directory]);

  function changeFolder(path: string) {
    setTitle(current => !current.trim() || current === folderTitle(directory) ? folderTitle(path) : current);
    setDirectory(path);
    setExistingError("");
  }

  return <ProjectDialog label="New project" submitLabel="Create project" onCancel={onCancel}
    submitDisabled={!directory || linking || matches.some(project => projectFolders(project).includes(directory))}
    onSubmit={data => onSave(field(data, "title"), field(data, "brief"), directory)}>
    <DirectoryField value={directory} onChange={changeFolder} pickerOnly />
    {!!matches.length && <div className="project-folder-suggestions">
      <p>Possible project matches based on this path or a locally known Git origin. Nothing is linked automatically.</p>
      {matches.map(project => <button key={project.id} type="button" className="button button-outline" disabled={linking}
        onClick={() => {
          setLinking(true);
          setExistingError("");
          void onUseExisting(project, directory).catch(reason => setExistingError(explain(reason))).finally(() => setLinking(false));
        }}>{projectFolders(project).includes(directory) ? "Open" : "Link to"} {project.title}</button>)}
      {existingError && <p role="alert" className="project-error">{existingError}</p>}
    </div>}
    <label>Project title<input name="title" value={title} onChange={event => setTitle(event.target.value)} autoFocus required maxLength={200} /></label>
    <label>Project brief<textarea name="brief" rows={3} /></label>
    <p className="project-empty">Linking the folder does not turn on recording. Review recording under Activity after you open the project.</p>
  </ProjectDialog>;
}

function DirectoryDialog({ directory, onCancel, onSave }: {
  directory: string | null;
  onCancel: () => void;
  onSave: (directory: string) => Promise<void>;
}) {
  const [value, setValue] = useState(directory ?? "");
  const label = directory ? "Change working directory" : "Link working directory";
  return <ProjectDialog label={label} submitLabel={directory ? "Save folder" : "Link folder"} onCancel={onCancel}
    onSubmit={() => onSave(value)} submitDisabled={!value.trim()}>
    <DirectoryField value={value} onChange={setValue} />
    <p className="project-empty">{directory
      ? "Changing folders stops this project's recording approval for the old folder. The new folder needs its own approval."
      : "Linking a folder does not turn on recording."}</p>
  </ProjectDialog>;
}

function DirectoryField({ value, onChange, pickerOnly = false }: {
  value: string;
  onChange: (value: string) => void;
  pickerOnly?: boolean;
}) {
  const [choosing, setChoosing] = useState(false);
  const [error, setError] = useState("");

  async function pick() {
    setChoosing(true);
    setError("");
    try {
      const path = await client.chooseProjectDirectory();
      if (path) {
        onChange(path);
      }
    } catch (reason) {
      setError(explain(reason));
    } finally {
      setChoosing(false);
    }
  }

  return <div>
    <div className="project-directory-field">
      <label>Working directory
        <input value={value} required readOnly={pickerOnly} placeholder="Path to an existing folder"
          onChange={event => onChange(event.target.value)} />
      </label>
      <button type="button" className="button button-outline" disabled={choosing} onClick={() => void pick()}>
        <FolderOpen /> {pickerOnly ? "Change folder" : "Choose folder"}
      </button>
    </div>
    {error && <p className="project-error" role="alert">{error}</p>}
  </div>;
}

function field(data: FormData, key: string) {
  return String(data.get(key) ?? "").trim();
}

function lines(data: FormData, key: string) {
  return field(data, key).split("\n").map(line => line.trim()).filter(Boolean);
}

function RecordForm({ draft, records, repositories, projectId, onCancel, onSave }: {
  draft: Draft;
  records: ProjectRecord[];
  repositories: GitRepository[];
  projectId: string;
  onCancel: () => void;
  onSave: (input: RecordInput, actor: string) => Promise<void>;
}) {
  const { kind, record } = draft;
  const label = `${record ? "Edit" : "New"} ${kind}`;
  const [capture, setCapture] = useState<RecordCapture>(record?.capture ?? "unspecified");
  const [status, setStatus] = useState<RecordStatus>(record?.status ?? "proposed");
  const [repositoryId, setRepositoryId] = useState("");
  const selectedRepository = repositories.find(repository => repository.id === repositoryId);
  const [moreFields, setMoreFields] = useState(() => record ? [record.occurred_on, record.revision, record.supersedes,
    record.alternatives.length, record.verification.length, record.open_work.length].some(Boolean) : false);

  async function submit(data: FormData) {
    const references = lines(data, "references");
    if (selectedRepository) {
      const start = field(data, "git_start");
      const end = field(data, "git_end");
      const pin = await projectGit.pin(projectId, {
        repository_id: selectedRepository.id,
        revision: field(data, "git_revision") || null,
        path: String(data.get("git_path") ?? "") || null,
        line_start: start ? Number(start) : null,
        line_end: end ? Number(end) : null,
      });
      if (!references.includes(pin.reference)) references.push(pin.reference);
    }
    await onSave({
      record_id: record?.id,
      expected_version_id: record?.version_id,
      title: field(data, "title"),
      summary: field(data, "summary"),
      rationale: field(data, "rationale"),
      alternatives: lines(data, "alternatives"),
      references,
      verification: lines(data, "verification"),
      open_work: lines(data, "open_work"),
      revision: field(data, "revision") || null,
      status,
      supersedes: field(data, "supersedes") || null,
      capture,
      occurred_on: field(data, "occurred_on"),
    }, field(data, "actor"));
  }

  return <ProjectDialog label={label} submitLabel={record ? "Save version" : "Record"} onCancel={onCancel} onSubmit={submit}>
    <label>Title<input name="title" autoFocus required defaultValue={record?.title} maxLength={240} /></label>
    <label>{kind === "decision" ? "Decision" : "What changed"}<textarea name="summary" required rows={3} defaultValue={record?.summary} /></label>
    <div className="project-form-grid">
      <label>Author<input name="actor" required defaultValue="Developer" /></label>
      <label>Status<select value={status} onChange={event => setStatus(event.target.value as RecordStatus)}>
        <option value="proposed">Proposed</option><option value="accepted">Accepted</option><option value="superseded">Superseded</option>
      </select></label>
      <label>Evidence origin<select value={capture} onChange={event => setCapture(event.target.value as RecordCapture)}>
        {Object.entries(captureLabels).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
      </select></label>
    </div>
    <label>Rationale<textarea name="rationale" disabled={capture === "rationale_unknown"}
      required={kind === "decision" && status === "accepted" && capture !== "rationale_unknown"}
      rows={3} defaultValue={record?.rationale} /></label>
    <label>References<textarea name="references" rows={2} placeholder="One code path, issue, PR, or citation per line" defaultValue={record?.references.join("\n")} /></label>
    {repositories.length > 0 && <details className="project-git-fields">
      <summary><ChevronRight aria-hidden="true" /> Pin Git evidence</summary>
      <label>Repository<select value={selectedRepository?.id ?? ""} onChange={event => setRepositoryId(event.target.value)}>
        <option value="">Choose a repository</option>
        {repositories.map(repository => <option value={repository.id} key={repository.id}>{repository.path}</option>)}
      </select></label>
      {selectedRepository && <>
        <label>Commit or ref<input name="git_revision" placeholder="HEAD" /></label>
        <label>Repository file (optional)<input name="git_path" placeholder="src/example.rs" /></label>
        <div className="project-form-grid">
          <label>First line<input name="git_start" type="number" min="1" step="1" /></label>
          <label>Last line<input name="git_end" type="number" min="1" step="1" /></label>
        </div>
      </>}
    </details>}
    <details className="project-git-fields" open={moreFields} onToggle={event => setMoreFields(event.currentTarget.open)}>
      <summary><ChevronRight aria-hidden="true" /> Alternatives, follow-ups and revision details</summary>
      <div className="project-form-grid">
        <label>Date of change (optional)<input name="occurred_on" type="date" defaultValue={record?.occurred_on ?? ""} /></label>
        <label>Revision<input name="revision" defaultValue={record?.revision ?? ""} placeholder="Commit or release" /></label>
        <label>Supersedes<input name="supersedes" list="project-supersedes" defaultValue={record?.supersedes ?? ""} placeholder="Earlier record ID" /></label>
      </div>
      <label>Alternatives<textarea name="alternatives" rows={2} placeholder="One alternative per line" defaultValue={record?.alternatives.join("\n")} /></label>
      <label>Verification<textarea name="verification" rows={2} placeholder="One test or evidence link per line" defaultValue={record?.verification.join("\n")} /></label>
      <label>Open work<textarea name="open_work" rows={2} placeholder="One follow-up per line" defaultValue={record?.open_work.join("\n")} /></label>
    </details>
    <datalist id="project-supersedes">{records.filter(item => item.kind === kind && item.id !== record?.id).map(item =>
      <option key={item.version_id} value={item.id}>{item.title}</option>)}</datalist>
  </ProjectDialog>;
}
