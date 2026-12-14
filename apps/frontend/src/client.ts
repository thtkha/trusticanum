import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { WorkspaceSession } from "./session";

export interface ResearchMetadata {
  identifier: string;
  title: string;
  authors: string[];
  published: string | null;
  source_url: string;
}

export interface Document {
  id: string;
  title: string;
  kind: string;
  source: string;
  source_path: string | null;
  version_id: string;
  managed: boolean;
  attachment: string | null;
  tags: string[];
  collections: string[];
  research: ResearchMetadata | null;
  extraction_error: string | null;
}

export interface Version {
  id: string;
  source: string;
  attachment: string | null;
  retained_format?: "md" | "txt" | "html" | "pdf";
  extraction_error: string | null;
}

export interface Passage {
  document_id: string;
  version_id: string;
  section_id: string;
  title: string;
  source: string;
  heading: string | null;
  anchor: string | null;
  page: number | null;
  line_start: number | null;
  line_end: number | null;
  excerpt: string;
}

interface LibraryInfo {
  path: string;
  documents: Document[];
  collections: string[];
  session: WorkspaceSession | null;
}

export interface PdfBacklink {
  note_id: string;
  note_title: string;
  note_version_id: string;
  version_id: string;
  page: number;
}

export interface PdfRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PdfSelection {
  page: number;
  rects: PdfRect[];
  quote: string;
}

export interface PdfHighlight extends PdfSelection {
  id: string;
  document_id: string;
  version_id: string;
  color: string;
  note: string | null;
}

export type PdfDrawingKind = "pen" | "line" | "arrow" | "rectangle" | "ellipse" | "note";

export interface PdfPoint {
  x: number;
  y: number;
}

export interface PdfDrawingInput {
  kind: PdfDrawingKind;
  page: number;
  points: PdfPoint[];
  color: string;
  width: number;
  note: string | null;
}

export interface PdfDrawing extends PdfDrawingInput {
  id: string;
  document_id: string;
  version_id: string;
}

export interface PdfEraseInput {
  highlight_ids: string[];
  drawing_ids: string[];
}

export interface PreviewSection {
  id: string;
  heading: string | null;
  page?: number | null;
  line_start: number | null;
  line_end: number | null;
  text: string;
}

export interface Project {
  id: string;
  title: string;
  brief: string;
  working_directory: string | null;
  working_folders?: string[];
  archived_at_ms?: number | null;
}

export interface ProjectDirectoryEntry {
  name: string;
  path: string;
  kind: "directory" | "file" | "other";
  supported: boolean;
}

export interface ProjectFilePreview {
  text: string;
  truncated: boolean;
  highlights?: Array<{ start: number; end: number; light: string; dark: string }>;
}

export type RecordKind = "decision" | "iteration";
export type RecordStatus = "proposed" | "accepted" | "superseded";
export type RecordCapture = "unspecified" | "at_the_time" | "reported_later" | "inferred" | "rationale_unknown";

interface RecordContent {
  title: string;
  summary: string;
  rationale: string;
  alternatives: string[];
  references: string[];
  verification: string[];
  open_work: string[];
  revision?: string | null;
  status: RecordStatus;
  supersedes?: string | null;
  capture?: RecordCapture;
  occurred_on?: string | null;
}

export interface RecordInput extends RecordContent {
  record_id?: string;
  expected_version_id?: string;
}

export interface ProjectRecord extends RecordContent {
  id: string;
  project_id: string;
  version_id: string;
  kind: RecordKind;
  actor: string;
  created_at: string;
}

export interface ProjectContext {
  project: Project;
  records: ProjectRecord[];
  missing: boolean;
}

export type CitationTarget = { kind: "page"; page: number } | { kind: "highlight"; highlight_id: string };

interface DocumentDetails {
  document: Document;
  versions: Version[];
}

export interface ImportBatch {
  documents: Document[];
  errors: string[];
}

export type FileDropEvent =
  | { state: "hover"; count: number }
  | { state: "leave" }
  | { state: "importing"; library_path: string; count: number }
  | { state: "finished"; library_path: string; result: { Ok: ImportBatch } | { Err: string } }
  | { state: "rejected"; message: string };

interface SearchResponse {
  requested_mode: "keyword" | "semantic" | "hybrid";
  effective_mode: "keyword" | "semantic" | "hybrid";
  fallback_used: boolean;
  fallback_reason: string | null;
  results: Passage[];
}

export interface SemanticStatus {
  enabled: boolean;
  available: boolean;
  model_installed: boolean;
  ready: boolean;
  job: {
    phase: "preparing" | "indexing" | "error";
    completed?: number;
    total?: number;
    message?: string;
  } | null;
  error?: string | null;
}

interface KnowledgeClient {
  getLibrary(): Promise<LibraryInfo>;
  listDocuments(): Promise<Document[]>;
  createCollection(name: string): Promise<string[]>;
  addToCollection(documentId: string, name: string): Promise<Document>;
  addTag(documentId: string, name: string): Promise<Document>;
  pdfBacklinks(documentId: string): Promise<PdfBacklink[]>;
  readWorkspaceSession(libraryPath: string): Promise<WorkspaceSession | null>;
  saveWorkspaceSession(libraryPath: string, session: WorkspaceSession): Promise<void>;
  inspectDocument(documentId: string): Promise<DocumentDetails>;
  removeDocument(documentId: string): Promise<void>;
  registerFiles(projectId?: string): Promise<ImportBatch>;
  registerPaths(paths: string[], projectId?: string): Promise<ImportBatch>;
  refreshRegisteredFile(documentId: string): Promise<Document>;
  relinkRegisteredFile(documentId: string, path: string): Promise<Document>;
  onFileDrop(handler: (event: FileDropEvent) => void): Promise<() => void>;
  importPaper(identifier: string): Promise<Document>;
  createNote(title: string): Promise<Document>;
  getNote(documentId: string, versionId: string): Promise<string>;
  saveNote(documentId: string, expectedVersionId: string, content: string): Promise<Document>;
  composeCitation(pdfId: string, versionId: string, target: CitationTarget, content: string): Promise<string>;
  composeRemoveCitation(content: string, citationStart: number): Promise<string>;
  listProjects(): Promise<Project[]>;
  chooseProjectDirectory(): Promise<string | null>;
  openProjectDirectory(projectId: string, folder?: string): Promise<void>;
  createProject(title: string, brief: string, workingDirectory: string): Promise<Project>;
  removeProject(projectId: string): Promise<void>;
  setProjectArchived(projectId: string, archived: boolean, expectedFolder: string | null, expectedFolders?: string[]): Promise<Project>;
  setProjectDirectory(projectId: string, workingDirectory: string | null): Promise<Project>;
  addProjectFolder(projectId: string, folder: string): Promise<Project>;
  removeProjectFolder(projectId: string, folder: string): Promise<Project>;
  suggestProjectsForFolder(folder: string): Promise<Project[]>;
  listProjectDocuments(projectId: string): Promise<Document[]>;
  listProjectDirectory(projectId: string, directory?: string, folder?: string): Promise<ProjectDirectoryEntry[]>;
  readProjectFile(projectId: string, path: string, folder?: string): Promise<ProjectFilePreview>;
  registerProjectFile(projectId: string, path: string, collection?: string, folder?: string): Promise<Document>;
  setProjectDocument(projectId: string, documentId: string, attached: boolean): Promise<void>;
  listProjectRecords(projectId: string, offset: number, limit: number): Promise<ProjectRecord[]>;
  getProjectRecord(projectId: string, recordId: string, versionId: string | null): Promise<ProjectRecord>;
  listProjectRecordVersions(projectId: string, recordId: string): Promise<ProjectRecord[]>;
  recordProject(projectId: string, kind: RecordKind, input: RecordInput, actor: string): Promise<ProjectRecord>;
  getProjectContext(projectId: string, query: string, revision: string | null, limit: number): Promise<ProjectContext>;
  readPdf(documentId: string, versionId: string): Promise<ArrayBuffer>;
  listPdfHighlights(documentId: string, versionId: string): Promise<PdfHighlight[]>;
  createPdfHighlight(documentId: string, versionId: string, selection: PdfSelection & { color: string }): Promise<PdfHighlight>;
  updatePdfHighlightNote(documentId: string, versionId: string, highlightId: string, note: string | null): Promise<void>;
  removePdfHighlight(documentId: string, versionId: string, highlightId: string): Promise<void>;
  listPdfDrawings(documentId: string, versionId: string): Promise<PdfDrawing[]>;
  createPdfDrawing(documentId: string, versionId: string, input: PdfDrawingInput): Promise<PdfDrawing>;
  erasePdfMarks(documentId: string, versionId: string, input: PdfEraseInput): Promise<void>;
  readPreview(documentId: string, versionId: string): Promise<PreviewSection[]>;
  search(query: string, limit: number, projectId?: string): Promise<SearchResponse>;
  semanticStatus(libraryPath: string): Promise<SemanticStatus>;
}

export const client: KnowledgeClient = {
  getLibrary: () => invoke("library_info"),
  listDocuments: () => invoke("list_documents"),
  createCollection: (name) => invoke("create_collection", { name }),
  addToCollection: (documentId, name) => invoke("add_to_collection", { documentId, name }),
  addTag: (documentId, name) => invoke("add_tag", { documentId, name }),
  pdfBacklinks: (documentId) => invoke("pdf_backlinks", { documentId }),
  readWorkspaceSession: libraryPath => invoke("read_workspace_session", { libraryPath }),
  saveWorkspaceSession: (libraryPath, session) => invoke("save_workspace_session", { libraryPath, session }),
  inspectDocument: (documentId) => invoke("inspect_document", { documentId }),
  removeDocument: documentId => invoke("remove_document", { documentId }),
  registerFiles: projectId => invoke("register_files", { projectId }),
  registerPaths: (paths, projectId) => invoke("register_paths", { paths, projectId }),
  refreshRegisteredFile: documentId => invoke("refresh_registered_file", { documentId }),
  relinkRegisteredFile: (documentId, path) => invoke("relink_registered_file", { documentId, path }),
  onFileDrop: handler => listen<FileDropEvent>("workspace-file-drop", event => handler(event.payload), { target: "main" }),
  importPaper: (identifier) => invoke("import_paper", { identifier }),
  createNote: (title) => invoke("create_note", { title }),
  getNote: (documentId, versionId) => invoke("get_note", { documentId, versionId }),
  saveNote: (documentId, expectedVersionId, content) =>
    invoke("save_note", { documentId, expectedVersionId, content }),
  composeCitation: (pdfId, versionId, target, content) =>
    invoke("compose_citation", { pdfId, versionId, target, content }),
  composeRemoveCitation: (content, citationStart) =>
    invoke("compose_remove_citation", { content, citationStart }),
  listProjects: () => invoke("list_projects"),
  chooseProjectDirectory: () => invoke("choose_project_directory"),
  openProjectDirectory: (projectId, folder) => invoke("open_project_directory", { projectId, folder }),
  createProject: (title, brief, workingDirectory) => invoke("create_project", { title, brief, workingDirectory }),
  removeProject: projectId => invoke("remove_project", { projectId }),
  setProjectArchived: (projectId, archived, expectedFolder, expectedFolders) => invoke("set_project_archived", { projectId, archived, expectedFolder, expectedFolders }),
  setProjectDirectory: (projectId, workingDirectory) => invoke("set_project_directory", { projectId, workingDirectory }),
  addProjectFolder: (projectId, folder) => invoke("add_project_folder", { projectId, folder }),
  removeProjectFolder: (projectId, folder) => invoke("remove_project_folder", { projectId, folder }),
  suggestProjectsForFolder: folder => invoke("suggest_projects_for_folder", { folder }),
  listProjectDocuments: projectId => invoke("list_project_documents", { projectId }),
  listProjectDirectory: (projectId, directory, folder) => invoke("list_project_directory", { projectId, directory, folder }),
  readProjectFile: (projectId, path, folder) => invoke("read_project_file", { projectId, path, folder }),
  registerProjectFile: (projectId, path, collection, folder) => invoke("register_project_file", { projectId, path, collection, folder }),
  setProjectDocument: (projectId, documentId, attached) => invoke("set_project_document", { projectId, documentId, attached }),
  listProjectRecords: (projectId, offset, limit) => invoke("list_project_records", { projectId, offset, limit }),
  getProjectRecord: (projectId, recordId, versionId) => invoke("get_project_record", { projectId, recordId, versionId }),
  listProjectRecordVersions: (projectId, recordId) => invoke("list_project_record_versions", { projectId, recordId }),
  recordProject: (projectId, kind, input, actor) => invoke("record_project", { projectId, kind, input, actor }),
  getProjectContext: (projectId, query, revision, limit) => invoke("get_project_context", { projectId, query, revision, limit }),
  readPdf: (documentId, versionId) => invoke("read_pdf", { documentId, versionId }),
  listPdfHighlights: (documentId, versionId) => invoke("list_pdf_highlights", { documentId, versionId }),
  createPdfHighlight: (documentId, versionId, selection) =>
    invoke("create_pdf_highlight", { documentId, versionId, input: { ...selection, note: null } }),
  updatePdfHighlightNote: (documentId, versionId, highlightId, note) =>
    invoke("update_pdf_highlight_note", { documentId, versionId, highlightId, note }),
  removePdfHighlight: (documentId, versionId, highlightId) =>
    invoke("remove_pdf_highlight", { documentId, versionId, highlightId }),
  listPdfDrawings: (documentId, versionId) => invoke("list_pdf_drawings", { documentId, versionId }),
  createPdfDrawing: (documentId, versionId, input) =>
    invoke("create_pdf_drawing", { documentId, versionId, input }),
  erasePdfMarks: (documentId, versionId, input) =>
    invoke("erase_pdf_marks", { documentId, versionId, input }),
  readPreview: (documentId, versionId) => invoke("read_preview", { documentId, versionId }),
  search: (query, limit, projectId) => invoke("search", { query, limit, projectId }),
  semanticStatus: libraryPath => invoke("semantic_status", { libraryPath }),
};

export function explain(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
