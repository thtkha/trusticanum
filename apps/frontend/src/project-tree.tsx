import { Check, ChevronDown, ChevronRight, File, FileText, Folder, FolderOpen, Trash2 } from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useState } from "react";
import { client, explain, type Document, type Project, type ProjectDirectoryEntry } from "./client";
import { ContextMenu, contextMenuTrigger, type MenuAnchor, type MenuGroup } from "./context-menu";
import "./project-tree.css";

export const PROJECT_FILE_DRAG_TYPE = "application/x-rusty-knowledge-project-file";

interface BrowserProps {
  project: Project;
  folder: string;
  collections: string[];
  documents: Document[];
  revision: number;
  onOpen: (entry: ProjectDirectoryEntry) => Promise<void>;
  onAddToCollection: (entry: ProjectDirectoryEntry, collection: string) => Promise<void>;
  onRemoveDocument: (document: Document) => void;
}

type FileMenu = MenuAnchor & { entry: ProjectDirectoryEntry };

interface TreeProps {
  projectId: string;
  folder: string;
  registered: Map<string, Document>;
  revision: number;
  busy: boolean;
  openFile: (entry: ProjectDirectoryEntry) => void;
  openMenu: (menu: FileMenu) => void;
}

function registeredFiles(root: string | null, documents: Document[]) {
  const files = new Map<string, Document>();
  if (!root) return files;
  const separator = root.startsWith("/") || !root.includes("\\") ? "/" : "\\";
  const prefix = root.endsWith(separator) ? root : root + separator;
  for (const doc of documents) {
    if (!doc.source_path?.startsWith(prefix)) continue;
    files.set(doc.source_path.slice(prefix.length), doc);
  }
  return files;
}

export function ProjectTree({ project, folder, collections, documents, revision, onOpen, onAddToCollection, onRemoveDocument }: BrowserProps) {
  const [menu, setMenu] = useState<FileMenu>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const registered = useMemo(() => registeredFiles(folder, documents), [folder, documents]);

  function run(action: () => Promise<void>) {
    setError("");
    setBusy(true);
    void action().catch(reason => setError(explain(reason))).finally(() => setBusy(false));
  }

  const closeMenu = useCallback(() => setMenu(undefined), []);

  const menuDocument = menu && registered.get(menu.entry.path);
  const groups: MenuGroup[] = menu ? [{ items: [
    { label: "Open file", icon: <FileText />, select: () => run(() => onOpen(menu.entry)) },
  ] }] : [];
  if (menu?.entry.supported) groups.push({
    label: "Add to collection",
    empty: collections.length ? undefined : "Create a collection first.",
    items: collections.map(name => ({
      label: name, disabled: menuDocument?.collections.includes(name),
      icon: menuDocument?.collections.includes(name) ? <Check /> : undefined,
      select: () => run(() => onAddToCollection(menu.entry, name)),
    })),
  });
  if (menuDocument) groups.push({ items: [{
    label: "Remove document", icon: <Trash2 />, danger: true, select: () => onRemoveDocument(menuDocument),
  }] });

  return <div className="project-tree" aria-label="Project folder tree">
    {error && <p className="project-tree-status" role="alert">{error}</p>}
    <DirectoryEntries key={JSON.stringify([project.id, folder])} projectId={project.id} folder={folder}
      registered={registered} revision={revision} busy={busy} openFile={entry => run(() => onOpen(entry))}
      openMenu={setMenu} />
    {menu && <ContextMenu label={`Actions for ${menu.entry.name}`} anchor={menu} groups={groups} onClose={closeMenu} />}
  </div>;
}

function DirectoryEntries({ directory, ...tree }: TreeProps & { directory?: string }) {
  const [listing, setListing] = useState<{ entries: ProjectDirectoryEntry[] } | { error: string }>();
  const { projectId, folder, revision } = tree;

  useEffect(() => {
    let active = true;
    client.listProjectDirectory(projectId, directory, folder).then(entries => {
      if (active) setListing({ entries });
    }).catch(error => {
      if (active) setListing({ error: explain(error) });
    });
    return () => { active = false; };
  }, [projectId, folder, directory, revision]);

  if (!listing) return <p className="project-tree-status" role="status">Loading folder…</p>;
  if ("error" in listing) return <p className="project-tree-status" role="alert">{listing.error}</p>;
  if (!listing.entries.length) return <p className="project-tree-status">Folder is empty.</p>;

  return <ul className="project-tree-entries">
    {listing.entries.map(entry => <li key={entry.path}>
      {entry.kind === "directory"
        ? <FolderEntry entry={entry} {...tree} />
        : <FileEntry entry={entry} {...tree} />}
    </li>)}
  </ul>;
}

function FolderEntry({ entry, ...tree }: TreeProps & { entry: ProjectDirectoryEntry }) {
  const [expanded, setExpanded] = useState(false);
  const contentsId = useId();
  return <>
    <button className="project-tree-row project-tree-folder" type="button" title={entry.name} aria-expanded={expanded}
      aria-controls={expanded ? contentsId : undefined}
      onClick={() => setExpanded(current => !current)}
      onKeyDown={event => {
        if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
        event.preventDefault();
        setExpanded(event.key === "ArrowRight");
      }}>
      {expanded ? <ChevronDown aria-hidden /> : <ChevronRight aria-hidden />}
      {expanded ? <FolderOpen aria-hidden /> : <Folder aria-hidden />}
      <span>{entry.name}</span>
    </button>
    {expanded && <div className="project-tree-children" id={contentsId}><DirectoryEntries directory={entry.path} {...tree} /></div>}
  </>;
}

function FileEntry({ entry, projectId, folder, registered, busy, openFile, openMenu }: TreeProps & { entry: ProjectDirectoryEntry }) {
  const document = registered.get(entry.path);
  if (entry.kind !== "file") return <span className="project-tree-row project-tree-file unsupported"
    title={`${entry.name} · Unavailable in the workspace`}>
    <File aria-hidden /><span>{entry.name}</span>
  </span>;
  if (!entry.supported) return <button className="project-tree-row project-tree-file read-only" type="button"
    title={`${entry.name} · Open read-only preview`} aria-description="Read-only preview"
    aria-disabled={busy} onClick={() => { if (!busy) openFile(entry); }}
    {...contextMenuTrigger(anchor => openMenu({ entry, ...anchor }), busy)}>
    <File aria-hidden /><span>{entry.name}</span>
  </button>;

  return <button className="project-tree-row project-tree-file supported" type="button"
    title={document ? `${entry.name} · In library` : entry.name} draggable={!busy}
    aria-description={document ? "Registered in library" : "Open and register in library"}
    aria-disabled={busy} onClick={() => { if (!busy) openFile(entry); }}
    {...contextMenuTrigger(anchor => openMenu({ entry, ...anchor }), busy)}
    onDragStart={event => {
      if (busy) {
        event.preventDefault();
        return;
      }
      event.dataTransfer.effectAllowed = "copy";
      event.dataTransfer.setData(PROJECT_FILE_DRAG_TYPE, JSON.stringify({ projectId, folder, path: entry.path }));
    }}>
    <FileText aria-hidden /><span>{entry.name}</span>
    {document && <Check className="project-tree-registered" aria-hidden="true" />}
  </button>;
}

