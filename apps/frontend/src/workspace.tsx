import {
  ArchiveRestore, BookOpen, ChevronDown, ChevronRight, Cloud, Columns2, FilePlus2, FileText, Folder, FolderOpen, FolderKanban, History, Layers3,
  HardDrive, Link2, PanelLeft, PanelRight, PanelTop, Plus, RefreshCw, RotateCcw, Search, SearchCode, Settings, Tag, Trash2, UsersRound, X,
} from "lucide-react";
import { useCallback, useEffect, useEffectEvent, useLayoutEffect, useRef, useState, type CSSProperties, type FormEvent } from "react";
import { AnnotationPanel, DrawingPanel, PdfNoteDialog } from "./annotation-panel";
import { AppearanceControl } from "./appearance";
import { BrandMark } from "./brand";
import { ReadingType } from "./reading-type";
import { ProjectConsole } from "./project-console";
import { WorkspaceHelp } from "./workspace-help";
import {
  client, explain, type CitationTarget, type Document, type FileDropEvent, type ImportBatch, type Passage, type PdfBacklink, type PdfDrawing,
  type PdfDrawingInput, type PdfEraseInput, type PdfHighlight, type PdfSelection, type Project, type Version,
} from "./client";
import { ContextMenu, contextMenuTrigger, type MenuAnchor } from "./context-menu";
import { DocumentPreview } from "./document-preview";
import { DesktopTeamDialog } from "./desktop-team-dialog";
import { HistoryDialog } from "./history";
import { historyClient, type PairedWorkspace } from "./history-client";
import { EvidenceBrowser } from "./evidence-browser";
import { folderLabel, projectFolders, type HistoryScope } from "./project-activity";
import { ProjectFileReader } from "./project-file-reader";
import { recoveryClient } from "./recovery-client";
import { PROJECT_FILE_DRAG_TYPE, ProjectTree } from "./project-tree";
import { Projects } from "./projects";
import { NoteEditor, PdfReader, type PdfCitation } from "./readers";
import { SearchSettings } from "./search-settings";
import { SidebarSectionHeader, SidebarSections } from "./sidebar-sections";
import { restoreWorkspaceSession, useWorkspaceSessionWriter, type WorkspaceSession } from "./session";
import { useWorkspaceView, type Pane, type Slot } from "./workspace-view";
import "./file-drop.css";

type DialogKind = "note" | "doi" | "collection" | "tag" | "paths" | "relink";
type PanelWidths = Pick<WorkspaceSession, "navWidth" | "detailsWidth">;
type PdfAnnotations = { highlights: PdfHighlight[]; drawings: PdfDrawing[] };
type ProjectFileTab = { folder: string; path: string; name: string };
const projectFileKey = (file: ProjectFileTab) => JSON.stringify([file.folder, file.path]);
type Removal = { kind: "project"; item: Project } | { kind: "document"; item: Document };

function clamp(value: number, min: number, max: number) {
  return Math.min(max, Math.max(min, Math.round(value)));
}

function PaneResizeHandle({ label, variant, width, min, max, direction = 1, onResize }: {
  label: string; variant: string; width: number; min: number; max: number;
  direction?: 1 | -1; onResize: (width: number) => void;
}) {
  const dragStart = useRef<{ x: number; width: number } | null>(null);
  return <div className={`splitter outer-splitter ${variant}-splitter`}
    role="separator" aria-label={label} aria-orientation="vertical" aria-valuemin={min} aria-valuemax={max}
    aria-valuenow={width} aria-valuetext={`${width} pixels`} tabIndex={0}
    onPointerDown={event => {
      if (!event.isPrimary || event.button !== 0) return;
      event.preventDefault();
      event.currentTarget.focus({ preventScroll: true });
      dragStart.current = { x: event.clientX, width };
      event.currentTarget.setPointerCapture(event.pointerId);
    }}
    onPointerMove={event => {
      const start = dragStart.current;
      if (start && event.currentTarget.hasPointerCapture(event.pointerId)) {
        onResize(clamp(start.width + direction * (event.clientX - start.x), min, max));
      }
    }}
    onLostPointerCapture={() => { dragStart.current = null; }}
    onKeyDown={event => {
      let next: number;
      switch (event.key) {
        case "ArrowLeft": next = width - 16 * direction; break;
        case "ArrowRight": next = width + 16 * direction; break;
        case "Home": next = min; break;
        case "End": next = max; break;
        default: return;
      }
      event.preventDefault();
      onResize(clamp(next, min, max));
    }} />;
}

function isPdf(doc: Document, attachment = doc.attachment) {
  return doc.kind === "pdf" || Boolean(attachment?.toLowerCase().endsWith(".pdf"));
}

function kindLabel(doc: Document) {
  if (doc.kind === "research") return "Research";
  if (doc.kind === "markdown") return "Markdown";
  if (doc.kind === "pdf") return "PDF";
  return doc.kind === "text" ? "Text" : doc.kind.toUpperCase();
}

function locationLabel(match: Passage) {
  if (match.page) return `Page ${match.page}`;
  if (match.heading) return match.heading;
  if (match.line_start) return `Line ${match.line_start}`;
  return match.source;
}

function parentDirectory(path: string) {
  const separator = path.startsWith("/") ? "/" : path.includes("\\") ? "\\" : "/";
  const last = path.lastIndexOf(separator);
  if (last < 0) return path;
  const parent = path.slice(0, last);
  return !parent || parent.endsWith(":") ? path.slice(0, last + 1) : parent;
}

function DocumentsList({ docs, byDirectory, selectedId, onOpen, onMenu, filtered }: {
  docs: Document[]; byDirectory: boolean; selectedId?: string; filtered: boolean; onOpen: (doc: Document) => void;
  onMenu: (doc: Document, anchor: MenuAnchor) => void;
}) {
  function row(doc: Document) {
    return <button className="document-item" key={doc.id} data-selected={selectedId === doc.id}
      title={doc.source_path ?? undefined} onClick={() => onOpen(doc)}
      {...contextMenuTrigger(anchor => onMenu(doc, anchor))}>
      <span className={`document-icon ${isPdf(doc) ? "pdf-icon" : ""}`}><FileText /></span>
      <span><strong>{doc.title}</strong><small>{kindLabel(doc)}{doc.research && !doc.attachment ? " · Metadata only" : ""}</small></span>
    </button>;
  }
  if (!docs.length) return <p className="small-empty">{filtered ? "No documents match these filters." : "No documents yet."}</p>;
  if (!byDirectory) return docs.map(row);

  const folders = new Map<string, Document[]>();
  const managed: Document[] = [];
  for (const doc of docs) {
    if (!doc.source_path) { managed.push(doc); continue; }
    const directory = parentDirectory(doc.source_path);
    const items = folders.get(directory);
    if (items) items.push(doc);
    else folders.set(directory, [doc]);
  }
  const groups = [...folders].sort(([first], [second]) => first.localeCompare(second));
  return <>
    {groups.map(([directory, items]) => <details className="directory-group" key={directory}
      open={groups.length <= 5 || items.some(doc => doc.id === selectedId)}>
      <summary title={directory}><Folder /><span>{directory}</span><small>{items.length}</small></summary>
      {items.map(row)}
    </details>)}
    {managed.length > 0 && <details className="directory-group" open>
      <summary><BookOpen /><span>Workspace documents</span><small>{managed.length}</small></summary>
      {managed.map(row)}
    </details>}
  </>;
}

function CollectionList({ names, docs, collection, selectedId, filtered, unfiledOpen, onUnfiledToggle, onSelect, onOpen, onMenu, onProjectDrop }: {
  names: string[]; docs: Document[]; collection?: string; selectedId?: string; filtered: boolean;
  unfiledOpen: boolean; onUnfiledToggle: () => void;
  onSelect: (name: string | undefined) => void; onOpen: (doc: Document) => void;
  onMenu: (doc: Document, anchor: MenuAnchor) => void;
  onProjectDrop?: (data: string, collection: string) => void;
}) {
  const [dropTarget, setDropTarget] = useState<string>();
  const grouped = new Map<string, Document[]>();
  const unfiled: Document[] = [];
  for (const doc of docs) {
    if (!doc.collections.length) unfiled.push(doc);
    for (const name of doc.collections) {
      const items = grouped.get(name);
      if (items) items.push(doc);
      else grouped.set(name, [doc]);
    }
  }

  return <>
    {names.map(name => {
      const items = grouped.get(name) ?? [];
      const expanded = name === collection;
      return <section className="collection-group" key={name}>
        <button type="button" className="collection-row" aria-expanded={expanded} title={name}
          data-drop-target={dropTarget === name}
          onDragOver={event => {
            if (!onProjectDrop || !event.dataTransfer.types.includes(PROJECT_FILE_DRAG_TYPE)) return;
            event.preventDefault();
            event.dataTransfer.dropEffect = "copy";
            setDropTarget(name);
          }}
          onDragLeave={event => {
            if (event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return;
            setDropTarget(undefined);
          }}
          onDrop={event => {
            setDropTarget(undefined);
            const data = event.dataTransfer.getData(PROJECT_FILE_DRAG_TYPE);
            if (!onProjectDrop || !data) return;
            event.preventDefault();
            onProjectDrop(data, name);
          }}
          onClick={() => onSelect(expanded ? undefined : name)}>
          {expanded ? <ChevronDown /> : <ChevronRight />}<Layers3 /><span>{name}</span><small>{items.length}</small>
        </button>
        {expanded && (items.length
          ? <DocumentsList docs={items} byDirectory={false} selectedId={selectedId} onOpen={onOpen} onMenu={onMenu} filtered={false} />
          : <p className="small-empty">{filtered ? "No documents match this tag." : "No documents in this collection."}</p>)}
      </section>;
    })}
    {unfiled.length > 0 && <section className="collection-group">
      <button type="button" className="collection-row" aria-expanded={unfiledOpen} onClick={onUnfiledToggle}
        title="Documents with no collection">
        {unfiledOpen ? <ChevronDown /> : <ChevronRight />}<BookOpen /><span>Unfiled</span><small>{unfiled.length}</small>
      </button>
      {unfiledOpen && <DocumentsList docs={unfiled} byDirectory={false} selectedId={selectedId} onOpen={onOpen} onMenu={onMenu} filtered={false} />}
    </section>}
  </>;
}

function usePaneFile(path: string, doc: Document | undefined, pane: Pane | undefined, revision: number) {
  const documentId = doc?.id;
  const latestVersion = doc?.version_id;
  const versionId = pane?.version ?? latestVersion;
  const documentKey = documentId ? JSON.stringify([path, documentId, latestVersion]) : undefined;
  const [detail, setDetail] = useState<{ key: string; versions?: Version[]; error?: string }>();

  useEffect(() => {
    if (!documentId || !documentKey) return;
    let current = true;
    client.inspectDocument(documentId)
      .then(({ versions }) => { if (current) setDetail({ key: documentKey, versions }); })
      .catch(error => { if (current) setDetail({ key: documentKey, error: explain(error) }); });
    return () => { current = false; };
  }, [documentKey, documentId]);

  const currentDetail = detail?.key === documentKey ? detail : undefined;
  const version = currentDetail?.versions?.find(item => item.id === versionId);
  const attachment = latestVersion === versionId ? doc?.attachment : version?.attachment;
  const pdf = Boolean(doc && attachment && isPdf(doc, attachment));
  const retained = !attachment && Boolean(version?.retained_format);
  const retainedPdf = retained && version?.retained_format === "pdf";
  const annotationKey = pdf || retainedPdf ? JSON.stringify([path, documentId, versionId]) : undefined;
  const [annotations, setAnnotations] = useState<{ key: string; data?: PdfAnnotations; error?: string }>();

  useEffect(() => {
    if (!annotationKey || !documentId || !versionId) return;
    let current = true;
    Promise.all([client.listPdfHighlights(documentId, versionId), client.listPdfDrawings(documentId, versionId)])
      .then(([highlights, drawings]) => {
        if (current) setAnnotations({ key: annotationKey, data: { highlights, drawings } });
      })
      .catch(error => { if (current) setAnnotations({ key: annotationKey, error: explain(error) }); });
    return () => { current = false; };
  }, [annotationKey, documentId, versionId, revision]);

  return {
    attachment, version, versionId, pdf, retained, retainedPdf,
    versions: currentDetail?.versions,
    versionError: currentDetail?.error,
    annotations: annotations?.key === annotationKey ? annotations : undefined,
  };
}

type WorkspaceView = ReturnType<typeof useWorkspaceView>;

function useReadingFiles(path: string, documents: Document[], view: WorkspaceView, revision: number) {
  const primaryDoc = documents.find(doc => doc.id === view.primary?.id);
  const besideDoc = documents.find(doc => doc.id === view.beside?.id);
  return {
    primaryDoc, besideDoc,
    primaryFile: usePaneFile(path, primaryDoc, view.primary, revision),
    besideFile: usePaneFile(path, besideDoc, view.beside, revision),
  };
}

export function Workspace() {
  const [path, setPath] = useState("");
  const [documents, setDocuments] = useState<Document[]>([]);
  const [collections, setCollections] = useState<string[]>([]);
  const [inProjects, setInProjects] = useState(false);
  const documentsView = useWorkspaceView();
  const projectsView = useWorkspaceView();
  const view = inProjects ? projectsView : documentsView;
  const {
    collection, setCollection, tag, setTag, tabs, primary, setPrimary, beside, setBeside, active, setActive,
    query, setQuery, searched, matches, searchFallback, searching, rememberedPanes, clearSearch,
    detailsOpen, setDetailsOpen,
  } = view;
  const [projectFileTabs, setProjectFileTabs] = useState<ProjectFileTab[]>([]);
  const [preferredProjectFolder, setPreferredProjectFolder] = useState<string>();
  const [activeProjectFilePath, setActiveProjectFilePath] = useState<string>();
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const liveDrafts = useRef<Record<string, string>>({});
  const [projectOverview, setProjectOverview] = useState(true);
  const showProjects = inProjects && projectOverview;
  const [projectNavigationContainer, setProjectNavigationContainer] = useState<HTMLDivElement | null>(null);
  const [activeProject, setActiveProject] = useState<Project>();
  const activeProjectRef = useRef<Project | undefined>(undefined);
  const [projectFilesRevision, setProjectFilesRevision] = useState(0);
  const [projectTreeRevision, setProjectTreeRevision] = useState(0);
  const [projectsRevision, setProjectsRevision] = useState(0);
  const [projectFiles, setProjectFiles] = useState<{ projectId: string; directory: string | null; items: Document[] }>();
  const [byDirectory, setByDirectory] = useState(false);
  const [appearance, setAppearance] = useState<WorkspaceSession["theme"]>();
  const [operation, setWorking] = useState<string>();
  const [draggedFiles, setDraggedFiles] = useState(0);
  const [dropImport, setDropImport] = useState<{ path: string; count: number }>();
  const [importNotice, setImportNotice] = useState("");
  const [error, setError] = useState("");
  const [menu, setMenu] = useState<MenuAnchor>();
  const closeAddMenu = useCallback(() => setMenu(undefined), []);
  const [navHidden, setNavHidden] = useState(false);
  const localSearch = useRef<HTMLInputElement>(null);
  const [outlineTarget, setOutlineTarget] = useState<HTMLDivElement | null>(null);
  const [detailsDrawer, setDetailsDrawer] = useState(false);
  const detailsToggle = useRef<HTMLButtonElement>(null);
  const detailsPanel = useRef<HTMLElement>(null);
  const [historyView, setHistoryView] = useState<{ kind: "timeline" | "settings" | "codex" | "review" | "recovery"; scope?: HistoryScope; origin?: HTMLElement }>();
  const [recall, setRecall] = useState<{ query: string; online?: boolean; localTimeline?: { key?: string } }>();
  const [pairedWorkspace, setPairedWorkspace] = useState<PairedWorkspace | null>();
  const [shared, setShared] = useState<"sign-in" | "project">();
  const sharedLauncher = useRef<HTMLButtonElement>(null);
  const sharedOrigin = useRef<HTMLButtonElement>(null);
  const historyLauncher = useRef<HTMLButtonElement>(null);
  const settingsLauncher = useRef<HTMLButtonElement>(null);
  const [dialog, setDialog] = useState<DialogKind>();
  const [removal, setRemoval] = useState<Removal>();
  const [documentMenu, setDocumentMenu] = useState<{ document: Document; anchor: MenuAnchor }>();
  const closeDocumentMenu = useCallback(() => setDocumentMenu(undefined), []);
  const [backlinkResult, setBacklinkResult] = useState<{ key: string; links?: PdfBacklink[]; error?: string }>();
  const [highlightNote, setHighlightNote] = useState<PdfHighlight>();
  const [pageNote, setPageNote] = useState<{ documentId: string; versionId: string; input: PdfDrawingInput }>();
  const [annotationRevision, setAnnotationRevision] = useState(0);
  const [sourceReloads, setSourceReloads] = useState<Record<string, number>>({});
  const [panelWidths, setPanelWidths] = useState<PanelWidths>({});
  const [viewportWidth, setViewportWidth] = useState(() => window.innerWidth);
  const targetToken = useRef(0);
  const sidebarDocuments = useRef<HTMLDivElement>(null);
  const sidebarScroll = useRef(new Map<string, number>());

  const working = operation ?? (dropImport && dropImport.path === path
    ? `Registering ${dropImport.count} ${dropImport.count === 1 ? "file" : "files"}…` : undefined);
  const recoveringLibrary = useRef(false);
  const switchGuard = useRef({ path, operation, dropImport });
  useLayoutEffect(() => { switchGuard.current = { path, operation, dropImport }; }, [path, operation, dropImport]);
  const switchBlocked = Object.keys(drafts).length
    ? "Save your open drafts before switching libraries."
    : working ? "Finish the current operation before switching libraries." : undefined;
  const documentsReading = useReadingFiles(path, documents, documentsView, annotationRevision);
  const projectsReading = useReadingFiles(path, documents, projectsView, annotationRevision);
  const { primaryDoc, besideDoc, primaryFile, besideFile } = inProjects ? projectsReading : documentsReading;
  const activeDoc = active === "beside" ? besideDoc : primaryDoc;
  const activeFile = active === "beside" ? besideFile : primaryFile;
  const activeId = activeDoc?.id;
  const activeVersion = activeFile.versionId;
  const selectedVersion = activeFile.version;
  const versions = activeFile.versions ?? [];
  const narrow = viewportWidth <= 1030;
  const navMin = viewportWidth <= 760 ? 160 : 192;
  const navMax = Math.max(navMin, Math.min(460, Math.floor(viewportWidth * .42)));
  const detailsMax = Math.max(148, Math.min(380, Math.floor(viewportWidth * .25)));
  const navWidth = clamp(panelWidths.navWidth ?? Math.min(viewportWidth * .205, 236), navMin, navMax);
  const detailsWidth = clamp(panelWidths.detailsWidth ?? Math.min(viewportWidth * .19, 246), 148, detailsMax);
  const panelStyles = {
    "--nav-width": `${navWidth}px`,
    "--details-width": `${detailsWidth}px`,
  } as CSSProperties;
  const selectedProjectId = activeProject?.id;
  const projectId = inProjects ? selectedProjectId : undefined;
  const workingFolders = projectFolders(activeProject);
  const folderKey = JSON.stringify(workingFolders);
  const projectDirectory = workingFolders.find(folder => folder === preferredProjectFolder) ?? workingFolders[0];
  const selectedProjectFile = projectFileTabs.find(file => projectFileKey(file) === activeProjectFilePath);
  const activeProjectFile = inProjects ? selectedProjectFile : undefined;
  // A restored wide layout must not open a drawer over the document on smaller screens.
  const showDocumentDetails = (narrow ? detailsDrawer : detailsOpen) && !showProjects && !activeProjectFile && Boolean(activeDoc && activeVersion);
  function closeDetails() {
    if (narrow) setDetailsDrawer(false);
    else setDetailsOpen(false);
    detailsToggle.current?.focus({ preventScroll: true });
  }
  useEffect(() => { setDetailsDrawer(false); }, [activeId, inProjects, narrow, showProjects, activeProjectFile]);
  useEffect(() => {
    if (!detailsDrawer || !narrow || !showDocumentDetails) return;
    const inside = (event: Event) => event.target instanceof Node && (
      detailsPanel.current?.contains(event.target) || detailsToggle.current?.contains(event.target)
    );
    function dismiss(event: Event) {
      if (!inside(event) && !document.querySelector("dialog[open]")) setDetailsDrawer(false);
    }
    function escape(event: KeyboardEvent) {
      if (event.key === "Escape" && !event.defaultPrevented && !document.querySelector("dialog[open]")) {
        event.preventDefault();
        setDetailsDrawer(false);
        detailsToggle.current?.focus({ preventScroll: true });
      }
    }
    detailsPanel.current?.querySelector("button")?.focus({ preventScroll: true });
    document.addEventListener("pointerdown", dismiss);
    document.addEventListener("focusin", dismiss);
    window.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", dismiss);
      document.removeEventListener("focusin", dismiss);
      window.removeEventListener("keydown", escape);
    };
  }, [detailsDrawer, narrow, showDocumentDetails]);
  const returnLabel = showProjects ? activeProject?.title ?? "Projects"
    : activeProjectFile?.name ?? activeDoc?.title ?? (inProjects ? "Projects" : "Documents");
  const stackedPanes = viewportWidth - (navHidden ? 0 : navWidth)
    - (showDocumentDetails && !narrow ? detailsWidth : 0) < 720;
  function selectArea(projects: boolean) {
    setNavHidden(false);
    setInProjects(projects);
  }
  const projectScopeDocuments = projectFiles?.projectId === selectedProjectId && projectFiles?.directory === folderKey
    ? projectFiles.items : [];
  const scopeDocuments = projectId ? projectScopeDocuments : documents;
  const openEvidence = useEffectEvent(() => { setMenu(undefined); setRecall({ query }); });
  const checkPairing = !inProjects && Boolean(path) && !documents.length && !historyView;
  useEffect(() => {
    if (!checkPairing) return;
    let active = true;
    let revision = 0; // A late local status read must not undo a newer pairing check.
    function check() {
      const request = ++revision;
      void historyClient.pairing().catch(() => null).then(pairing => {
        if (active && request === revision) setPairedWorkspace(pairing);
      });
    }
    check();
    window.addEventListener("focus", check);
    return () => { active = false; window.removeEventListener("focus", check); };
  }, [checkPairing]);
  useEffect(() => {
    function shortcut(event: KeyboardEvent) {
      if (event.key === "/" && !event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey &&
        !event.isComposing && !event.defaultPrevented && !document.querySelector("dialog[open], [role='menu']") &&
        !document.activeElement?.closest("input,textarea,select,[contenteditable]") && !localSearch.current?.disabled) {
        event.preventDefault();
        localSearch.current?.focus();
        return;
      }
      if ((!event.metaKey && !event.ctrlKey) || event.altKey || event.shiftKey || event.key.toLowerCase() !== "k"
        || event.isComposing || event.defaultPrevented || document.querySelector("dialog[open]")) return;
      event.preventDefault();
      openEvidence();
    }
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, []);
  const sidebarScope = JSON.stringify([path, projectId ?? (inProjects ? "projects" : "documents")]);

  useLayoutEffect(() => {
    if (sidebarDocuments.current) sidebarDocuments.current.scrollTop = sidebarScroll.current.get(sidebarScope) ?? 0;
  }, [sidebarScope]);

  function resizePanel(panel: keyof PanelWidths, width: number) {
    setPanelWidths(current => current[panel] === width ? current : { ...current, [panel]: width });
  }

  useEffect(() => {
    const resize = () => setViewportWidth(window.innerWidth);
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);

  useEffect(() => {
    if (!selectedProjectId) return;
    let active = true;
    client.listProjectDocuments(selectedProjectId).then(items => {
      if (active) setProjectFiles({ projectId: selectedProjectId, directory: folderKey, items });
    }).catch(error => { if (active) setError(explain(error)); });
    return () => { active = false; };
  }, [path, selectedProjectId, folderKey, projectFilesRevision]);

  useEffect(() => {
    let current = true;
    setWorking("Opening library…");
    client.getLibrary().then(library => {
      if (current) loadLibrary(library);
    }).catch(error => { if (current) setError(explain(error)); })
      .finally(() => { if (current) setWorking(undefined); });
    return () => { current = false; };
  }, []);

  const onFileDrop = useEffectEvent((event: FileDropEvent) => {
    setDraggedFiles(event.state === "hover" ? event.count : 0);
    if (event.state === "rejected") {
      setError(event.message);
    } else if (event.state === "importing") {
      setDropImport({ path: event.library_path, count: event.count });
      setImportNotice("");
      setError("");
    } else if (event.state === "finished") {
      setDropImport(undefined);
      if (event.library_path !== path) return;
      if ("Err" in event.result) {
        setError(event.result.Err);
        return;
      }
      finishRegistration(event.result.Ok);
    }
  });

  useEffect(() => {
    let active = true;
    let stop: (() => void) | undefined;
    client.onFileDrop(event => { if (active) onFileDrop(event); }).then(unlisten => {
      if (active) stop = unlisten;
      else unlisten();
    }).catch(error => { if (active) console.warn("Could not listen for file drops", error); });
    return () => {
      active = false;
      stop?.();
    };
  }, []);

  function loadLibrary(library: Awaited<ReturnType<typeof client.getLibrary>>) {
    const restored = restoreWorkspaceSession(library.session, library.documents.map(doc => doc.id));
    documentsView.rememberedPanes.current = new Map(restored?.tabs.map(tab => [tab.id, tab]));
    setPath(library.path);
    setDocuments(library.documents);
    setDraggedFiles(0);
    setImportNotice("");
    setCollections(library.collections);
    documentsView.setCollection(library.collections.includes(restored?.collection ?? "") ? restored?.collection : undefined);
    documentsView.setTag(library.documents.some(doc => doc.tags.includes(restored?.tag ?? "")) ? restored?.tag : undefined);
    documentsView.setTabs(restored?.tabs.map(tab => tab.id) ?? []);
    documentsView.setPrimary(restored?.primary ? documentsView.rememberedPanes.current.get(restored.primary) : undefined);
    documentsView.setBeside(restored?.beside ? documentsView.rememberedPanes.current.get(restored.beside) : undefined);
    documentsView.setActive(restored?.active ?? "primary");
    documentsView.setSplit(restored?.split ?? 50);
    setPanelWidths({
      navWidth: Math.max(restored?.navWidth ?? 0, restored?.documentsWidth ?? 0) || undefined,
      detailsWidth: restored?.detailsWidth,
    });
    documentsView.setDetailsOpen(restored?.detailsOpen ?? (window.innerWidth > 1030));
    setAppearance(restored?.theme);
  }

  const session: WorkspaceSession | undefined = path ? {
    tabs: documentsView.tabs.map(id => {
      const { primary, beside, rememberedPanes } = documentsView;
      const pane = primary?.id === id ? primary : beside?.id === id ? beside : rememberedPanes.current.get(id);
      return {
        id, version: pane?.version, page: pane?.page, line: pane?.line,
        reader: pane?.reader, markdownView: pane?.markdownView,
      };
    }),
    primary: documentsView.primary?.id,
    beside: documentsView.beside?.id,
    active: documentsView.active,
    split: documentsView.split,
    detailsOpen: documentsView.detailsOpen,
    theme: appearance,
    ...panelWidths,
    collection: documentsView.collection,
    tag: documentsView.tag,
  } : undefined;
  const flushSession = useWorkspaceSessionWriter(path, session, error =>
    setError(`Could not save workspace layout. ${explain(error)}`));

  async function openRecoveredLibrary(id: string, expectedPath: string) {
    const opening = "Opening selected library…";
    function check(allowOwnOperation: boolean) {
      const current = switchGuard.current;
      if (current.path !== expectedPath) throw new Error("The active library changed. Review the library switch again.");
      if (Object.keys(liveDrafts.current).length) throw new Error("Save your open drafts before switching libraries.");
      if (current.dropImport?.path === expectedPath || (current.operation && !(allowOwnOperation && current.operation === opening)))
        throw new Error("Finish the current operation before switching libraries.");
    }
    if (recoveringLibrary.current) throw new Error("A library switch is already in progress.");
    check(false);
    recoveringLibrary.current = true;
    setWorking(opening);
    try {
      await flushSession();
      check(true);
      await recoveryClient.open(id, expectedPath);
      window.location.reload();
    } catch (reason) {
      setWorking(current => current === opening ? undefined : current);
      throw reason;
    } finally {
      recoveringLibrary.current = false;
    }
  }

  const activePdf = activeFile.pdf || activeFile.retainedPdf;
  const backlinkKey = activeId && activePdf && showDocumentDetails ? JSON.stringify([path, activeId]) : undefined;
  const currentBacklinks = backlinkResult?.key === backlinkKey ? backlinkResult : undefined;
  useEffect(() => {
    setBacklinkResult(undefined);
    if (!activeId || !backlinkKey) return;
    let current = true;
    client.pdfBacklinks(activeId)
      .then(links => { if (current) setBacklinkResult({ key: backlinkKey, links }); })
      .catch(error => { if (current) setBacklinkResult({ key: backlinkKey, error: explain(error) }); });
    return () => { current = false; };
  }, [activeId, backlinkKey, documents]);

  function openDocument(doc: Document, target?: Omit<Pane, "id">, global = false) {
    if (!documents.some(item => item.id === doc.id)) setDocuments(items => items.some(item => item.id === doc.id)
      ? items : [...items, doc]);
    const destination = projectId && !global ? projectsView : documentsView;
    const { rememberedPanes, primary, beside, setTabs, setPrimary, setBeside, setActive } = destination;
    const remembered = rememberedPanes.current.get(doc.id);
    const pane = target ? { id: doc.id, reader: remembered?.reader, markdownView: remembered?.markdownView, ...target }
      : remembered ?? { id: doc.id };
    if (projectId && !global) {
      setProjectOverview(false);
      setActiveProjectFilePath(undefined);
    } else if (inProjects) {
      setInProjects(false);
    }
    setTabs(items => items.includes(doc.id) ? items : [...items, doc.id]);
    if (beside?.id === doc.id) {
      setBeside(pane); setActive("beside");
      return;
    }
    if (primary?.id === doc.id) {
      setPrimary(pane); setActive("primary");
      return;
    }
    const first = documents.find(item => item.id === primary?.id);
    if (first && isPdf(first) && doc.kind === "markdown") {
      setBeside(pane); setActive("beside");
      return;
    }
    if (first?.kind === "markdown" && isPdf(doc)) {
      setBeside(primary); setPrimary(pane); setActive("primary");
      return;
    }
    setPrimary(pane); setActive("primary");
  }

  function closeDocument(docId: string) {
    const otherView = inProjects ? documentsView : projectsView;
    if (!otherView.tabs.includes(docId)) {
      if (drafts[docId] !== undefined && !window.confirm("Close this tab and discard its unsaved changes?")) return;
      changeDraft(docId, undefined);
    }
    const remaining = view.close(docId);
    if (inProjects && activeProject && remaining.length === 0 && !projectOverview) {
      if (projectFileTabs.length) setActiveProjectFilePath(current => current ?? projectFileKey(projectFileTabs.at(-1)!));
      else setProjectOverview(true);
    }
  }

  function removeDocumentFromNavigation(documentId: string) {
    changeDraft(documentId, undefined);
    documentsView.close(documentId);
    if (!projectsView.close(documentId).length && projectsView.tabs.includes(documentId) && !projectOverview) {
      if (projectFileTabs.length) setActiveProjectFilePath(current => current ?? projectFileKey(projectFileTabs.at(-1)!));
      else setProjectOverview(true);
    }
    setSourceReloads(current => {
      const next = { ...current };
      delete next[documentId];
      return next;
    });
  }

  function openProjectFileReader(file: ProjectFileTab) {
    const key = projectFileKey(file);
    setProjectFileTabs(items => items.some(item => projectFileKey(item) === key) ? items : [...items, file]);
    setActiveProjectFilePath(key);
    setProjectOverview(false);
  }

  function closeProjectFileReader(key: string) {
    const remaining = projectFileTabs.filter(item => projectFileKey(item) !== key);
    setProjectFileTabs(remaining);
    if (activeProjectFilePath !== key) return;
    setActiveProjectFilePath(remaining.length ? projectFileKey(remaining.at(-1)!) : undefined);
    if (activeProject && !projectsView.tabs.length && !remaining.length) setProjectOverview(true);
  }

  function changeDraft(id: string, value: string | undefined) {
    const next = { ...liveDrafts.current };
    if (value === undefined) delete next[id];
    else next[id] = value;
    liveDrafts.current = next;
    setDrafts(next);
  }

  async function run(label: string, action: () => Promise<void>) {
    setWorking(label);
    setImportNotice("");
    setError("");
    try {
      await action();
      return true;
    } catch (error) {
      setError(explain(error));
      return false;
    } finally { setWorking(undefined); }
  }

  function showDocumentMenu(document: Document, anchor: MenuAnchor) {
    setDocumentMenu({ document, anchor });
  }

  function requestDocumentRemoval(document: Document) {
    if (working) return;
    setError("");
    setRemoval({ kind: "document", item: document });
  }

  function requestProjectRemoval(project: Project) {
    if (working) return;
    setError("");
    setRemoval({ kind: "project", item: project });
  }

  function confirmRemoval(target: Removal) {
    if (working) return;
    void run(`Removing ${target.kind}…`, async () => {
      const { id, title } = target.item;
      if (target.kind === "project") {
        await client.removeProject(id);
        if (activeProjectRef.current?.id === id) selectProject(undefined);
        setProjectsRevision(revision => revision + 1);
      } else {
        await client.removeDocument(id);
        removeDocumentFromNavigation(id);
        setDocuments(items => items.filter(item => item.id !== id));
        setProjectFiles(previous => previous
          ? { ...previous, items: previous.items.filter(item => item.id !== id) } : previous);
        setProjectFilesRevision(revision => revision + 1);
        refreshSearch();
      }
      setRemoval(undefined);
      setImportNotice(`Removed ${title}`);
    });
  }

  function refreshLibrary() {
    if (working || !path) return;
    void run("Refreshing library…", async () => {
      const library = await client.getLibrary();
      if (library.path !== path) return;
      setDocuments(current => {
        const byId = new Map(current.map(document => [document.id, document]));
        return library.documents.map(document => liveDrafts.current[document.id] === undefined
          ? document : byId.get(document.id) ?? document);
      });
      setCollections(library.collections);
      setProjectsRevision(revision => revision + 1);
      setAnnotationRevision(revision => revision + 1);
      setProjectFilesRevision(revision => revision + 1);
      setProjectTreeRevision(revision => revision + 1);
      refreshSearch();
    });
  }

  function restoreSession() {
    if (working || !path || Object.keys(liveDrafts.current).length) return;
    void run("Restoring workspace session…", async () => {
      await flushSession();
      const library = await client.getLibrary();
      if (library.path !== path) return;
      const snapshot = await client.readWorkspaceSession(path);
      if (!snapshot) throw new Error("No saved workspace session.");
      selectProject(undefined);
      documentsView.clearSearch();
      loadLibrary({ ...library, session: snapshot });
      setInProjects(false);
    });
  }

  function refreshSearch() {
    if (!matches || !searched) return;
    void performSearch(searched);
  }

  function finishRegistration({ documents: registered, errors }: ImportBatch) {
    if (registered.length) {
      setProjectFilesRevision(revision => revision + 1);
      setDocuments(items => {
        const byId = new Map(items.map(item => [item.id, item]));
        for (const doc of registered) {
          if (liveDrafts.current[doc.id] === undefined || !byId.has(doc.id)) byId.set(doc.id, doc);
        }
        return [...byId.values()].sort((first, second) =>
          first.title < second.title ? -1 : first.title > second.title ? 1 : first.id.localeCompare(second.id));
      });
      setSourceReloads(current => {
        const next = { ...current };
        for (const doc of registered) next[doc.id] = (next[doc.id] ?? 0) + 1;
        return next;
      });
      refreshSearch();
    }
    if (registered.length || errors.length) {
      setImportNotice(`Registered ${registered.length} ${registered.length === 1 ? "file" : "files"}${errors.length ? ` · ${errors.length} failed` : ""}`);
    }
    if (errors.length) setError(errors.join("\n"));
  }

  async function registerFiles(project = inProjects ? activeProject : undefined, open = true) {
    setMenu(undefined);
    await run("Registering files…", async () => {
      const result = await client.registerFiles(project?.id);
      finishRegistration(result);
      if (open && result.documents[0]) openDocument(result.documents[0]);
    });
  }

  function refreshRegisteredFile(doc: Document) {
    void run("Refreshing registered file…", async () => {
      const updated = await client.refreshRegisteredFile(doc.id);
      replaceRegisteredFile(updated);
    });
  }

  function replaceRegisteredFile(updated: Document) {
    setDocuments(items => items.map(item => item.id === updated.id ? updated : item));
    setSourceReloads(current => ({ ...current, [updated.id]: (current[updated.id] ?? 0) + 1 }));
    setProjectFilesRevision(revision => revision + 1);
    refreshSearch();
  }

  function completeDialog(mode: DialogKind, input: string) {
    const labels = {
      doi: "Resolving paper…", note: "Creating note…", collection: "Creating collection…", tag: "Adding tag…",
      paths: "Registering files…", relink: "Relinking file…",
    };
    void run(labels[mode], async () => {
      if (mode === "paths") {
        const result = await client.registerPaths(input.split(/\r?\n/).filter(path => path.trim()), projectId);
        if (!result.errors.length) setDialog(undefined);
        if (!showProjects && result.documents[0]) openDocument(result.documents[0]);
        finishRegistration(result);
        return;
      }
      if (mode === "relink") {
        if (!activeDoc) return;
        const updated = await client.relinkRegisteredFile(activeDoc.id, input);
        replaceRegisteredFile(updated);
        setDialog(undefined);
        return;
      }
      if (mode === "collection") {
        setCollections(await client.createCollection(input));
        setCollection(input);
        setByDirectory(false);
        setTag(undefined);
        clearSearch();
        setDialog(undefined);
        return;
      }
      if (mode === "tag") {
        if (!activeDoc) return;
        const updated = await client.addTag(activeDoc.id, input);
        setDocuments(items => items.map(item => item.id === updated.id ? updated : item));
        setProjectFilesRevision(revision => revision + 1);
        setDialog(undefined);
        return;
      }
      const doc = mode === "doi" ? await client.importPaper(input) : await client.createNote(input);
      if (projectId) await client.setProjectDocument(projectId, doc.id, true);
      setDialog(undefined);
      setDocuments(await client.listDocuments());
      setProjectFilesRevision(revision => revision + 1);
      openDocument(doc);
      refreshSearch();
    });
  }

  function saveNote(doc: Document, expectedVersion: string, content: string, slot: Slot, origin = view) {
    void run("Saving note…", async () => {
      const saved = await client.saveNote(doc.id, expectedVersion, content);
      changeDraft(doc.id, undefined);
      setDocuments(items => items.map(item => item.id === saved.id ? saved : item));
      setProjectFilesRevision(revision => revision + 1);
      const setPane = slot === "primary" ? origin.setPrimary : origin.setBeside;
      setPane(current => current?.id === doc.id ? { id: doc.id, markdownView: current.markdownView } : current);
      refreshSearch();
    });
  }

  async function performSearch(value: string, origin = view) {
    const { searchToken, setSearching, setSearched, setMatches, setSearchFallback } = origin;
    const request = ++searchToken.current;
    setSearching(true);
    setSearched(value);
    setError("");
    setSearchFallback(undefined);
    try {
      const result = await client.search(value, 30, projectId);
      if (request === searchToken.current) {
        setMatches(result.results);
        if (result.fallback_used && result.effective_mode === "keyword") setSearchFallback(result.fallback_reason ?? "");
      }
    } catch (error) {
      if (request === searchToken.current) {
        setError(explain(error));
        setMatches([]);
      }
    } finally {
      if (request === searchToken.current) setSearching(false);
    }
  }

  function selectProject(project: Project | undefined) {
    const previous = activeProjectRef.current;
    activeProjectRef.current = project;
    setActiveProject(project);
    if (project?.id !== previous?.id) {
      setProjectFileTabs([]);
      setActiveProjectFilePath(undefined);
      setPreferredProjectFolder(undefined);
      projectsView.reset();
      setProjectOverview(true);
    } else if (JSON.stringify(projectFolders(project)) !== JSON.stringify(projectFolders(previous))) {
      const activeFolders = projectFolders(project);
      const remaining = projectFileTabs.filter(file => activeFolders.includes(file.folder));
      setProjectFileTabs(remaining);
      if (selectedProjectFile && !activeFolders.includes(selectedProjectFile.folder)) {
        setActiveProjectFilePath(remaining.length ? projectFileKey(remaining.at(-1)!) : undefined);
        if (!remaining.length && !projectsView.tabs.length) setProjectOverview(true);
      }
    }
  }

  function openProject(project: Project) {
    selectProject(project);
    setInProjects(true);
    setProjectOverview(true);
  }

  async function useProjectFile(project: Project, folder: string, relativePath: string, collectionName?: string) {
    if (working) return;
    await run(collectionName ? "Adding to collection…" : "Opening project file…", async () => {
      const doc = await client.registerProjectFile(project.id, relativePath, collectionName, folder);
      finishRegistration({ documents: [doc], errors: [] });
      if (activeProjectRef.current?.id !== project.id
        || !projectFolders(activeProjectRef.current).includes(folder)) return;
      if (collectionName) {
        projectsView.setCollection(collectionName);
        projectsView.setTag(undefined);
        projectsView.clearSearch();
        setImportNotice(`Added ${doc.title} to ${collectionName}`);
      } else {
        openDocument(doc);
      }
    });
  }

  function dropProjectFile(data: string, collectionName: string) {
    if (!activeProject) return;
    let payload: { projectId?: unknown; folder?: unknown; path?: unknown } | null;
    try { payload = JSON.parse(data); } catch { return; }
    if (payload?.projectId === activeProject.id && typeof payload.path === "string"
      && typeof payload.folder === "string" && projectFolders(activeProject).includes(payload.folder)) {
      void useProjectFile(activeProject, payload.folder, payload.path, collectionName);
    }
  }

  function projectFilesChanged() {
    setProjectFilesRevision(revision => revision + 1);
    refreshSearch();
  }

  function showPathRegistration() {
    setMenu(undefined);
    setError("");
    setDialog("paths");
  }

  function submitSearch(event: FormEvent) {
    event.preventDefault();
    const value = query.trim();
    if (value) setNavHidden(false);
    if (inProjects && !projectId && value) {
      documentsView.setQuery(query);
      setInProjects(false);
      void performSearch(value, documentsView);
      return;
    }
    if (projectId) setProjectOverview(false);
    if (value) void performSearch(value);
    else clearSearch();
  }

  function toggleSplit() {
    if (beside) { setBeside(undefined); setActive("primary"); return; }
    const other = tabs.find(id => id !== primary?.id);
    if (other) { setBeside(rememberedPanes.current.get(other) ?? { id: other }); setActive("beside"); }
  }

  function openMatch(match: Passage) {
    const doc = scopeDocuments.find(item => item.id === match.document_id) ?? documents.find(item => item.id === match.document_id);
    if (doc) openDocument(doc, {
      version: match.version_id, page: match.page ?? undefined, line: match.line_start ?? undefined,
      sectionId: match.section_id, targetToken: ++targetToken.current,
    });
    else setError("This document is no longer in the library. Refresh to see the current list.");
  }

  const tags = [...new Set(scopeDocuments.flatMap(doc => doc.tags))].sort();
  const taggedDocuments = tag ? scopeDocuments.filter(doc => doc.tags.includes(tag)) : scopeDocuments;
  const shown = collection ? taggedDocuments.filter(doc => doc.collections.includes(collection)) : taggedDocuments;
  const browsingCollections = (Boolean(projectId) || !byDirectory) && collections.length > 0;
  const viewingProjectList = inProjects && !projectId;
  const matchingIds = collection || tag ? new Set(shown.map(doc => doc.id)) : undefined;
  const filteredMatches = matchingIds ? matches?.filter(match => matchingIds.has(match.document_id)) : matches;

  function followCitation(citation: PdfCitation) {
    if (working) return;
    void run("Opening citation…", async () => {
      const detail = await client.inspectDocument(citation.documentId);
      const doc = detail.document;
      const version = detail.versions.find(item => item.id === citation.versionId);
      if (!version || (version.attachment ? !isPdf(doc, version.attachment) : version.retained_format !== "pdf")) {
        throw new Error("The cited PDF version is unavailable.");
      }
      setDocuments(items => items.some(item => item.id === doc.id) ? items.map(item => item.id === doc.id ? doc : item)
        : [...items, doc].sort((first, second) => first.title.localeCompare(second.title)));
      openDocument(doc, { version: citation.versionId, page: citation.page, targetToken: ++targetToken.current });
    });
  }

  function citationLabel(citation: PdfCitation) {
    const title = documents.find(doc => doc.id === citation.documentId)?.title ?? "Unavailable PDF";
    return `${title} · Page ${citation.page}`;
  }

  function editableNoteBeside(slot: Slot, origin = view) {
    const pane = slot === "primary" ? origin.beside : origin.primary;
    const doc = documents.find(item => item.id === pane?.id);
    if (doc?.kind === "markdown" && doc.managed && doc.attachment
      && (pane?.version ?? doc.version_id) === doc.version_id) return doc;
  }

  function appendToNote(note: Document, label: string, pdfId: string, versionId: string, target: CitationTarget) {
    if (working) return;
    void run(label, async () => {
      for (let attempt = 0; attempt < 2; attempt++) {
        const draft = liveDrafts.current[note.id];
        const content = draft ?? await client.getNote(note.id, note.version_id);
        const updated = await client.composeCitation(pdfId, versionId, target, content);
        if (liveDrafts.current[note.id] !== draft) continue;
        if (updated !== content) changeDraft(note.id, updated);
        return;
      }
      throw new Error("The note changed while adding the citation. Try again.");
    });
  }

  function citePage(pdf: Document, versionId: string, page: number, note: Document) {
    appendToNote(note, "Adding citation…", pdf.id, versionId, { kind: "page", page });
  }

  function sendHighlightToNote(highlight: PdfHighlight) {
    const note = editableNoteBeside(active);
    if (!note || !activeDoc || highlight.document_id !== activeDoc.id || highlight.version_id !== activeVersion) return;
    appendToNote(note, "Sending highlight to note…", activeDoc.id, highlight.version_id,
      { kind: "highlight", highlight_id: highlight.id });
  }

  function addToCollection(doc: Document, name: string) {
    void run("Adding to collection…", async () => {
      const updated = await client.addToCollection(doc.id, name);
      setDocuments(items => items.map(item => item.id === updated.id ? updated : item));
      setProjectFilesRevision(revision => revision + 1);
    });
  }

  function saveHighlight(documentId: string, versionId: string, selection: PdfSelection & { color: string }) {
    return run("Saving highlight…", async () => {
      await client.createPdfHighlight(documentId, versionId, selection);
      setAnnotationRevision(revision => revision + 1);
    });
  }

  function saveHighlightNote(note: string | null) {
    if (working || !highlightNote) return;
    void run("Saving highlight note…", async () => {
      await client.updatePdfHighlightNote(highlightNote.document_id, highlightNote.version_id, highlightNote.id, note);
      setAnnotationRevision(revision => revision + 1);
      setHighlightNote(undefined);
    });
  }

  function jumpToHighlight(highlight: PdfHighlight) {
    const doc = documents.find(item => item.id === highlight.document_id);
    if (doc) openDocument(doc, {
      version: highlight.version_id, page: highlight.page,
      targetToken: ++targetToken.current, highlightId: highlight.id,
    });
  }

  function removeHighlight(highlight: PdfHighlight) {
    if (working) return;
    void run("Removing highlight…", async () => {
      await client.removePdfHighlight(highlight.document_id, highlight.version_id, highlight.id);
      setAnnotationRevision(revision => revision + 1);
    });
  }

  function saveDrawing(documentId: string, versionId: string, input: PdfDrawingInput) {
    return run(input.kind === "note" ? "Saving page note…" : "Saving drawing…", async () => {
      await client.createPdfDrawing(documentId, versionId, input);
      setAnnotationRevision(revision => revision + 1);
      if (input.kind === "note") setPageNote(undefined);
    });
  }

  function savePageNote(note: string | null) {
    if (working || !pageNote || !note) return;
    void saveDrawing(pageNote.documentId, pageNote.versionId, { ...pageNote.input, note });
  }

  function jumpToDrawing(drawing: PdfDrawing) {
    const doc = documents.find(item => item.id === drawing.document_id);
    if (doc) openDocument(doc, {
      version: drawing.version_id, page: drawing.page,
      targetToken: ++targetToken.current, drawingId: drawing.id,
    });
  }

  async function eraseMarks(documentId: string, versionId: string, input: PdfEraseInput) {
    if (working) return false;
    return run("Erasing annotations…", async () => {
      await client.erasePdfMarks(documentId, versionId, input);
      setAnnotationRevision(revision => revision + 1);
    });
  }

  function renderPane(origin: WorkspaceView, reading: ReturnType<typeof useReadingFiles>, slot: Slot, visible: boolean) {
    const pane = origin[slot];
    const doc = slot === "primary" ? reading.primaryDoc : reading.besideDoc;
    const file = slot === "primary" ? reading.primaryFile : reading.besideFile;
    const { attachment, versionId } = file;
    if (!pane || !doc || !versionId) return null;
    const viewKey = JSON.stringify([path, doc.id, versionId, sourceReloads[doc.id]]);
    const note = editableNoteBeside(slot, origin);
    const setPane = slot === "primary" ? origin.setPrimary : origin.setBeside;
    const { active, setActive } = origin;

    return <article className={`document-pane ${active === slot ? "active-pane" : ""}`}
      onFocus={() => setActive(slot)} onPointerDown={() => setActive(slot)} aria-label={doc.title}>
      {!(attachment && doc.kind === "markdown" && !file.pdf) && <div className="document-heading">
        <span className="doc-type">{kindLabel(doc)}</span>
        <h1 title={doc.title}>{doc.title}</h1>
        {doc.research?.authors.length ? <p>{doc.research.authors.join(", ")}</p> : null}
      </div>}
      {file.pdf ?
        <PdfReader key={viewKey} documentId={doc.id} versionId={versionId} requestedPage={pane.page} active={visible && active === slot}
          view={pane.reader} onViewChange={reader => setPane(current => current?.id === doc.id && current.reader !== reader
            ? { ...current, reader } : current)}
          pageTargetToken={pane.targetToken}
          highlights={file.annotations?.data?.highlights}
          drawings={file.annotations?.data?.drawings}
          highlightTarget={pane.highlightId && pane.targetToken ? { id: pane.highlightId, token: pane.targetToken } : undefined}
          drawingTarget={pane.drawingId && pane.targetToken ? { id: pane.drawingId, token: pane.targetToken } : undefined}
          onPageChange={page => setPane(current => current?.id === doc.id && (current.version ?? doc.version_id) === versionId
            && current.page !== page ? { ...current, page } : current)}
          highlightDisabled={!!working || !!highlightNote || !!pageNote} onHighlight={async selection => {
            if (working) return;
            setActive(slot);
            await saveHighlight(doc.id, versionId, selection);
          }}
          onDraw={async input => {
            if (working) return;
            setActive(slot);
            if (input.kind === "note") {
              setError("");
              setPageNote({ documentId: doc.id, versionId, input });
            } else {
              await saveDrawing(doc.id, versionId, input);
            }
          }}
          onErase={input => eraseMarks(doc.id, versionId, input)}
          onCite={note ? page => citePage(doc, versionId, page, note) : undefined} citeDisabled={!!working} />
        : attachment && doc.kind === "markdown" ?
          <NoteEditor key={JSON.stringify([path, doc.id, pane.line, sourceReloads[doc.id]])} doc={doc} versionId={versionId} line={pane.line} draft={drafts[doc.id]} saving={!!working}
            outlineTarget={visible && active === slot ? outlineTarget : null}
            view={pane.markdownView} onViewChange={markdownView => setPane(current => current?.id === doc.id
              && current.markdownView !== markdownView ? { ...current, markdownView } : current)}
            onDraft={value => changeDraft(doc.id, value)} onSave={content => saveNote(doc, versionId, content, slot, origin)}
            onCitation={followCitation} citationLabel={citationLabel} />
          : file.retained || (attachment && (doc.kind === "text" || doc.kind === "html")) ?
            <DocumentPreview key={viewKey} documentId={doc.id} versionId={versionId}
              retained={file.retained} pdf={file.retainedPdf} annotations={file.annotations}
              target={{ sectionId: pane.sectionId, line: pane.line, page: pane.page, token: pane.targetToken }} />
            : file.versionError ? <p className="document-notice" role="alert">{file.versionError}</p>
            : attachment === undefined && !file.versions ? <p className="document-notice" role="status">Loading version…</p>
            : attachment === undefined ? <p className="document-notice">This version is unavailable.</p>
            : <p className="document-notice">{attachment ? "This format is available through the library index." : "Metadata only · PDF unavailable"}</p>}
    </article>;
  }

  function renderReadingWorkspace(
    origin: WorkspaceView, reading: ReturnType<typeof useReadingFiles>, scopedDocuments: Document[], visible: boolean,
  ) {
    const { primary, beside, split, setSplit } = origin;
    const paired = origin === documentsView && !scopedDocuments.length ? pairedWorkspace : null;
    const checking = paired === undefined;
    return <div className="reading-workspace" hidden={!visible}>
      {primary ? <div className={`panes ${beside ? "has-split" : ""}`} data-stacked={stackedPanes}
        style={beside ? { "--primary-span": `${split}fr`, "--secondary-span": `${100 - split}fr` } as CSSProperties : undefined}>
        {renderPane(origin, reading, "primary", visible)}
        {beside && <><div className="splitter" role="separator" aria-label="Resize document panes"
          aria-orientation={stackedPanes ? "horizontal" : "vertical"}
          aria-valuemin={30} aria-valuemax={70} aria-valuenow={split} tabIndex={0}
          onKeyDown={event => {
            const [decrease, increase] = stackedPanes ? ["ArrowUp", "ArrowDown"] : ["ArrowLeft", "ArrowRight"];
            if (event.key !== decrease && event.key !== increase) return;
            event.preventDefault();
            setSplit(value => clamp(value + (event.key === decrease ? -5 : 5), 30, 70));
          }}
          onPointerDown={event => {
            if (!event.isPrimary || event.button !== 0) return;
            event.preventDefault();
            event.currentTarget.focus({ preventScroll: true });
            event.currentTarget.setPointerCapture(event.pointerId);
          }}
          onPointerMove={event => {
            if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
            const bounds = event.currentTarget.parentElement?.getBoundingClientRect();
            if (!bounds) return;
            const offset = stackedPanes ? event.clientY - bounds.top : event.clientX - bounds.left;
            const length = stackedPanes ? bounds.height : bounds.width;
            if (length) setSplit(clamp(offset / length * 100, 30, 70));
          }} />{renderPane(origin, reading, "beside", visible)}</>}
      </div> : <div className="workspace-empty">
        <div className="empty-icon">{paired ? <Cloud aria-hidden /> : <BrandMark />}</div>
        <h1>{scopedDocuments.length ? "Open a document" : paired || checking ? "No local documents" : "Add your first document"}</h1>
        {scopedDocuments.length ? <p>Select a file in {origin === projectsView ? "the project" : "Documents"} to read it here.</p>
          : paired ? <p>Read published evidence in <strong>{paired.name}</strong> without downloading the library.</p>
          : !checking && <p>Register a file where it already lives, or start a note in your library.</p>}
        {!scopedDocuments.length && path && !checking && <div className="workspace-empty-actions">
          {paired && <button type="button" className="button button-primary" aria-haspopup="dialog"
            onClick={() => { setMenu(undefined); setRecall({ query: "", online: true }); }}><Cloud aria-hidden /> Browse workspace</button>}
          {!paired?.browseOnly && <>
            <button type="button" className={paired ? "button button-outline" : "button button-primary"} disabled={!!working}
              onClick={() => void registerFiles()}><FolderOpen /> Register files</button>
            <button type="button" className="button button-outline" disabled={!!working} onClick={showPathRegistration}><Link2 /> Register paths</button>
            {!paired && <button type="button" className="button button-outline" disabled={!!working}
              onClick={() => { setError(""); setDialog("note"); }}><FilePlus2 /> New note</button>}
          </>}
        </div>}
        {origin === documentsView && path && !scopedDocuments.length && !paired && !checking && <div className="start-routes">
          <button type="button" onClick={() => selectArea(true)}><FolderKanban aria-hidden />
            <span>Work on a project<small>Link a folder and record its decisions.</small></span><ChevronRight aria-hidden />
          </button>
          <button type="button" aria-haspopup="dialog" onClick={event => {
            sharedOrigin.current = event.currentTarget;
            setShared("sign-in");
          }}><UsersRound aria-hidden />
            <span>Open an online workspace<small>Sign in to your private notebook or join a shared project.</small></span><ChevronRight aria-hidden />
          </button>
          <button type="button" aria-haspopup="dialog"
            onClick={event => setHistoryView({ kind: "recovery", origin: event.currentTarget })}><ArchiveRestore aria-hidden />
            <span>Recover a library<small>Review a saved archive before opening a copy.</small></span><ChevronRight aria-hidden />
          </button>
        </div>}
        {scopedDocuments.length > 0 && navHidden && <button type="button" className="button button-outline" onClick={() => setNavHidden(false)}>
          <PanelLeft /> Show sidebar
        </button>}
      </div>}
    </div>;
  }

  return <div className="app-shell">
    <header className="topbar">
      <div className="brand">
        <BrandMark /><strong>Trusticanum</strong>
        <button type="button" className="icon-btn sidebar-toggle" title={navHidden ? "Show sidebar" : "Hide sidebar"}
          aria-label="Toggle sidebar" aria-controls="workspace-index" aria-expanded={!navHidden}
          onClick={() => setNavHidden(value => !value)}><PanelLeft /></button>
      </div>
      <nav className="workspace-nav" aria-label="Workspace navigation">
        <button type="button" aria-pressed={!inProjects} onClick={() => selectArea(false)}>
          <BookOpen aria-hidden /><span>Documents</span>
        </button>
        <button type="button" aria-pressed={inProjects} disabled={!path} onClick={() => selectArea(true)}>
          <FolderKanban aria-hidden /><span>Projects</span>
        </button>
        <button className="recall-launcher" type="button" aria-label="Find evidence" aria-haspopup="dialog"
          title="Find evidence across activity, decisions and documents (Ctrl+K)" aria-keyshortcuts="Control+k Meta+k"
          onClick={() => setRecall({ query })}><SearchCode aria-hidden /><span>Evidence</span></button>
        <button type="button" className="history-launcher" ref={historyLauncher}
          aria-label="Open History" aria-haspopup="dialog" title="Open History"
          onClick={() => setHistoryView({ kind: "timeline" })}>
          <History aria-hidden /><span>History</span>
        </button>
        <button type="button" className="team-launcher" ref={sharedLauncher}
          aria-label="Open Shared workspace" aria-haspopup="dialog" aria-expanded={!!shared} title="Shared workspace"
          onClick={event => { sharedOrigin.current = event.currentTarget; setShared("project"); }}>
          <UsersRound aria-hidden /><span>Shared</span>
        </button>
      </nav>
      <form className="search-bar" role="search" onSubmit={submitSearch}>
        <Search />
        <input ref={localSearch} aria-keyshortcuts="/" aria-label={projectId ? "Search project files" : "Search library"}
          placeholder={inProjects && activeProject ? `Search ${activeProject.title}` : "Search your library"} value={query} onChange={event => {
          setQuery(event.target.value);
          if (!event.target.value) clearSearch();
        }} disabled={!path} />
        {query && <button className="icon-btn" type="button" onClick={clearSearch} aria-label="Clear search"><X /></button>}
        {path && !projectId && <SearchSettings key={path} libraryPath={path} onModeChange={() => { if (searched) void performSearch(searched); }} />}
        {!query && <kbd aria-hidden>/</kbd>}
      </form>
      <div className="top-actions">
        <ReadingType desktop />
        <WorkspaceHelp />
        <AppearanceControl appearance={appearance} onAppearanceChange={setAppearance} />
        <button type="button" className="icon-btn" ref={settingsLauncher}
          aria-label="Open activity settings" aria-haspopup="dialog" title="Settings and recovery"
          onClick={() => setHistoryView({ kind: "settings" })}>
          <Settings aria-hidden />
        </button>
        <button className="button button-primary add-control" type="button" disabled={!!working || !path}
          aria-label="Add knowledge" title="Add knowledge" aria-haspopup="menu" aria-expanded={!!menu} onClick={event => {
            const trigger = event.currentTarget;
            const { right, bottom } = trigger.getBoundingClientRect();
            setMenu(menu ? undefined : { trigger, x: right - 230, y: bottom + 6 });
          }}><Plus aria-hidden /><span>Add knowledge</span><ChevronDown className="chevron" aria-hidden /></button>
        {menu && <ContextMenu label="Add knowledge" anchor={menu} onClose={closeAddMenu} groups={[
          { items: [
            { label: "Register files", icon: <FolderOpen />, select: () => void registerFiles() },
            { label: "Register paths", icon: <Link2 />, select: showPathRegistration },
          ] },
          { items: [
            { label: "New note", icon: <FilePlus2 />, select: () => { setError(""); setDialog("note"); } },
            { label: "Import by DOI", icon: <BookOpen />, select: () => { setError(""); setDialog("doi"); } },
          ] },
        ]} />}
      </div>
    </header>

    <div className={`workspace-grid${showDocumentDetails ? " has-details" : ""}${navHidden ? " nav-hidden" : ""}`} style={panelStyles}>
      <aside className="workspace-sidebar" aria-label="Workspace sidebar" hidden={navHidden} id="workspace-index">
        <SidebarSections library={path} sections={[
          { id: "projects", title: "Projects", visible: inProjects,
            content: <div ref={setProjectNavigationContainer} className="sidebar-project-portal" /> },
          { id: "folder", title: "Working folders", visible: inProjects && Boolean(projectDirectory),
            content: activeProject && projectDirectory && <>
              <SidebarSectionHeader title={workingFolders.length > 1 ? "Working folders" : "Working folder"} icon={<Folder aria-hidden />}>
                <button type="button" className="icon-btn" title="Open working folder" aria-label="Open working folder"
                  onClick={() => void run("Opening folder…", () => client.openProjectDirectory(activeProject.id, projectDirectory))}><FolderOpen /></button>
              </SidebarSectionHeader>
              <div className="sidebar-section-contents">
                {workingFolders.length > 1 && <select className="project-tree-folder-select" aria-label="Choose working folder"
                  title={projectDirectory} value={projectDirectory} onChange={event => setPreferredProjectFolder(event.target.value)}>
                  {workingFolders.map(folder => <option key={folder} value={folder}>{folder}</option>)}
                </select>}
                <ProjectTree key={JSON.stringify([activeProject.id, projectDirectory])}
                  project={activeProject} folder={projectDirectory} collections={collections} documents={projectScopeDocuments} revision={projectTreeRevision}
                  onOpen={async entry => {
                    if (entry.supported) await useProjectFile(activeProject, projectDirectory, entry.path);
                    else openProjectFileReader({ ...entry, folder: projectDirectory });
                  }}
                  onRemoveDocument={requestDocumentRemoval}
                  onAddToCollection={(entry, name) => useProjectFile(activeProject, projectDirectory, entry.path, name)} />
              </div>
            </> },
          { id: "collections", title: "Collections", visible: !viewingProjectList, content: <>
        <SidebarSectionHeader title={searched ? "Results" : browsingCollections || projectId ? "Collections" : "Documents"}
          icon={searched ? <Search aria-hidden /> : <Layers3 aria-hidden />}
          count={filteredMatches?.length ?? (browsingCollections ? taggedDocuments.length : shown.length)}>
          {!searched && <>
            {!projectId && <button type="button" className="icon-btn" aria-label="Browse directories"
              title={byDirectory ? "Return to documents" : "Browse directories"}
              aria-pressed={byDirectory} onClick={() => setByDirectory(current => !current)}><Folder /></button>}
            <button type="button" className="icon-btn" disabled={!path || !!working} aria-label="New collection"
              title="New collection" onClick={() => { setError(""); setDialog("collection"); }}><Plus /></button>
          </>}
        </SidebarSectionHeader>
        {tags.length > 0 && <div className="sidebar-filters">
          <label><Tag /><select aria-label="Tag" value={tag ?? ""} disabled={!path}
            onChange={event => {
              if (inProjects) setProjectOverview(false);
              setTag(event.target.value || undefined);
              clearSearch();
            }}>
            <option value="">All tags</option>
            {tags.map(name => <option key={name}>{name}</option>)}
          </select></label>
        </div>}
        {searched && <div className="search-term" title={searched}>{searched}{collection && ` · ${collection}`}</div>}
        {searchFallback !== undefined && <p className="search-mode-notice" role="status"
          title={searchFallback || undefined}>Showing keyword results</p>}
        <div ref={sidebarDocuments} className="sidebar-section-contents" role="region" aria-label={searched ? "Search results" : "Documents"}
          onScroll={event => sidebarScroll.current.set(sidebarScope, event.currentTarget.scrollTop)}>
          {searching ? <p className="small-empty" role="status">Searching…</p>
            : filteredMatches ? filteredMatches.length ? filteredMatches.map(match => <button className="result-item" key={match.section_id} onClick={() => openMatch(match)}>
              <strong>{match.title}</strong><span className="result-locator">{locationLabel(match)}</span><p>{match.excerpt}</p>
            </button>) : <p className="small-empty">No matching passages.</p>
            : browsingCollections ? <CollectionList names={collections} docs={taggedDocuments}
              collection={collection} selectedId={activeDoc?.id} filtered={Boolean(tag)}
              unfiledOpen={view.unfiledOpen} onUnfiledToggle={() => view.setUnfiledOpen(open => !open)}
              onSelect={setCollection} onOpen={openDocument} onMenu={showDocumentMenu}
              onProjectDrop={projectId ? dropProjectFile : undefined} />
            : <DocumentsList docs={shown} byDirectory={!projectId && byDirectory} selectedId={activeDoc?.id}
              onOpen={openDocument} onMenu={showDocumentMenu} filtered={Boolean(collection || tag)} />}
        </div>
          </> },
        ]} />
      </aside>

      {!navHidden && <PaneResizeHandle label="Resize workspace sidebar" variant="nav" width={navWidth}
        min={navMin} max={navMax} onResize={width => resizePanel("navWidth", width)} />}

      <main className="main-workspace" aria-label={showProjects ? "Projects workspace" : "Reading workspace"}>
        {!viewingProjectList && (inProjects || tabs.length > 0) && <div className="tabs-bar">
          {inProjects && activeProject && <div className="document-tab project-overview-tab" data-selected={showProjects}>
            <button type="button" className="tab-main" aria-current={showProjects ? "true" : undefined}
              title={`${activeProject.title} overview`} onClick={() => setProjectOverview(true)}><PanelTop aria-hidden />Overview</button>
          </div>}
          <div className="tabs" role="group" aria-label="Open documents">
            {tabs.map(id => {
              const doc = documents.find(item => item.id === id);
              const selected = !showProjects && !activeProjectFile && activeDoc?.id === id;
              return doc && <div key={id} className="document-tab" data-selected={selected}>
                <button className="tab-main" aria-current={selected ? "true" : undefined} onClick={() => {
                  if (inProjects) {
                    setProjectOverview(false);
                    setActiveProjectFilePath(undefined);
                  }
                  if (primary?.id === id) setActive("primary");
                  else if (beside?.id === id) setActive("beside");
                  else openDocument(doc);
                }}><FileText /><span>{doc.title}</span>{drafts[id] !== undefined && <span className="dirty-dot" role="img" aria-label="Unsaved changes" />}</button>
                <button className="icon-btn close-tab" aria-label={`Close ${doc.title}`} onClick={() => closeDocument(id)}><X /></button>
              </div>;
            })}
            {inProjects && projectFileTabs.map(file => {
              const key = projectFileKey(file);
              const selected = !showProjects && key === activeProjectFilePath;
              return <div key={key} className="document-tab" data-selected={selected}>
                <button type="button" className="tab-main" aria-current={selected ? "true" : undefined}
                  title={`${file.folder} — ${file.path}`} onClick={() => openProjectFileReader(file)}><FileText /><span>{workingFolders.length > 1 ? `${folderLabel(file.folder)}/${file.name}` : file.name}</span></button>
                <button type="button" className="icon-btn close-tab" aria-label={`Close ${file.name}`}
                  onClick={() => closeProjectFileReader(key)}><X /></button>
              </div>;
            })}
          </div>
          {!showProjects && !activeProjectFile && <div className="tab-tools">
            <button className="icon-btn" title="Toggle split view" aria-label="Toggle split view" aria-pressed={!!beside} disabled={tabs.length < 2} onClick={toggleSplit}><Columns2 /></button>
            <button className="icon-btn" title="Toggle details" aria-label="Toggle details" ref={detailsToggle}
              aria-pressed={showDocumentDetails} disabled={!activeDoc}
              onClick={() => narrow ? setDetailsDrawer(!detailsDrawer) : setDetailsOpen(!detailsOpen)}><PanelRight /></button>
          </div>}
        </div>}
        {path && <Projects key={path} visible={showProjects} activityVisible={inProjects} activeProjectId={selectedProjectId}
          onSetupCodex={origin => setHistoryView({ kind: "codex", origin })}
          onReviewActivity={origin => setHistoryView({ kind: "review", origin })}
          onOpenActivity={(scope, origin) => setHistoryView({ kind: "timeline", scope, origin })}
          navigationContainer={projectNavigationContainer} onProjectOpen={openProject} projectsRevision={projectsRevision}
          onRemoveProject={requestProjectRemoval} onDocumentMenu={showDocumentMenu}
          onOpenPdf={followCitation} onProjectSelected={selectProject} onOpenDocument={(document, project) => {
            selectProject(project); openDocument(document);
          }} onRegisterFiles={project => registerFiles(project, false)} projectFilesRevision={projectFilesRevision}
          onProjectFilesChanged={projectFilesChanged} onRegisterPaths={showPathRegistration} />}
        {selectedProjectId && selectedProjectFile && <div className="reading-workspace" hidden={!inProjects || projectOverview}>
          <ProjectFileReader projectId={selectedProjectId} folder={selectedProjectFile.folder} path={selectedProjectFile.path} />
        </div>}
        {renderReadingWorkspace(documentsView, documentsReading, documents, !inProjects)}
        {renderReadingWorkspace(projectsView, projectsReading, projectScopeDocuments,
          inProjects && !projectOverview && !selectedProjectFile)}
        {inProjects && activeProject && !showProjects && (activeProjectFile || activeDoc) &&
          <ProjectConsole key={activeProject.id} project={activeProject}
            onOpen={key => setRecall({ query: "", localTimeline: { key } })} />}
        {error && <div className="error-banner" role="alert"><span>{error}</span><button className="icon-btn" onClick={() => setError("")} aria-label="Dismiss error"><X /></button></div>}
      </main>

      {showDocumentDetails && <>
        <PaneResizeHandle label="Resize details" variant="details" width={detailsWidth} direction={-1}
          min={148} max={detailsMax} onResize={width => resizePanel("detailsWidth", width)} />
        <aside className="context-panel" ref={detailsPanel} aria-label="Document details">
        <div className="panel-title"><h2>Document details</h2>
          <button type="button" className="icon-btn" title="Close details" aria-label="Close details" onClick={closeDetails}><X /></button>
        </div>
        {activeDoc && activeVersion ? <div className="context-content">
          <div className="outline-slot" ref={setOutlineTarget} />
          <h3>Properties</h3>
          <dl className="document-facts">
            <dt>Type</dt><dd>{kindLabel(activeDoc)}</dd>
            <dt>Source</dt><dd title={selectedVersion?.source ?? activeDoc.source}>{selectedVersion?.source ?? activeDoc.source}</dd>
            {activeDoc.source_path && <><dt>Registered path</dt><dd title={activeDoc.source_path}>{activeDoc.source_path}</dd></>}
            {activeDoc.research && <><dt>Identifier</dt><dd>{activeDoc.research.identifier}</dd>
              {activeDoc.research.published && <><dt>Published</dt><dd>{activeDoc.research.published}</dd></>}</>}
            <dt>Storage</dt><dd>{activeDoc.source_path ? "Registered in place" : activeDoc.managed ? "Managed copy" : "Linked"}</dd>
            {activeDoc.collections.length > 0 && <><dt>Collections</dt><dd>{activeDoc.collections.join(", ")}</dd></>}
            {activeDoc.tags.length > 0 && <><dt>Tags</dt><dd>{activeDoc.tags.join(", ")}</dd></>}
          </dl>
          <label htmlFor="document-version">Version</label>
          <select id="document-version" value={activeVersion} onChange={event => {
            const setPane = active === "primary" ? setPrimary : setBeside;
            setPane(current => ({
              id: activeDoc.id, version: event.target.value, reader: current?.reader, markdownView: current?.markdownView,
            }));
          }}>
            {versions.length ? versions.map(version => <option key={version.id} value={version.id}>{version.id === activeDoc.version_id ? "Current · " : ""}{version.id.slice(0, 10)}</option>)
              : <option value={activeVersion}>{activeVersion.slice(0, 10)}</option>}
          </select>
          {activeFile.versionError && <p className="warning" role="alert">{activeFile.versionError}</p>}
          {(selectedVersion ? selectedVersion.extraction_error : activeDoc.extraction_error) &&
            <p className="warning">{selectedVersion ? selectedVersion.extraction_error : activeDoc.extraction_error}</p>}
          <div className="context-actions">
            {activeDoc.source_path && <div className="registered-actions">
              <button type="button" className="button button-outline" disabled={!!working}
                onClick={() => refreshRegisteredFile(activeDoc)}><RefreshCw /> Refresh file</button>
              <button type="button" className="button button-outline" disabled={!!working}
                onClick={() => { setError(""); setDialog("relink"); }}><Link2 /> Relink file</button>
            </div>}
            <label htmlFor="collection-target">Add to collection</label>
            <select id="collection-target" value="" disabled={!!working || collections.every(name => activeDoc.collections.includes(name))}
              onChange={event => { if (event.target.value) addToCollection(activeDoc, event.target.value); }}>
              <option value="">{collections.length ? "Choose collection" : "Create a collection first"}</option>
              {collections.filter(name => !activeDoc.collections.includes(name)).map(name => <option key={name}>{name}</option>)}
            </select>
            <button className="button button-outline" disabled={!!working}
              onClick={() => { setError(""); setDialog("tag"); }}><Tag /> Add tag</button>
            <button type="button" className="button button-outline remove-document" disabled={!!working}
              onClick={() => requestDocumentRemoval(activeDoc)}><Trash2 /> Remove document</button>
          </div>
          {activeFile.pdf && <AnnotationPanel highlights={activeFile.annotations?.data?.highlights} error={activeFile.annotations?.error}
            disabled={!!working} onJump={jumpToHighlight} onRemove={removeHighlight}
            onSendToNote={editableNoteBeside(active) ? sendHighlightToNote : undefined}
            onEditNote={highlight => { setError(""); setHighlightNote(highlight); }} />}
          {activeFile.pdf && <DrawingPanel drawings={activeFile.annotations?.data?.drawings} disabled={!!working}
            onJump={jumpToDrawing} onRemove={drawing => {
              void eraseMarks(drawing.document_id, drawing.version_id, { highlight_ids: [], drawing_ids: [drawing.id] });
            }} />}
          {activePdf && <section className="backlinks" aria-label="Backlinks">
            <h4>Backlinks</h4>
            {currentBacklinks?.error ? <p role="alert">Could not load backlinks. {currentBacklinks.error}</p>
              : !currentBacklinks?.links ? <p role="status">Loading backlinks…</p>
              : currentBacklinks.links.length ? currentBacklinks.links.map(link => <button type="button" className="reference-link"
              key={`${link.note_id}:${link.version_id}:${link.page}`} onClick={() => {
                const note = documents.find(doc => doc.id === link.note_id);
                if (note) openDocument(note, { version: link.note_version_id });
              }}><Link2 /><span>{link.note_title}<small>Page {link.page}{link.version_id !== activeVersion ? ` · ${link.version_id.slice(0, 10)}` : ""}</small></span></button>)
              : <p>No saved notes cite this PDF.</p>}
          </section>}
        </div> : <p className="small-empty">Select a document to see its source and version.</p>}
        </aside>
      </>}
    </div>
    <footer className="status-bar"><span><HardDrive aria-hidden />Local library</span>
      <div className="sidebar-actions">
        <button type="button" className="icon-btn" title="Refresh library contents" aria-label="Refresh library contents"
          disabled={!path || !!working} onClick={refreshLibrary}><RefreshCw /></button>
        <button type="button" className="icon-btn" aria-label="Restore workspace session"
          title={Object.keys(drafts).length ? "Save drafts before restoring the session" : "Restore saved workspace session"}
          disabled={!path || !!working || Object.keys(drafts).length > 0} onClick={restoreSession}><RotateCcw /></button>
      </div>
      <span role="status">
      {working ?? (importNotice || `${documents.length} ${documents.length === 1 ? "document" : "documents"}`)}
    </span></footer>
    {path && draggedFiles > 0 && <div className="file-drop-overlay" role="status">
      <div className="file-drop-prompt"><FolderOpen aria-hidden="true" />
        <strong>Drop {draggedFiles === 1 ? "file" : `${draggedFiles} files`} to register</strong>
        <span>PDF, Markdown, plain text, or HTML</span>
      </div>
    </div>}
    {dialog && <InputDialog mode={dialog} busy={!!working} error={error} onCancel={() => { setDialog(undefined); setError(""); }}
      onSubmit={value => completeDialog(dialog, value)} />}
    {documentMenu && <ContextMenu label={`Actions for ${documentMenu.document.title}`} anchor={documentMenu.anchor} onClose={closeDocumentMenu}
      groups={[
        { items: [{ label: "Open document", icon: <FileText />, select: () => openDocument(documentMenu.document) }] },
        { items: [{ label: "Remove document", icon: <Trash2 />, danger: true, disabled: !!working,
          select: () => requestDocumentRemoval(documentMenu.document) }] },
      ]} />}
    {removal && <RemovalDialog removal={removal} busy={!!working} error={error}
      dirty={removal.kind === "document" && drafts[removal.item.id] !== undefined}
      onCancel={() => { setRemoval(undefined); setError(""); }} onRemove={() => confirmRemoval(removal)} />}
    {highlightNote && <PdfNoteDialog key={highlightNote.id} title="Highlight note" highlight={highlightNote} busy={!!working} error={error}
      onCancel={() => { setHighlightNote(undefined); setError(""); }} onSave={saveHighlightNote} />}
    {pageNote && <PdfNoteDialog title="Page note" busy={!!working} error={error}
      onCancel={() => { setPageNote(undefined); setError(""); }} onSave={savePageNote} />}
    {shared && <DesktopTeamDialog showSignIn={shared === "sign-in"} returnLabel={returnLabel} onClose={() => {
      setShared(undefined);
      requestAnimationFrame(() => {
        (sharedOrigin.current?.isConnected ? sharedOrigin.current : sharedLauncher.current)?.focus({ preventScroll: true });
        sharedOrigin.current = null;
      });
    }} />}
    {recall && <EvidenceBrowser returnLabel={returnLabel} initialQuery={recall.query} online={recall.online} localTimeline={recall.localTimeline}
      scope={!recall.online && projectId ? { id: projectId, label: activeProject?.title ?? projectId } : undefined}
      onClose={() => setRecall(undefined)} onOpen={hit => {
        setRecall(undefined);
        const scoped = scopeDocuments.find(doc => doc.id === hit.document_id);
        const doc = scoped ?? documents.find(doc => doc.id === hit.document_id);
        if (doc) openDocument(doc, {
          version: hit.version_id, page: hit.page, line: hit.line_start, sectionId: hit.key.slice("section:".length),
          targetToken: ++targetToken.current,
        }, !scoped);
        else setError("This document is no longer in the library. Refresh to see the current list.");
      }} />}
    {historyView && <HistoryDialog returnLabel={returnLabel} initialSettings={historyView.kind !== "timeline"} initialScope={historyView.scope}
      library={path ? { path, switchBlocked, openLibrary: openRecoveredLibrary } : undefined}
      focusSection={historyView.kind === "codex" ? "integrations" : historyView.kind === "review" ? "projects"
        : historyView.kind === "recovery" ? "recovery" : undefined} onClose={() => {
      setHistoryView(undefined);
      setPairedWorkspace(undefined);
      setProjectsRevision(revision => revision + 1);
      if (historyView.origin?.isConnected) historyView.origin.focus({ preventScroll: true });
      else (historyView.kind === "timeline" ? historyLauncher : settingsLauncher).current?.focus({ preventScroll: true });
    }} />}
  </div>;
}

function RemovalDialog({ removal, busy, error, dirty, onCancel, onRemove }: {
  removal: Removal; busy: boolean; error: string; dirty: boolean; onCancel: () => void; onRemove: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const title = `Remove ${removal.kind}`;
  useEffect(() => { ref.current?.showModal(); }, []);
  return <dialog ref={ref} className="entry-dialog" aria-labelledby="removal-title" aria-describedby="removal-description"
    onCancel={event => { event.preventDefault(); if (!busy) onCancel(); }}>
    <h2 id="removal-title">{title}</h2>
    <p className="removal-message" id="removal-description">
      {removal.kind === "project"
        ? <>Remove <strong>{removal.item.title}</strong>, its decisions and iterations, and stop capture authorized through this project. Previously captured activity, the folder and library documents will stay in place.</>
        : <>Remove <strong>{removal.item.title}</strong>, its versions, and its annotations from the workspace.
          {removal.item.source_path ? " The original file will stay in place." : " This removes the workspace copy."}</>}
    </p>
    {dirty && <p className="warning">This also discards your unsaved changes.</p>}
    {error && <p className="warning" role="alert">{error}</p>}
    <div className="dialog-actions">
      <button type="button" className="button button-outline" autoFocus disabled={busy} onClick={onCancel}>Cancel</button>
      <button type="button" className="button button-danger" disabled={busy} onClick={onRemove}>{title}</button>
    </div>
  </dialog>;
}

function InputDialog({ mode, busy, error, onCancel, onSubmit }: {
  mode: DialogKind; busy: boolean; error: string; onCancel: () => void; onSubmit: (value: string) => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [value, setValue] = useState("");
  const fields = {
    note: ["New note", "Title", "Research notes", "Create note"],
    doi: ["Import paper", "DOI", "10.1145/3292500.3330701", "Import paper"],
    collection: ["New collection", "Name", "Reading list", "Create collection"],
    tag: ["Add tag", "Tag", "methods", "Add tag"],
    paths: ["Register paths", "Absolute file paths, one per line", "/home/me/Documents/Spec.md", "Register files"],
    relink: ["Relink file", "New absolute file path", "/home/me/Documents/Spec.md", "Relink file"],
  };
  const [title, label, placeholder, action] = fields[mode];
  useEffect(() => { ref.current?.showModal(); }, []);
  return <dialog ref={ref} className="entry-dialog" onCancel={event => { event.preventDefault(); if (!busy) onCancel(); }} aria-labelledby="dialog-title">
    <form onSubmit={event => {
      event.preventDefault();
      if (!busy && value.trim()) onSubmit(mode === "paths" || mode === "relink" ? value : value.trim());
    }}>
      <h2 id="dialog-title">{title}</h2>
      {mode === "paths" && <p className="dialog-help">The original files stay where they are. Add PDF, Markdown, HTML or text files to your searchable library.</p>}
      {mode === "relink" && <p className="dialog-help">Choose the new location of the original file.</p>}
      <label htmlFor="entry-value">{label}</label>
      {mode === "paths"
        ? <textarea id="entry-value" autoFocus required rows={5} value={value} onChange={event => setValue(event.target.value)}
          placeholder={placeholder} disabled={busy} spellCheck={false} />
        : <input id="entry-value" autoFocus required value={value} onChange={event => setValue(event.target.value)}
          placeholder={placeholder} disabled={busy} />}
      {error && <p className="inline-error" role="alert">{error}</p>}
      <div className="dialog-actions">
        <button type="button" className="button button-outline" disabled={busy} onClick={onCancel}>Cancel</button>
        <button className="button button-primary" disabled={busy || !value.trim()}>{busy ? "Working…" : action}</button>
      </div>
    </form>
  </dialog>;
}
