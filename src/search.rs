use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use meme::{
    Collection, Config, EmbedOptions, Environment, LexOptions, Meme, SearchResult, UpdateOptions,
    VectorOptions,
};
use serde::{Deserialize, Serialize};

use crate::library::Library;
use crate::semantic::{self as semantic_setup, FileIdentity, Progress};

mod lexical;

use lexical::Hit;

const INDEX: &str = "search.sqlite";
const MODEL_STATE: &str = "embedding-model.json";
// Leave space for the format and special tokens within BGE-small's trained
// 512-token context. Indexing and querying must use the same bound.
const EMBEDDING_CONTEXT: u32 = 480;
const MAX_RESULTS: usize = 100;
const MAX_QUERY_BYTES: usize = 4096;
const MAX_EXCERPT: usize = 360;

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Deserialize,
    Serialize,
    clap::ValueEnum,
    rmcp::schemars::JsonSchema,
)]
#[schemars(crate = "rmcp::schemars")]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    #[default]
    Keyword,
    Semantic,
    Hybrid,
}

#[derive(Debug, Serialize)]
pub struct SearchResponse {
    pub requested_mode: SearchMode,
    pub effective_mode: SearchMode,
    pub fallback_used: bool,
    pub fallback_reason: Option<String>,
    pub results: Vec<Passage>,
}

#[derive(Debug, Serialize)]
pub struct SearchStatus {
    pub keyword_ready: bool,
    pub inference_enabled: bool,
    pub semantic_ready: bool,
    pub semantic_reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Passage {
    pub document_id: String,
    pub version_id: String,
    pub section_id: String,
    pub title: String,
    pub source: String,
    pub heading: Option<String>,
    pub anchor: Option<String>,
    pub page: Option<u32>,
    pub line_start: Option<usize>,
    pub line_end: Option<usize>,
    pub excerpt: String,
    pub rank: usize,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
struct ModelState {
    path: String,
    identity: FileIdentity,
    context: u32,
}

impl ModelState {
    fn new(model: &Path) -> Result<Self> {
        ensure!(
            cfg!(feature = "inference"),
            "This build supports keyword search. Build with the inference feature to use a local model."
        );
        let path = model
            .canonicalize()
            .context("Open the local embedding model")?;
        let metadata = path.metadata()?;
        ensure!(
            metadata.is_file(),
            "The embedding model must be a local GGUF file"
        );
        let mut signature = [0; 4];
        fs::File::open(&path)
            .and_then(|mut file| file.read_exact(&mut signature))
            .context("Read the local embedding model")?;
        ensure!(
            &signature == b"GGUF",
            "The embedding model must be a local GGUF file"
        );
        let path = path
            .to_str()
            .context("The embedding model path must be UTF-8")?;
        Ok(Self {
            path: path.to_owned(),
            identity: FileIdentity::read(&metadata)?,
            context: EMBEDDING_CONTEXT,
        })
    }

    fn matches(&self, derived: &Path) -> Result<bool> {
        match fs::read(derived.join(MODEL_STATE)) {
            Ok(bytes) => Ok(serde_json::from_slice::<Self>(&bytes).as_ref().ok() == Some(self)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

fn environment(derived: &Path, model: Option<&ModelState>) -> Environment {
    let mut env = Environment::default();
    env.xdg_cache_home = Some(derived.to_path_buf());
    env.meme_embed_model = model.map(|model| model.path.clone());
    env.meme_embed_context_size = model.map(|model| model.context.to_string());
    env.meme_force_cpu = Some("1".to_owned());
    env.meme_embed_parallelism = Some("1".to_owned());
    env
}

pub fn index(library: &Library, model: Option<&Path>) -> Result<()> {
    index_with_progress(library, model, |_| {})
}

pub fn index_with_progress(
    library: &Library,
    model: Option<&Path>,
    mut progress: impl FnMut(Progress),
) -> Result<()> {
    progress(Progress::PreparingIndex);
    let derived = library.root().join("derived");
    let projection = derived.join("projection");
    library.project(&projection)?;
    let projection = projection.canonicalize()?;

    let mut config = Config::default();
    config.collections.insert(
        "library".to_owned(),
        Collection {
            path: projection
                .to_str()
                .context("The library path must be UTF-8 to index it")?
                .to_owned(),
            pattern: Some("*.md".to_owned()),
            ..Collection::default()
        },
    );
    let engine = Meme::builder(derived.join(INDEX))
        .environment(environment(&derived, None))
        .config(config)
        .build()
        .context("Open the lexical index")?;
    // The automatic embedding worker writes separate vector batches between
    // inference operations. If a batch commits during this lexical update's
    // deferred SQLite transaction, retry only a busy/locked SQLite snapshot,
    // never rerun the canonical document mutation.
    let mut retries = (0..5).map(|step| Duration::from_millis(10 << step));
    loop {
        match engine.update(&UpdateOptions::default(), &mut |_| {}) {
            Ok(_) => break,
            Err(error) if sqlite_contention(&error) => {
                let Some(delay) = retries.next() else {
                    return Err(error.into());
                };
                std::thread::sleep(delay);
            }
            Err(error) => return Err(error.into()),
        }
    }
    engine.close()?;

    model.map_or(Ok(()), |model| embed_pending(library, model, progress))
}

/// Embed missing sections in the current lexical index without reprojecting it.
/// The caller serializes model changes and index rebuilds.
pub fn embed_pending(
    library: &Library,
    model: &Path,
    progress: impl FnMut(Progress),
) -> Result<()> {
    embed_pending_at(library.root(), model, progress)?;
    let pending = semantic_index(library.root(), model)?
        .index_health()?
        .needs_embedding;
    ensure!(
        pending == 0,
        "Semantic indexing is incomplete ({pending} pending)"
    );
    Ok(())
}

pub(crate) fn embed_pending_at(
    root: &Path,
    model: &Path,
    mut progress: impl FnMut(Progress),
) -> Result<()> {
    progress(Progress::PreparingIndex);
    let derived = root.join("derived");
    let index = derived.join(INDEX);
    ensure!(
        index.is_file(),
        "The search index is missing. Run index to rebuild it."
    );
    let state = ModelState::new(model)?;
    let engine = Meme::builder(index)
        .environment(environment(&derived, Some(&state)))
        .use_config_models(false)
        .build()?;
    if !state.matches(&derived)? {
        remove_file(&derived.join(MODEL_STATE))?;
        engine.maintenance().clear_embeddings()?;
        // Record vector identity before processing. A stopped worker can resume
        // its committed batches. The readiness check still requires full coverage.
        semantic_setup::write_atomic(&derived.join(MODEL_STATE), &serde_json::to_vec(&state)?)?;
    }
    let mut last_report = None;
    let report = engine.embed(&EmbedOptions::default(), &mut |event| {
        let update = (event.bytes_processed, event.total_bytes);
        if last_report != Some(update) {
            last_report = Some(update);
            progress(Progress::Indexing {
                completed: event.bytes_processed,
                total: event.total_bytes,
                chunks_indexed: event.chunks_embedded,
            });
        }
    })?;
    ensure!(
        report.errors == 0,
        "Semantic indexing is incomplete ({} failed). Retry indexing to resume.",
        report.errors
    );
    engine.close()?;
    ensure!(
        ModelState::new(model)? == state,
        "The embedding model changed during indexing. Retry semantic indexing."
    );
    Ok(())
}

pub(crate) fn sqlite_contention(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut causes = std::iter::successors(Some(error), |cause| cause.source());
    causes.any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(|error| {
                error.sqlite_error_code().is_some_and(|code| {
                    matches!(
                        code,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    )
                })
            })
    })
}

pub fn rebuild(library: &Library, model: Option<&Path>) -> Result<()> {
    let derived = library.root().join("derived");
    for name in [MODEL_STATE, INDEX, "search.sqlite-wal", "search.sqlite-shm"] {
        remove_file(&derived.join(name))?;
    }
    index(library, model)
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Remove {}", path.display())),
    }
}

pub fn search(
    library: &Library,
    mode: SearchMode,
    query: &str,
    model: Option<&Path>,
    limit: usize,
) -> Result<SearchResponse> {
    let query = validated_query(query, limit)?;

    let derived = library.root().join("derived");
    let library_model = (mode != SearchMode::Keyword && model.is_none())
        .then(|| semantic_setup::model(library.root()))
        .flatten();
    let model = model.or(library_model.as_deref());
    let db = derived.join(INDEX);
    ensure!(
        db.is_file(),
        "The search index is missing. Run index to rebuild it."
    );
    let candidate_limit = (limit * 3).min(MAX_RESULTS);
    let keyword = || -> Result<Vec<Hit>> {
        if let Some(hits) = lexical::search(&db, query, candidate_limit)? {
            return Ok(hits);
        }
        let engine = Meme::builder(&db)
            .environment(environment(&derived, None))
            .build()?;
        let hits = engine.search_lex(
            query,
            &LexOptions {
                limit: Some(candidate_limit),
                ..LexOptions::default()
            },
        )?;
        Ok(hits.into_iter().map(Hit::from).collect())
    };

    let (hits, effective_mode, fallback_reason) = match mode {
        SearchMode::Keyword => (keyword()?, SearchMode::Keyword, None),
        SearchMode::Semantic => (
            semantic(&derived, query, model, candidate_limit)?
                .into_iter()
                .map(Hit::from)
                .collect(),
            SearchMode::Semantic,
            None,
        ),
        SearchMode::Hybrid => match semantic(&derived, query, model, candidate_limit) {
            Ok(vectors) => (fuse(keyword()?, vectors), SearchMode::Hybrid, None),
            Err(error) => (keyword()?, SearchMode::Keyword, Some(error.to_string())),
        },
    };

    Ok(SearchResponse {
        requested_mode: mode,
        effective_mode,
        fallback_used: fallback_reason.is_some(),
        fallback_reason,
        results: resolve_hits(library, hits, query, limit)?,
    })
}

pub(crate) fn search_project(
    library: &Library,
    project_id: &str,
    query: &str,
    limit: usize,
) -> Result<SearchResponse> {
    let query = validated_query(query, limit)?;
    let documents = crate::projects::project_document_ids(library, project_id)?;
    let mut paths = Vec::new();
    if !documents.is_empty() {
        let ids = serde_json::to_string(&documents)?;
        let mut statement = library.db.prepare(
            "SELECT s.id || '.md' FROM documents d JOIN sections s ON s.version_id = d.current_version
             WHERE d.id IN (SELECT value FROM json_each(?1))",
        )?;
        paths = statement
            .query_map([ids], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
    }
    let results = if paths.is_empty() {
        Vec::new()
    } else {
        let db = library.root().join("derived").join(INDEX);
        ensure!(
            db.is_file(),
            "The search index is missing. Run index to rebuild it."
        );
        let hits = lexical::search_scoped(&db, query, (limit * 3).min(MAX_RESULTS), &paths)?;
        resolve_hits(library, hits, query, limit)?
    };
    Ok(SearchResponse {
        requested_mode: SearchMode::Keyword,
        effective_mode: SearchMode::Keyword,
        fallback_used: false,
        fallback_reason: None,
        results,
    })
}

fn validated_query(query: &str, limit: usize) -> Result<&str> {
    let query = query.trim();
    ensure!(!query.is_empty(), "Search requires a nonempty query");
    ensure!(
        query.len() <= MAX_QUERY_BYTES,
        "The search query is too long"
    );
    ensure!(
        (1..=MAX_RESULTS).contains(&limit),
        "Search limit must be between 1 and {MAX_RESULTS}"
    );
    Ok(query)
}

fn resolve_hits(
    library: &Library,
    hits: Vec<Hit>,
    query: &str,
    limit: usize,
) -> Result<Vec<Passage>> {
    let mut results = Vec::new();
    for hit in hits {
        let Some(section) = library.projected_section(&hit.filepath)? else {
            continue;
        };
        // The source is authoritative even when a stale/corrupt projection
        // contains text at a currently valid section ID.
        if hit.body != section.text {
            continue;
        }
        let document = library.document(&section.document_id)?;
        let chunk = hit.chunk_pos.map(|pos| meme::ChunkSpan::new(pos, 0));
        results.push(Passage {
            document_id: section.document_id,
            version_id: section.version_id,
            section_id: section.id,
            title: document.title,
            source: section.source,
            heading: section.heading,
            anchor: section.anchor,
            page: section.page,
            line_start: section.line_start,
            line_end: section.line_end,
            excerpt: excerpt(&hit.body, query, chunk),
            rank: results.len() + 1,
        });
        if results.len() == limit {
            break;
        }
    }

    Ok(results)
}

fn excerpt(body: &str, query: &str, chunk: Option<meme::ChunkSpan>) -> String {
    let snippet = meme::extract_snippet(body, query, MAX_EXCERPT, chunk, None);
    let preview = snippet
        .snippet
        .split_once('\n')
        .map_or(snippet.snippet.as_str(), |(_, body)| body);
    let shown = preview.to_ascii_lowercase();
    if let Some(line) = body.split('\n').nth(snippet.line.saturating_sub(1)) {
        let folded = line.to_ascii_lowercase();
        let position = query.split_whitespace().find_map(|term| {
            let term = term.trim_matches(|c: char| !c.is_alphanumeric());
            let term = term.to_ascii_lowercase();
            (!term.is_empty() && !shown.contains(&term))
                .then(|| folded.find(&term))
                .flatten()
        });
        if let Some(position) = position {
            // A long PDF line or Markdown paragraph can put the match
            // beyond the length of the engine's line-bounded preview.
            let start = line[..position]
                .char_indices()
                .rev()
                .nth(MAX_EXCERPT / 3)
                .map_or(0, |(offset, _)| offset);
            return line[start..].chars().take(MAX_EXCERPT).collect();
        }
    }
    preview.chars().take(MAX_EXCERPT).collect()
}

fn semantic(
    derived: &Path,
    query: &str,
    model: Option<&Path>,
    limit: usize,
) -> Result<Vec<SearchResult>> {
    semantic_engine(derived, model)?
        .search_vector(
            query,
            &VectorOptions {
                limit: Some(limit),
                ..VectorOptions::default()
            },
        )
        .context("Run semantic search with the configured model")
}

pub(crate) fn semantic_engine(derived: &Path, model: Option<&Path>) -> Result<Meme> {
    ensure!(
        !derived.parent().is_some_and(crate::semantic_job::indexing),
        "Semantic search setup is in progress."
    );
    let model = model.context(if cfg!(feature = "inference") {
        "The bundled embedding model has not been installed in this library yet."
    } else {
        "This build supports keyword search only; no embedding model is available."
    })?;
    let root = derived.parent().context("Search index has no library")?;
    let engine = semantic_index(root, model)?;
    if engine.index_health()?.needs_embedding > 0 {
        bail!("The semantic index is still catching up.");
    }
    Ok(engine)
}

fn semantic_index(root: &Path, model: &Path) -> Result<Meme> {
    let derived = root.join("derived");
    ensure!(
        derived.join(INDEX).is_file(),
        "The search index is missing."
    );
    let state = ModelState::new(model)?;
    ensure!(
        state.matches(&derived)?,
        "The semantic index is missing or belongs to a different model."
    );
    Ok(Meme::builder(derived.join(INDEX))
        .environment(environment(&derived, Some(&state)))
        .use_config_models(false)
        .build()?)
}

pub(crate) fn semantic_ready(root: &Path, model: &Path) -> bool {
    semantic_index(root, model)
        .and_then(|engine| Ok(engine.index_health()?.needs_embedding == 0))
        .unwrap_or(false)
}

pub fn status(library: &Library, model: Option<&Path>) -> SearchStatus {
    let derived = library.root().join("derived");
    let library_model = model
        .is_none()
        .then(|| semantic_setup::model(library.root()))
        .flatten();
    let model = model.or(library_model.as_deref());
    let keyword_ready = derived.join(INDEX).is_file();
    let semantic_reason = if keyword_ready {
        semantic_engine(&derived, model)
            .err()
            .map(|error| error.to_string())
    } else {
        Some("The search index is missing. Run index to rebuild it.".to_owned())
    };
    SearchStatus {
        keyword_ready,
        inference_enabled: cfg!(feature = "inference"),
        semantic_ready: semantic_reason.is_none(),
        semantic_reason,
    }
}

fn fuse(keyword: Vec<Hit>, semantic: Vec<SearchResult>) -> Vec<Hit> {
    let mut scores = BTreeMap::new();
    for list in [keyword, semantic.into_iter().map(Hit::from).collect()] {
        for (index, hit) in list.into_iter().enumerate() {
            let weight = 1.0 / (61 + index) as f64;
            let (total, stored) = scores.entry(hit.filepath.clone()).or_insert((0.0, None));
            *total += weight;
            if stored.is_none() || hit.chunk_pos.is_some() {
                *stored = Some(hit);
            }
        }
    }
    let mut ranked: Vec<_> = scores.into_values().collect();
    ranked.sort_by(|(left, _), (right, _)| right.total_cmp(left));
    ranked.into_iter().filter_map(|(_, hit)| hit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_shows_match_after_a_long_prefix() {
        let body = format!("{} Incremental checkpointing", "ä".repeat(MAX_EXCERPT));
        let passage = excerpt(&body, "checkpointing", None);

        assert!(passage.contains("checkpointing"));
        assert!(passage.chars().count() <= MAX_EXCERPT);
    }
}
