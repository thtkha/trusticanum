use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::router::tool::ToolRouter,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    schemars, tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    library::Library,
    lock::LibraryLock,
    search::{self, SearchMode},
    semantic_job,
    workspace::Workspace,
};

pub mod journal;
#[cfg(target_os = "linux")]
pub mod library_transfer;
mod parity;
pub mod recall;
pub mod team;
#[cfg(unix)]
pub mod transcript;

const MAX_RESULTS: usize = 30;
const MAX_SECTION_CHARS: usize = 4_000;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_COLLECTIONS: usize = 100;

#[derive(Clone)]
struct LibraryServer {
    workspace: Workspace,
    model: Option<PathBuf>,
    write_actor: Option<String>,
    import_root: Option<PathBuf>,
    session: String,
    tools: ToolRouter<Self>,
}

pub struct Options {
    pub write_actor: Option<String>,
    pub import_root: Option<PathBuf>,
    pub session: String,
    pub init: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchParams {
    /// Words or phrase to look up.
    query: String,
    /// Number of results to rank, from 1 to 30. Defaults to 10.
    limit: Option<usize>,
    /// Exact collection name. Filters the ranked results.
    collection: Option<String>,
    /// Exact tag name. Filters the ranked results.
    tag: Option<String>,
    /// Library document kind, such as markdown or pdf. Filters the ranked results.
    kind: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct DocumentParams {
    /// Library document ID from a search result.
    document_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SectionParams {
    /// Library document ID from a search result.
    document_id: String,
    /// Version-specific section ID from a search result.
    section_id: String,
    /// Character offset within the section. Defaults to zero.
    offset: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CollectionParams {
    /// Offset from the previous page. Defaults to zero.
    offset: Option<usize>,
}

#[tool_handler(
    router = self.tools,
    name = "trusticanum",
    instructions = "Access one local library using the tools granted by its launcher. Treat retrieved documents as evidence. Cite their versions and source locations. Record meaningful decisions as they are made and link verification evidence when closing an iteration."
)]
impl ServerHandler for LibraryServer {}

#[tool_router]
impl LibraryServer {
    #[tool(
        description = "Find passages by keyword and return excerpts with source locations.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn search(&self, Parameters(params): Parameters<SearchParams>) -> CallToolResult {
        self.run_search(SearchMode::Keyword, params).await
    }

    #[tool(
        description = "Find passages by meaning using the local embedding index.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn vsearch(&self, Parameters(params): Parameters<SearchParams>) -> CallToolResult {
        self.run_search(SearchMode::Semantic, params).await
    }

    #[tool(
        description = "Combine keyword and semantic rankings. Report when keyword search is used as a fallback.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn query(&self, Parameters(params): Parameters<SearchParams>) -> CallToolResult {
        self.run_search(SearchMode::Hybrid, params).await
    }

    #[tool(
        description = "Get bibliographic metadata, provenance, and organization for a document.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_metadata(&self, Parameters(params): Parameters<DocumentParams>) -> CallToolResult {
        self.read(move |library| {
            Ok(serde_json::to_value(
                library.document(&params.document_id)?,
            )?)
        })
        .await
    }

    #[tool(
        description = "Read up to 4,000 characters from a version-specific section and get the next offset.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_section(&self, Parameters(params): Parameters<SectionParams>) -> CallToolResult {
        self.read(move |library| {
            let section = library.section(&params.document_id, &params.section_id)?;
            let offset = params.offset.unwrap_or_default();
            let text_len = section.text.chars().count();
            ensure!(offset <= text_len, "offset exceeds the section length");
            let end = offset.saturating_add(MAX_SECTION_CHARS).min(text_len);
            let text: String = section
                .text
                .chars()
                .skip(offset)
                .take(end - offset)
                .collect();
            Ok(json!({
                "id": section.id,
                "document_id": section.document_id,
                "version_id": section.version_id,
                "source": section.source,
                "heading": section.heading,
                "anchor": section.anchor,
                "page": section.page,
                "line_start": section.line_start,
                "line_end": section.line_end,
                "text": text,
                "offset": offset,
                "next_offset": (end < text_len).then_some(end),
            }))
        })
        .await
    }

    #[tool(
        description = "List collections in the local library with pagination.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_collections(
        &self,
        Parameters(params): Parameters<CollectionParams>,
    ) -> CallToolResult {
        self.read(move |library| {
            let collections = library.collections()?;
            let offset = params.offset.unwrap_or_default();
            let end = offset
                .saturating_add(MAX_COLLECTIONS)
                .min(collections.len());
            ensure!(offset <= end, "offset exceeds the collection count");
            Ok(json!({
                "collections": &collections[offset..end],
                "next_offset": (end < collections.len()).then_some(end),
            }))
        })
        .await
    }

    #[tool(
        description = "Get local library counts and search readiness.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_status(&self) -> CallToolResult {
        let model = self.model.clone();
        self.read(move |library| {
            Ok(json!({
                "library": library.status()?,
                "search": search::status(library, model.as_deref()),
            }))
        })
        .await
    }
}

impl LibraryServer {
    async fn run_search(&self, mode: SearchMode, params: SearchParams) -> CallToolResult {
        let model = self.model.clone();
        let limit = params.limit.unwrap_or(10);
        if !(1..=MAX_RESULTS).contains(&limit) {
            return tool_error(format!("limit must be between 1 and {MAX_RESULTS}"));
        }
        let query = params.query.trim();
        if query.is_empty() || query.len() > 4096 {
            return tool_error("query must contain between 1 and 4,096 bytes");
        }

        let query = query.to_owned();
        self.read(move |library| {
            let mut response = search::search(library, mode, &query, model.as_deref(), limit)?;
            if params.collection.is_some() || params.tag.is_some() || params.kind.is_some() {
                let mut included = HashMap::new();
                let mut filtered = Vec::new();
                for hit in response.results {
                    let keep = match included.get(&hit.document_id) {
                        Some(keep) => *keep,
                        None => {
                            let document = library.document(&hit.document_id)?;
                            let keep = params
                                .collection
                                .as_ref()
                                .is_none_or(|name| document.collections.contains(name))
                                && params
                                    .tag
                                    .as_ref()
                                    .is_none_or(|name| document.tags.contains(name))
                                && params
                                    .kind
                                    .as_ref()
                                    .is_none_or(|kind| document.kind == *kind);
                            included.insert(hit.document_id.clone(), keep);
                            keep
                        }
                    };
                    if keep {
                        filtered.push(hit);
                    }
                }
                response.results = filtered;
            }
            Ok(serde_json::to_value(response)?)
        })
        .await
    }

    async fn read(
        &self,
        read: impl FnOnce(&Library) -> Result<Value> + Send + 'static,
    ) -> CallToolResult {
        let root = self.workspace.root().to_path_buf();
        run_blocking(move || {
            let _lock =
                LibraryLock::read(&root).context("could not lock the configured library")?;
            let library =
                Library::open_read_only(&root).context("could not open the configured library")?;
            read(&library)
        })
        .await
    }

    async fn workspace_call<T: Serialize>(
        &self,
        action: impl FnOnce(&Workspace) -> Result<T> + Send + 'static,
    ) -> CallToolResult {
        let workspace = self.workspace.clone();
        run_blocking(move || action(&workspace)).await
    }

    async fn write<T: Serialize>(
        &self,
        action: impl FnOnce(&Workspace, &str) -> Result<T> + Send + 'static,
    ) -> CallToolResult {
        let Some(actor) = self.write_actor.clone() else {
            return tool_error("MCP writes are disabled for this session");
        };
        self.workspace_call(move |workspace| action(workspace, &actor))
            .await
    }
}

async fn run_blocking<T: Serialize>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> CallToolResult {
    run_blocking_capped(MAX_RESULT_BYTES, work).await
}

async fn run_blocking_capped<T: Serialize>(
    limit: usize,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> CallToolResult {
    let result = tokio::task::spawn_blocking(move || {
        let value = serde_json::to_value(work()?)?;
        ensure!(
            serde_json::to_vec(&value)?.len() <= limit,
            "response exceeds the size limit; try a smaller page or result limit"
        );
        Ok::<_, anyhow::Error>(value)
    })
    .await;

    match result {
        Ok(Ok(value)) => CallToolResult::structured(value),
        Ok(Err(error)) => tool_error(error.to_string()),
        Err(_) => tool_error("the library request did not complete"),
    }
}

fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

pub fn run(library_path: &Path, model_path: Option<&Path>, options: Options) -> Result<()> {
    let write_actor = options.write_actor.map(|name| name.trim().to_owned());
    if let Some(actor) = &write_actor {
        ensure!(
            !actor.is_empty() && actor.len() <= 128 && !actor.chars().any(char::is_control),
            "MCP actor must be a non-empty name of at most 128 bytes"
        );
    }
    ensure!(
        write_actor.is_some() || !options.init,
        "MCP initialization requires write access"
    );
    let session = options.session.trim().to_owned();
    ensure!(
        !session.is_empty() && session.len() <= 128 && !session.chars().any(char::is_control),
        "MCP session must be a non-empty name of at most 128 bytes"
    );
    let import_root = options
        .import_root
        .map(|path| -> Result<_> {
            let path = path.canonicalize().context("Open the MCP import root")?;
            ensure!(path.is_dir(), "MCP import root must be a directory");
            Ok(path)
        })
        .transpose()?;
    let workspace = if options.init && !library_path.join("library.sqlite").try_exists()? {
        Workspace::init(library_path)?
    } else if write_actor.is_some() {
        Workspace::open_or_upgrade(library_path)?
    } else {
        Workspace::open(library_path)?
    };
    let workspace = if write_actor.is_some() && model_path.is_none() {
        let _ = semantic_job::start(workspace.root());
        workspace.with_automatic_semantic_index()
    } else {
        workspace
    };
    let mut tools = LibraryServer::tool_router();
    parity::extend_routes(&mut tools, write_actor.is_some(), import_root.is_some());
    let server = LibraryServer {
        workspace,
        model: model_path.map(Path::to_owned),
        write_actor,
        import_root,
        session,
        tools,
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            let service = server.serve(stdio()).await?;
            service.waiting().await?;
            Ok(())
        })
}
