use std::path::PathBuf;

use anyhow::bail;
use rmcp::handler::server::router::tool::ToolRouter;
use serde_json::Map;

use super::{
    CallToolResult, Deserialize, DocumentParams, LibraryServer, MAX_RESULT_BYTES, MAX_RESULTS,
    MAX_SECTION_CHARS, Parameters, Result, Serialize, Value, ensure, json, schemars, tool,
    tool_error, tool_router,
};
use crate::{
    git_evidence::GitPin,
    journal::Journal,
    projects::{ProjectContext, RecordInput, RecordKind},
    semantic_job,
    workspace::{PdfDrawingInput, PdfEraseInput, PdfHighlightInput},
};

const MAX_PAGE_ITEMS: usize = 100;
const DEFAULT_PAGE_ITEMS: usize = 20;
const MAX_PDF_CHUNK_BYTES: usize = 24 * 1024;
const MAX_CONTEXT_ITEMS: usize = 20;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectIdParams {
    project_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ArchiveProjectParams {
    project_id: String,
    archived: bool,
    /// Exact primary folder returned by list_projects (single-folder compatibility).
    expected_folder: Option<String>,
    /// Whole ordered working_folders list from list_projects for a multi-folder project.
    expected_folders: Option<Vec<String>>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectFolderParams {
    project_id: String,
    /// Existing folder inside the configured import root for linking, or the exact working_folders path to unlink.
    folder: PathBuf,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct LinkRepositoryParams {
    project_id: String,
    /// Existing Git working tree within the configured import root.
    path: PathBuf,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct PinGitParams {
    project_id: String,
    input: GitPin,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenGitParams {
    project_id: String,
    /// Pinned Git reference previously attached to a project record.
    reference: String,
}

pub(super) fn extend_routes(
    tools: &mut ToolRouter<LibraryServer>,
    writable: bool,
    file_import: bool,
) {
    tools.merge(LibraryServer::workspace_reads());
    if !file_import {
        tools.disable_route("list_project_directory");
        tools.disable_route("read_project_file");
    }
    if writable {
        tools.merge(LibraryServer::workspace_writes());
        if !file_import {
            tools.disable_route("import_file");
            tools.disable_route("register_file");
            tools.disable_route("register_project_file");
            tools.disable_route("refresh_registered_file");
            tools.disable_route("relink_registered_file");
            tools.disable_route("link_git_repository");
            tools.disable_route("pin_git_evidence");
            tools.disable_route("add_project_folder");
            tools.disable_route("remove_project_folder");
        }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadProjectFileParams {
    project_id: String,
    /// Exact linked working folder returned by list_projects. Omit to use the first folder.
    folder: Option<String>,
    /// Path within the project's linked working directory.
    path: String,
    /// Pass next_cursor to continue the same project file preview. Omit to restart.
    cursor: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema, Default)]
#[serde(deny_unknown_fields)]
struct PageParams {
    /// Offset from the previous page. Defaults to zero.
    offset: Option<usize>,
    /// Maximum items, 1 to 100. Defaults to 20.
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct InspectParams {
    document_id: String,
    /// Version list offset from the previous page.
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct VersionPageParams {
    document_id: String,
    version_id: String,
    /// Item offset from the previous page.
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadNoteParams {
    document_id: String,
    version_id: String,
    /// Character offset from the previous result. Defaults to zero.
    offset: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListNoteCitationsParams {
    document_id: String,
    version_id: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveCitationParams {
    document_id: String,
    expected_version_id: String,
    /// The zero-based UTF-8 byte position returned by list_note_citations for this note version.
    citation_start: usize,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadPreviewParams {
    document_id: String,
    version_id: String,
    /// Zero-based index of the preview section. Defaults to zero.
    section_offset: Option<usize>,
    /// Character offset within that section. Defaults to zero.
    offset: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadPdfParams {
    document_id: String,
    version_id: String,
    /// Byte offset from the previous chunk. Defaults to zero.
    offset: Option<usize>,
    /// Maximum bytes in the decoded chunk, 1 to 24576. Defaults to 24576.
    length: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ResolveCitationParams {
    /// A versioned knowledge://pdf citation from a saved note.
    uri: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectParams {
    project_id: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectDirectoryParams {
    project_id: String,
    /// Exact linked working folder returned by list_projects. Omit to use the first folder.
    folder: Option<String>,
    /// Path within the working directory. Omit to browse the root.
    directory: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectFileParams {
    project_id: String,
    /// Exact linked working folder returned by list_projects. Omit to use the first folder.
    folder: Option<String>,
    /// File path within the working directory.
    path: String,
    collection: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectSearchParams {
    project_id: String,
    /// Words or phrase to look up.
    query: String,
    /// Number of results, 1 to 30. Defaults to 10.
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetProjectDirectoryParams {
    project_id: String,
    /// Existing working directory inside the configured import root. Omit to unlink it.
    working_directory: Option<PathBuf>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetProjectDocumentParams {
    project_id: String,
    /// Existing library document ID.
    document_id: String,
    /// Set true to attach or false to remove the explicit association.
    attached: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectRecordParams {
    project_id: String,
    record_id: String,
    /// Omit this to retrieve the latest version of the record.
    version_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectRecordVersionsParams {
    project_id: String,
    record_id: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectContextParams {
    project_id: String,
    /// Code path, symbol, issue, commit, record ID, or plain-language question.
    #[serde(default)]
    query: String,
    /// An exact recorded implementation revision, if historical context is needed.
    revision: Option<String>,
    /// Number of records, 1 to 20. Defaults to 5.
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NameParams {
    name: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct DocumentNameParams {
    document_id: String,
    name: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportFileParams {
    /// A local file under the configured import root. Relative paths start at the import root.
    path: PathBuf,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RelinkRegisteredFileParams {
    /// Existing registered document whose identity and history are retained.
    document_id: String,
    /// New location under the configured import root.
    path: PathBuf,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportPaperParams {
    /// DOI or arXiv identifier.
    identifier: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewNoteParams {
    title: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveNoteParams {
    document_id: String,
    expected_version_id: String,
    content: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CitePageParams {
    /// The source PDF document.
    document_id: String,
    version_id: String,
    /// Page number starting at one.
    page: u32,
    /// The destination managed Markdown note.
    note_id: String,
    expected_version_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendHighlightParams {
    /// The source PDF document.
    document_id: String,
    version_id: String,
    highlight_id: String,
    /// The destination managed Markdown note.
    note_id: String,
    expected_version_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateHighlightParams {
    document_id: String,
    version_id: String,
    input: PdfHighlightInput,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateHighlightParams {
    document_id: String,
    version_id: String,
    highlight_id: String,
    /// Omit the note or pass null to clear it.
    note: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveHighlightParams {
    document_id: String,
    version_id: String,
    highlight_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateDrawingParams {
    document_id: String,
    version_id: String,
    input: PdfDrawingInput,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct EraseMarksParams {
    document_id: String,
    version_id: String,
    input: PdfEraseInput,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveSessionParams {
    /// Session settings object for the session selected at launch.
    session: Map<String, Value>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateProjectParams {
    title: String,
    #[serde(default)]
    brief: String,
    /// Optional existing working directory inside the configured import root.
    working_directory: Option<PathBuf>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RecordProjectParams {
    project_id: String,
    input: RecordInput,
}

#[tool_router(router = workspace_reads)]
impl LibraryServer {
    #[tool(
        description = "List the Git repositories available to this project, including its working directory when it is a Git working tree.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_git_repositories(
        &self,
        Parameters(params): Parameters<ProjectIdParams>,
    ) -> CallToolResult {
        let root = self.import_root.clone();
        self.workspace_call(move |workspace| {
            workspace.list_git_repositories_scoped(&params.project_id, root.as_deref())
        })
        .await
    }

    #[tool(
        description = "Open the commit and exact source lines of a pinned Git reference.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn open_git_evidence(
        &self,
        Parameters(params): Parameters<OpenGitParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            workspace.open_git_evidence(&params.project_id, &params.reference)
        })
        .await
    }

    #[tool(
        description = "Read the selected library's bundled semantic search readiness and automatic indexing progress.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn semantic_search_status(&self) -> CallToolResult {
        self.workspace_call(|workspace| semantic_job::status(workspace.root()))
            .await
    }

    #[tool(
        description = "Identify the selected library, named workspace session, and granted operations.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn library_info(&self) -> CallToolResult {
        let session = self.session.clone();
        let writable = self.write_actor.is_some();
        let file_import = self.import_root.is_some();
        self.workspace_call(move |workspace| {
            Ok(json!({
                "path": workspace.root(),
                "session": session,
                "writes_allowed": writable,
                "file_import_allowed": file_import,
            }))
        })
        .await
    }

    #[tool(
        description = "Browse documents in the library, including tags and collection membership.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_documents(&self, Parameters(params): Parameters<PageParams>) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page("documents", workspace.list()?, params.offset, params.limit)
        })
        .await
    }

    #[tool(
        description = "Inspect one document and browse its available versions.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn inspect_document(
        &self,
        Parameters(params): Parameters<InspectParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            let detail = workspace.inspect(&params.document_id)?;
            let mut response = page("versions", detail.versions, params.offset, params.limit)?;
            response["document"] = serde_json::to_value(detail.document)?;
            Ok(response)
        })
        .await
    }

    #[tool(
        description = "Read a Markdown note at an exact version in bounded character chunks.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_note(&self, Parameters(params): Parameters<ReadNoteParams>) -> CallToolResult {
        self.workspace_call(move |workspace| {
            let note = workspace.get_note(&params.document_id, &params.version_id)?;
            let offset = params.offset.unwrap_or_default();
            let (text, next_offset) = text_chunk(&note, offset)?;
            Ok(json!({
                "document_id": params.document_id,
                "version_id": params.version_id,
                "text": text,
                "offset": offset,
                "next_offset": next_offset,
            }))
        })
        .await
    }

    #[tool(
        description = "List individual PDF citation occurrences in an exact Markdown note version. Each start is a zero-based UTF-8 byte position for remove_citation.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_note_citations(
        &self,
        Parameters(params): Parameters<ListNoteCitationsParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page(
                "citations",
                workspace.note_citations(&params.document_id, &params.version_id)?,
                params.offset,
                params.limit,
            )
        })
        .await
    }

    #[tool(
        description = "Read a normalized preview section from an exact plain text, HTML, or restored version without its original.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn read_preview(
        &self,
        Parameters(params): Parameters<ReadPreviewParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            let sections = workspace.read_preview(&params.document_id, &params.version_id)?;
            let section_offset = params.section_offset.unwrap_or_default();
            let offset = params.offset.unwrap_or_default();
            let section = if let Some(section) = sections.get(section_offset) {
                let (text, next_offset) = text_chunk(&section.text, offset)?;
                Some(json!({
                    "id": section.id, "source": section.source, "heading": section.heading,
                    "anchor": section.anchor, "page": section.page, "line_start": section.line_start,
                    "line_end": section.line_end, "text": text, "offset": offset,
                    "next_offset": next_offset,
                }))
            } else {
                ensure!(
                    section_offset == sections.len() && offset == 0,
                    "offset exceeds the preview"
                );
                None
            };
            Ok(json!({
                "document_id": params.document_id,
                "version_id": params.version_id,
                "section": section,
                "section_offset": section_offset,
                "next_section_offset": (section_offset + 1 < sections.len()).then_some(section_offset + 1),
            }))
        })
        .await
    }

    #[tool(
        description = "Read bytes from a specific original PDF version as a bounded base64 chunk.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn read_pdf(&self, Parameters(params): Parameters<ReadPdfParams>) -> CallToolResult {
        self.workspace_call(move |workspace| {
            let offset = params.offset.unwrap_or_default();
            let length = params.length.unwrap_or(MAX_PDF_CHUNK_BYTES);
            ensure!(
                (1..=MAX_PDF_CHUNK_BYTES).contains(&length),
                "length must be between 1 and {MAX_PDF_CHUNK_BYTES}"
            );
            let pdf = workspace.read_pdf(&params.document_id, &params.version_id)?;
            ensure!(offset <= pdf.len(), "offset exceeds the PDF size");
            let end = offset.saturating_add(length).min(pdf.len());
            Ok(json!({
                "document_id": params.document_id,
                "version_id": params.version_id,
                "mime_type": "application/pdf",
                "encoding": "base64",
                "data": base64(&pdf[offset..end]),
                "offset": offset,
                "next_offset": (end < pdf.len()).then_some(end),
                "byte_length": pdf.len(),
            }))
        })
        .await
    }

    #[tool(
        description = "Resolve a knowledge://pdf citation to its exact available PDF version and page.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn resolve_pdf_citation(
        &self,
        Parameters(params): Parameters<ResolveCitationParams>,
    ) -> CallToolResult {
        self.read(move |library| {
            let (document_id, version_id, page) = pdf_citation(&params.uri)?;
            library.verify_pdf_page(&document_id, &version_id, page)?;
            Ok(json!({ "document_id": document_id, "version_id": version_id, "page": page }))
        })
        .await
    }

    #[tool(
        description = "Find managed Markdown notes that cite the document's PDF pages.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn pdf_backlinks(&self, Parameters(params): Parameters<InspectParams>) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page(
                "backlinks",
                workspace.pdf_backlinks(&params.document_id)?,
                params.offset,
                params.limit,
            )
        })
        .await
    }

    #[tool(
        description = "Browse highlights and their comments at one exact PDF version.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_pdf_highlights(
        &self,
        Parameters(params): Parameters<VersionPageParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page(
                "highlights",
                workspace.list_pdf_highlights(&params.document_id, &params.version_id)?,
                params.offset,
                params.limit,
            )
        })
        .await
    }

    #[tool(
        description = "Browse drawings and page notes at one exact PDF version.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_pdf_drawings(
        &self,
        Parameters(params): Parameters<VersionPageParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page(
                "drawings",
                workspace.list_pdf_drawings(&params.document_id, &params.version_id)?,
                params.offset,
                params.limit,
            )
        })
        .await
    }

    #[tool(
        description = "Read the tabs, panes, and other settings saved for the selected workspace session.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_workspace_session(&self) -> CallToolResult {
        let name = self.session.clone();
        self.workspace_call(move |workspace| {
            Ok(json!({ "name": name, "session": workspace.get_session(&name)? }))
        })
        .await
    }

    #[tool(
        description = "Browse active and archived projects with their briefs and linked working directories.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_projects(&self, Parameters(params): Parameters<PageParams>) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page(
                "projects",
                workspace.list_projects()?,
                params.offset,
                params.limit,
            )
        })
        .await
    }

    #[tool(
        description = "List a project's documents. Includes explicit attachments and registered files in the linked working directory.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_project_documents(
        &self,
        Parameters(params): Parameters<ProjectParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page(
                "documents",
                workspace.list_project_documents(&params.project_id)?,
                params.offset,
                params.limit,
            )
        })
        .await
    }

    #[tool(
        description = "Browse live entries in the project's working directory within the configured import root. Files are listed without registration.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_project_directory(
        &self,
        Parameters(params): Parameters<ProjectDirectoryParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Browsing a project directory requires a configured import root");
        };
        self.workspace_call(move |workspace| {
            let entries = workspace.list_project_directory_at(
                &params.project_id,
                params.folder.as_deref(),
                params.directory.as_deref(),
                Some(&root),
            )?;
            page("entries", entries, params.offset, params.limit)
        })
        .await
    }

    #[tool(
        description = "Page through the desktop's UTF-8 preview (first 512 KiB) within the configured import root. Follow next_cursor until absent or null; source_truncated means more exists outside this preview.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn read_project_file(
        &self,
        Parameters(params): Parameters<ReadProjectFileParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Reading a project file requires a configured import root");
        };
        self.workspace_call(move |workspace| {
            let (folder, preview) = workspace.scoped_project_file(
                &params.project_id,
                params.folder.as_deref(),
                &params.path,
                Some(&root),
            )?;
            // JSON can encode quotes, tabs, and line breaks with two bytes per byte of text.
            let limit = MAX_RESULT_BYTES / 2 - 128;
            if params.cursor.is_none() && preview.text.len() <= limit {
                return Ok(json!(preview));
            }
            let fingerprint = crate::library::digest(&serde_json::to_vec(&(
                params.project_id,
                folder,
                params.path,
                &preview,
            ))?);
            let text = &preview.text;
            let start = if let Some(cursor) = params.cursor {
                let Some((offset, id)) = cursor.split_once(':') else {
                    bail!("Invalid preview cursor");
                };
                let offset = offset.parse::<usize>()?;
                ensure!(
                    id == fingerprint
                        && offset > 0
                        && offset < text.len()
                        && text.is_char_boundary(offset),
                    "Preview changed or cursor is invalid. Restart without a cursor."
                );
                offset
            } else {
                0
            };
            let end = text.floor_char_boundary((start + limit).min(text.len()));
            let next = (end < text.len()).then(|| format!("{end}:{fingerprint}"));
            Ok(json!({
                "text": &text[start..end],
                "truncated": preview.truncated || next.is_some(),
                "source_truncated": preview.truncated,
                "next_cursor": next,
            }))
        })
        .await
    }

    #[tool(
        description = "Search indexed passages in one project's documents by keyword and return excerpts with versioned source locations.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn search_project(
        &self,
        Parameters(params): Parameters<ProjectSearchParams>,
    ) -> CallToolResult {
        let limit = params.limit.unwrap_or(10);
        if !(1..=MAX_RESULTS).contains(&limit) {
            return tool_error(format!("limit must be between 1 and {MAX_RESULTS}"));
        }
        let query = params.query.trim();
        if query.is_empty() || query.len() > 4096 {
            return tool_error("query must contain between 1 and 4,096 bytes");
        }
        let query = query.to_owned();
        self.workspace_call(move |workspace| {
            workspace.search_project(&params.project_id, &query, limit)
        })
        .await
    }

    #[tool(
        description = "Browse current decision and iteration records in one project.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_project_records(
        &self,
        Parameters(params): Parameters<ProjectParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            let (offset, limit) = page_range(params.offset, params.limit)?;
            // Look ahead with a single-item read so limit 100 still honors the service limit.
            let records = workspace.list_project_records(&params.project_id, offset, limit)?;
            let next_offset = if records.len() == limit
                && !workspace
                    .list_project_records(&params.project_id, offset.saturating_add(limit), 1)?
                    .is_empty()
            {
                Some(offset.saturating_add(limit))
            } else {
                None
            };
            bounded_page("records", records, offset, next_offset)
        })
        .await
    }

    #[tool(
        description = "Read a current or historical decision or iteration record in its owning project.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_project_record(
        &self,
        Parameters(params): Parameters<ProjectRecordParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            workspace.get_project_record(
                &params.project_id,
                &params.record_id,
                params.version_id.as_deref(),
            )
        })
        .await
    }

    #[tool(
        description = "Browse historical versions of a project record.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_project_record_versions(
        &self,
        Parameters(params): Parameters<ProjectRecordVersionsParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            page(
                "versions",
                workspace.list_project_record_versions(&params.project_id, &params.record_id)?,
                params.offset,
                params.limit,
            )
        })
        .await
    }

    #[tool(
        description = "Retrieve the project brief and relevant decisions or iterations by reference, query, or revision. If truncated, call get_project_record with project_id and the record_id and version_id from omitted_records. Use context_status for this query; the original snapshot may predate supersession.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_project_context(
        &self,
        Parameters(params): Parameters<ProjectContextParams>,
    ) -> CallToolResult {
        self.workspace_call(move |workspace| {
            let limit = params.limit.unwrap_or(5);
            ensure!(
                (1..=MAX_CONTEXT_ITEMS).contains(&limit),
                "limit must be between 1 and {MAX_CONTEXT_ITEMS}"
            );
            let context = workspace.get_project_context(
                &params.project_id,
                &params.query,
                params.revision.as_deref(),
                limit,
            )?;
            bounded_context(context)
        })
        .await
    }
}

#[tool_router(router = workspace_writes)]
impl LibraryServer {
    #[tool(
        description = "Remove a document, its versions, and annotations from the workspace. Registered source files are kept on disk.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn remove_document(
        &self,
        Parameters(params): Parameters<DocumentParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.remove_document(&params.document_id)?;
            Ok(json!({ "removed": true }))
        })
        .await
    }

    #[tool(
        description = "Remove a project, its decision and iteration history, its workspace associations and its matching device recording permission. The working directory, library documents and recorded activity are kept.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn remove_project(
        &self,
        Parameters(params): Parameters<ProjectIdParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.remove_project_on_device(
                &params.project_id,
                Some(&Journal::default_directory()?),
            )?;
            Ok(json!({ "removed": true }))
        })
        .await
    }

    #[tool(
        description = "Archive or restore a project by ID and reviewed folder. Archiving retires its matching recording permission on this device, not other routes. Both operations preserve records, files, and links. Restoring grants no new recording permission.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn set_project_archived(
        &self,
        Parameters(params): Parameters<ArchiveProjectParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            let activity = params
                .archived
                .then(Journal::default_directory)
                .transpose()?;
            let folders = params
                .expected_folders
                .unwrap_or_else(|| params.expected_folder.into_iter().collect());
            workspace.set_project_archived_folders_on_device(
                &params.project_id,
                params.archived,
                &folders,
                activity.as_deref(),
            )
        })
        .await
    }

    #[tool(
        description = "Link an existing Git repository inside the allowed import root to a project.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn link_git_repository(
        &self,
        Parameters(params): Parameters<LinkRepositoryParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Linking a Git repository requires a configured import root");
        };
        self.write(move |workspace, _| {
            workspace.link_git_repository(&params.project_id, &root.join(params.path), Some(&root))
        })
        .await
    }

    #[tool(
        description = "Pin a commit or file lines from a project Git repository. Attach the returned reference to a decision or iteration record.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn pin_git_evidence(
        &self,
        Parameters(params): Parameters<PinGitParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Pinning Git evidence requires a configured import root");
        };
        self.write(move |workspace, _| {
            workspace.pin_git_evidence(&params.project_id, params.input, Some(&root))
        })
        .await
    }

    #[tool(
        description = "Import a PDF, Markdown, plain text, or HTML file from the configured local import root.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn import_file(
        &self,
        Parameters(params): Parameters<ImportFileParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("local file imports require a configured import root");
        };
        self.write(move |workspace, _| {
            let path = root.join(params.path).canonicalize().map_err(|_| {
                anyhow::anyhow!("could not open the import file under the configured root")
            })?;
            ensure!(
                path.starts_with(&root) && path.is_file(),
                "import requires a regular file inside the configured root"
            );
            workspace.import_file(&path)
        })
        .await
    }

    #[tool(
        description = "Register an existing document at its local path under the configured import root and index it in place.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn register_file(
        &self,
        Parameters(params): Parameters<ImportFileParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("File registration requires a configured import root");
        };
        self.write(move |workspace, _| workspace.register_file(&params.path, Some(&root)))
            .await
    }

    #[tool(
        description = "Register a supported project file in place, optionally adding it to a collection. The working directory must be within the configured import root.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn register_project_file(
        &self,
        Parameters(params): Parameters<ProjectFileParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Registering a project file requires a configured import root");
        };
        self.write(move |workspace, _| {
            workspace.register_project_file_at(
                &params.project_id,
                params.folder.as_deref(),
                &params.path,
                params.collection.as_deref(),
                Some(&root),
            )
        })
        .await
    }

    #[tool(
        description = "Refresh the search index for a file registered under the configured import root and record its current version.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn refresh_registered_file(
        &self,
        Parameters(params): Parameters<DocumentParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Refreshing registered files requires a configured import root");
        };
        self.write(move |workspace, _| {
            workspace.refresh_registered_file(&params.document_id, Some(&root))
        })
        .await
    }

    #[tool(
        description = "Relink a registered document to a regular file of the same format inside the configured import root.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn relink_registered_file(
        &self,
        Parameters(params): Parameters<RelinkRegisteredFileParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Relinking registered files requires a configured import root");
        };
        self.write(move |workspace, _| {
            workspace.relink_registered_file(&params.document_id, &params.path, Some(&root))
        })
        .await
    }

    #[tool(
        description = "Resolve and import a DOI or arXiv record using the desktop research providers.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn import_paper(
        &self,
        Parameters(params): Parameters<ImportPaperParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| workspace.import_paper(&params.identifier))
            .await
    }

    #[tool(
        description = "Create a collection in the library.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn create_collection(
        &self,
        Parameters(params): Parameters<NameParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            page(
                "collections",
                workspace.create_collection(&params.name)?,
                None,
                None,
            )
        })
        .await
    }

    #[tool(
        description = "Add a document to a named collection, then return its metadata.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn add_to_collection(
        &self,
        Parameters(params): Parameters<DocumentNameParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.add_to_collection(&params.document_id, &params.name)
        })
        .await
    }

    #[tool(
        description = "Add a tag to a document, then return its metadata.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn add_tag(&self, Parameters(params): Parameters<DocumentNameParams>) -> CallToolResult {
        self.write(move |workspace, _| workspace.add_tag(&params.document_id, &params.name))
            .await
    }

    #[tool(
        description = "Create a managed Markdown note.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_note(&self, Parameters(params): Parameters<NewNoteParams>) -> CallToolResult {
        self.write(move |workspace, _| workspace.create_note(&params.title))
            .await
    }

    #[tool(
        description = "Save a managed Markdown note as a new version while checking the expected current version.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn save_note(&self, Parameters(params): Parameters<SaveNoteParams>) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.save_note(
                &params.document_id,
                &params.expected_version_id,
                &params.content,
            )
        })
        .await
    }

    #[tool(
        description = "Remove one citation occurrence from the current managed Markdown note and save a new version. Use the start and version from list_note_citations.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn remove_citation(
        &self,
        Parameters(params): Parameters<RemoveCitationParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.remove_note_citation(
                &params.document_id,
                &params.expected_version_id,
                params.citation_start,
            )
        })
        .await
    }

    #[tool(
        description = "Append an exact PDF page citation and save a new version of the destination note.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn cite_page(&self, Parameters(params): Parameters<CitePageParams>) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.cite_pdf_page(
                &params.document_id,
                &params.version_id,
                params.page,
                &params.note_id,
                &params.expected_version_id,
            )
        })
        .await
    }

    #[tool(
        description = "Append a saved highlight, its comment, and a versioned PDF citation to a managed note.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn send_highlight_to_note(
        &self,
        Parameters(params): Parameters<SendHighlightParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.send_highlight_to_note(
                &params.document_id,
                &params.version_id,
                &params.highlight_id,
                &params.note_id,
                &params.expected_version_id,
            )
        })
        .await
    }

    #[tool(
        description = "Save a highlight with normalized rectangles for an exact PDF version and page.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_pdf_highlight(
        &self,
        Parameters(params): Parameters<CreateHighlightParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.create_pdf_highlight(&params.document_id, &params.version_id, params.input)
        })
        .await
    }

    #[tool(
        description = "Update or clear the comment of a saved PDF highlight.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn update_pdf_highlight_note(
        &self,
        Parameters(params): Parameters<UpdateHighlightParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.update_pdf_highlight_note(
                &params.document_id,
                &params.version_id,
                &params.highlight_id,
                params.note.as_deref(),
            )?;
            Ok(json!({ "saved": true }))
        })
        .await
    }

    #[tool(
        description = "Remove a saved highlight from an exact PDF version.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn remove_pdf_highlight(
        &self,
        Parameters(params): Parameters<RemoveHighlightParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.remove_pdf_highlight(
                &params.document_id,
                &params.version_id,
                &params.highlight_id,
            )?;
            Ok(json!({ "removed": true }))
        })
        .await
    }

    #[tool(
        description = "Save a drawing or page note with normalized points on an exact PDF version.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_pdf_drawing(
        &self,
        Parameters(params): Parameters<CreateDrawingParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.create_pdf_drawing(&params.document_id, &params.version_id, params.input)
        })
        .await
    }

    #[tool(
        description = "Erase the specified saved highlights and drawings from an exact PDF version.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn erase_pdf_marks(
        &self,
        Parameters(params): Parameters<EraseMarksParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.erase_pdf_marks(&params.document_id, &params.version_id, params.input)?;
            Ok(json!({ "removed": true }))
        })
        .await
    }

    #[tool(
        description = "Save tabs, panes, and other settings to the named workspace session selected at launch.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn save_workspace_session(
        &self,
        Parameters(params): Parameters<SaveSessionParams>,
    ) -> CallToolResult {
        let name = self.session.clone();
        self.write(move |workspace, _| {
            workspace.save_session(&name, Value::Object(params.session))?;
            Ok(json!({ "name": name, "saved": true }))
        })
        .await
    }

    #[tool(
        description = "Create a project with an initial brief and an optional existing working directory inside the configured import root.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_project(
        &self,
        Parameters(params): Parameters<CreateProjectParams>,
    ) -> CallToolResult {
        let root = self.import_root.clone();
        self.write(move |workspace, _| {
            let directory = project_directory_path(root.as_deref(), params.working_directory)?;
            workspace.create_project_with_directory(
                &params.title,
                &params.brief,
                directory.as_deref(),
                root.as_deref(),
            )
        })
        .await
    }

    #[tool(
        description = "Link or change a project's existing working directory inside the configured import root. Omit the directory to unlink it. Changing folders retires this project's matching device recording permission, never grants a new one.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn set_project_directory(
        &self,
        Parameters(params): Parameters<SetProjectDirectoryParams>,
    ) -> CallToolResult {
        let root = self.import_root.clone();
        self.write(move |workspace, _| {
            let directory = project_directory_path(root.as_deref(), params.working_directory)?;
            workspace.set_project_directory_on_device(
                &params.project_id,
                directory.as_deref(),
                root.as_deref(),
                Some(&Journal::default_directory()?),
            )
        })
        .await
    }

    #[tool(
        description = "Link another existing local folder to a logical project inside the configured import root, without granting activity recording.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn add_project_folder(
        &self,
        Parameters(params): Parameters<ProjectFolderParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Linking a working folder requires a configured import root");
        };
        self.write(move |workspace, _| {
            workspace.add_project_folder(
                &params.project_id,
                &root.join(params.folder),
                Some(&root),
                Some(&Journal::default_directory()?),
            )
        })
        .await
    }

    #[tool(
        description = "Unlink the exact reviewed working_folders path (inside the configured import root) and retire its matching device recording approval. Files, recorded activity and explicitly attached documents stay.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn remove_project_folder(
        &self,
        Parameters(params): Parameters<ProjectFolderParams>,
    ) -> CallToolResult {
        let Some(root) = self.import_root.clone() else {
            return tool_error("Unlinking a working folder requires a configured import root");
        };
        self.write(move |workspace, _| {
            let path = params
                .folder
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Expected a UTF-8 folder path"))?;
            workspace.remove_project_folder_on_device(
                &params.project_id,
                path,
                Some(&root),
                Some(&Journal::default_directory()?),
            )
        })
        .await
    }

    #[tool(
        description = "Attach an existing library document to a project, or detach its explicit association. Registered files in the linked directory also appear automatically.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn set_project_document(
        &self,
        Parameters(params): Parameters<SetProjectDocumentParams>,
    ) -> CallToolResult {
        self.write(move |workspace, _| {
            workspace.set_project_document(
                &params.project_id,
                &params.document_id,
                params.attached,
            )?;
            Ok(json!({
                "project_id": params.project_id,
                "document_id": params.document_id,
                "attached": params.attached,
            }))
        })
        .await
    }

    #[tool(
        description = "Record a project decision and its rationale, or revise it with the expected current version.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn record_decision(
        &self,
        Parameters(params): Parameters<RecordProjectParams>,
    ) -> CallToolResult {
        self.write(move |workspace, actor| {
            workspace.record_project(
                &params.project_id,
                RecordKind::Decision,
                params.input,
                actor,
            )
        })
        .await
    }

    #[tool(
        description = "Record a project's iteration outcome, decision links, and verification evidence, with support for version-checked revisions.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn record_iteration(
        &self,
        Parameters(params): Parameters<RecordProjectParams>,
    ) -> CallToolResult {
        self.write(move |workspace, actor| {
            workspace.record_project(
                &params.project_id,
                RecordKind::Iteration,
                params.input,
                actor,
            )
        })
        .await
    }
}

fn project_directory_path(
    root: Option<&std::path::Path>,
    requested: Option<PathBuf>,
) -> Result<Option<PathBuf>> {
    requested
        .map(|path| {
            let Some(root) = root else {
                bail!("Linking a working directory requires a configured import root");
            };
            Ok(root.join(path))
        })
        .transpose()
}

fn page_range(offset: Option<usize>, limit: Option<usize>) -> Result<(usize, usize)> {
    let limit = limit.unwrap_or(DEFAULT_PAGE_ITEMS);
    ensure!(
        (1..=MAX_PAGE_ITEMS).contains(&limit),
        "limit must be between 1 and {MAX_PAGE_ITEMS}"
    );
    Ok((offset.unwrap_or_default(), limit))
}

fn page<T: Serialize>(
    key: &str,
    values: Vec<T>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<Value> {
    let (offset, limit) = page_range(offset, limit)?;
    ensure!(offset <= values.len(), "offset exceeds the list length");
    let end = offset.saturating_add(limit).min(values.len());
    let has_more = end < values.len();
    bounded_page(
        key,
        values.into_iter().skip(offset).take(limit),
        offset,
        has_more.then_some(end),
    )
}

fn bounded_page<T: Serialize>(
    key: &str,
    values: impl IntoIterator<Item = T>,
    offset: usize,
    mut next_offset: Option<usize>,
) -> Result<Value> {
    let mut items = Vec::new();
    let mut bytes = 0;
    for item in values {
        let value = serde_json::to_value(item)?;
        bytes += serde_json::to_vec(&value)?.len() + 1;
        if bytes > MAX_RESULT_BYTES - 256 {
            ensure!(
                !items.is_empty(),
                "the next item exceeds the response size limit"
            );
            next_offset = Some(offset + items.len());
            break;
        }
        items.push(value);
    }
    let mut result = Map::new();
    result.insert(key.to_owned(), Value::Array(items));
    result.insert("offset".into(), json!(offset));
    result.insert("next_offset".into(), json!(next_offset));
    Ok(Value::Object(result))
}

fn text_chunk(text: &str, offset: usize) -> Result<(String, Option<usize>)> {
    let length = text.chars().count();
    ensure!(offset <= length, "offset exceeds the text length");
    let end = offset.saturating_add(MAX_SECTION_CHARS).min(length);
    let chunk = text.chars().skip(offset).take(end - offset).collect();
    Ok((chunk, (end < length).then_some(end)))
}

fn bounded_context(context: ProjectContext) -> Result<Value> {
    let ProjectContext {
        project,
        records,
        missing,
    } = context;
    // Reserve a way back to every ranked version before spending bytes on full records.
    let references: Vec<_> = records
        .iter()
        .enumerate()
        .map(|(index, record)| {
            json!({
                "rank": index + 1,
                "record_id": record.id,
                "version_id": record.version_id,
                "context_status": record.status,
            })
        })
        .collect();
    let mut result = json!({
        "project": project,
        "missing": missing,
        "truncated": false,
        "records": [],
        "omitted_records": references,
    });
    let reserved = serde_json::to_vec(&result)?.len();
    ensure!(
        reserved <= MAX_RESULT_BYTES,
        "project context references exceed the response size limit"
    );
    let mut remaining = MAX_RESULT_BYTES - reserved;
    let mut full = Vec::new();
    let mut omitted = Vec::new();
    for (record, reference) in records.into_iter().zip(references) {
        // Splitting the original array across two lists never adds a comma.
        let extra = serde_json::to_vec(&record)?
            .len()
            .saturating_sub(serde_json::to_vec(&reference)?.len());
        if extra <= remaining {
            remaining -= extra;
            full.push(record);
        } else {
            omitted.push(reference);
        }
    }
    result["records"] = serde_json::to_value(full)?;
    result["truncated"] = json!(!omitted.is_empty());
    result["omitted_records"] = Value::Array(omitted);
    Ok(result)
}

fn pdf_citation(uri: &str) -> Result<(String, String, u32)> {
    let Some((scheme, path)) = uri.split_once("://") else {
        bail!("expected a knowledge://pdf citation");
    };
    let mut parts = path.split('/');
    ensure!(
        scheme.eq_ignore_ascii_case("knowledge")
            && parts
                .next()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("pdf")),
        "expected a knowledge://pdf citation"
    );
    let (Some(document_id), Some(version_id), Some(page), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        bail!("the PDF citation must contain document, version, and page");
    };
    ensure!(
        [document_id, version_id]
            .iter()
            .all(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())),
        "invalid PDF citation document or version ID"
    );
    ensure!(
        page.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid PDF page"
    );
    let page: u32 = page.parse()?;
    ensure!(page > 0, "PDF page starts at one");
    Ok((
        document_id.to_ascii_lowercase(),
        version_id.to_ascii_lowercase(),
        page,
    ))
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or_default();
        let third = chunk.get(2).copied().unwrap_or_default();
        result.push(char::from(ALPHABET[(first >> 2) as usize]));
        result.push(char::from(
            ALPHABET[((first & 3) << 4 | second >> 4) as usize],
        ));
        result.push(if chunk.len() > 1 {
            char::from(ALPHABET[((second & 15) << 2 | third >> 6) as usize])
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            char::from(ALPHABET[(third & 63) as usize])
        } else {
            '='
        });
    }
    result
}
