//! Evidence retrieval shared by CLI, MCP, desktop and the paired HTTPS workspace.
//! A citation always names retained source data, never a row in a search cache.
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::journal::{Journal, validate_id};
use crate::search::SearchMode;
use crate::{library::Library, lock::LibraryLock};
pub mod citations;
mod lookup;
pub mod originals;
mod rank;
pub mod resume;
pub mod review;
mod sources;
mod timeline;
mod vectors;
pub(crate) use timeline::TimelineChanged;
pub use timeline::{TimeBasis, TimelineEntry, TimelineSource};
pub(crate) use vectors::clear_cache;

fn clip(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        text.to_owned()
    } else {
        format!("{}…", &text[..text.floor_char_boundary(bytes)])
    }
}

#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Serialize,
    Deserialize,
    clap::ValueEnum,
    rmcp::schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(crate = "rmcp::schemars")]
pub enum Category {
    Activity,
    Documents,
    Records,
    Git,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// What happened in the period, constrained to the source's knowledge.
    Review {
        project: Option<String>,
        since_ms: i64,
        until_ms: i64,
        known_before_ms: Option<i64>,
        cursor: Option<String>,
    },
    /// Composed on the reader from existing, scoped recall operations.
    Resume {
        project: String,
        cursor: Option<String>,
    },
    /// Reopen explicit, version-pinned references from one saved record.
    CheckCitations { project: String, key: String },
    Timeline {
        project: Option<String>,
        since_ms: Option<i64>,
        until_ms: Option<i64>,
        source: Option<TimelineSource>,
        device_id: Option<String>,
        session_id: Option<String>,
        query: Option<String>,
        cursor: Option<String>,
        #[serde(default = "timeline::default_limit")]
        limit: usize,
        #[serde(default)]
        oldest_first: bool,
    },
    Projects {
        project: Option<String>,
        #[serde(default)]
        offset: usize,
    },
    Browse {
        project: String,
        category: Option<Category>,
        #[serde(default)]
        offset: usize,
    },
    Originals {
        project: String,
        document_id: String,
        version_id: Option<String>,
        head_sha256: Option<String>,
        #[serde(default)]
        offset: usize,
        cursor: Option<String>,
    },
    Find {
        project: Option<String>,
        query: String,
        mode: SearchMode,
        limit: usize,
        category: Option<Category>,
    },
    Read {
        project: Option<String>,
        key: String,
        #[serde(default)]
        offset: usize,
    },
}

impl Request {
    pub fn project(&self) -> Option<&str> {
        match self {
            Self::Browse { project, .. }
            | Self::Originals { project, .. }
            | Self::CheckCitations { project, .. }
            | Self::Resume { project, .. } => Some(project),
            Self::Review { project, .. }
            | Self::Projects { project, .. }
            | Self::Timeline { project, .. }
            | Self::Find { project, .. }
            | Self::Read { project, .. } => project.as_deref(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(id) = self.project() {
            validate_id(id)?;
        }
        match self {
            Self::Review { .. } => review::Window::parse(self).map(|_| ())?,
            Self::Resume { cursor, .. } => resume::validate_cursor(cursor.as_deref())?,
            Self::CheckCitations { key, .. } => ensure!(
                key.starts_with("record:") && valid_key(key),
                "Choose one complete record: citation for a decision or iteration"
            ),
            Self::Timeline { .. } => timeline::Window::parse(self).map(|_| ())?,
            Self::Find { query, limit, .. } => {
                ensure!((1..=20).contains(limit), "Choose a limit between 1 and 20");
                ensure!(
                    !query.trim().is_empty() && query.len() <= 2048 && !query.contains('\0'),
                    "Enter a search query of up to 2048 bytes"
                );
            }
            Self::Originals {
                document_id,
                version_id,
                head_sha256,
                offset,
                cursor,
                ..
            } => {
                ensure!(
                    originals::valid_hash(document_id)
                        && version_id.as_deref().is_none_or(originals::valid_hash),
                    "Choose a complete document ID and, if supplied, a complete version ID"
                );
                ensure!(
                    head_sha256.as_deref().is_none_or(originals::valid_hash)
                        && (*offset == 0 || head_sha256.is_some()),
                    "Supply the first page's head_sha256 (--head) when continuing a version list"
                );
                ensure!(
                    match version_id {
                        Some(_) =>
                            *offset == 0
                                && cursor
                                    .as_ref()
                                    .is_none_or(|v| !v.is_empty() && v.len() <= 256),
                        None => cursor.is_none(),
                    },
                    "Use offset to list versions or cursor with an exact version"
                );
            }
            Self::Read {
                key,
                project,
                offset,
            } => {
                ensure!(
                    valid_key(key),
                    "Use a complete citation key returned by find"
                );
                ensure!(
                    !key.starts_with("original:") || (project.is_some() && *offset == 0),
                    "Original proof requires a single project and offset zero"
                );
            }
            Self::Projects { .. } | Self::Browse { .. } => {}
        }
        Ok(())
    }

    /// Pin the reply to the requested operation, page, and selected project.
    /// The caller checks the server identity and active device separately.
    pub fn validate_response(&self, response: &Response) -> Result<()> {
        let scoped = |hit: &Hit| {
            valid_key(&hit.key)
                && self
                    .project()
                    .is_none_or(|id| hit.project_id.as_deref() == Some(id))
        };
        let next = |at: usize, len: usize, offset: Option<usize>| {
            offset.is_none_or(|end| len > 0 && at.checked_add(len) == Some(end))
        };
        let valid = match (self, response) {
            (Self::Review { .. }, Response::Review { report }) => report.matches(self),
            (Self::Originals { .. }, Response::Originals { page }) => page.matches(self),
            (Self::Timeline { .. }, Response::Timeline { items, next_cursor }) => {
                items.iter().all(|entry| scoped(&entry.hit))
                    && timeline::Window::parse(self)?.check_page(items, next_cursor.as_deref())
            }
            (
                Self::Projects { offset, .. },
                Response::Projects {
                    projects,
                    next_offset,
                },
            ) => {
                projects.len() <= 40
                    && next(*offset, projects.len(), *next_offset)
                    && projects.iter().all(|p| {
                        validate_id(&p.id).is_ok() && self.project().is_none_or(|id| p.id == id)
                    })
            }
            (Self::Browse { offset, .. }, Response::Browse { items, next_offset }) => {
                items.len() <= 20
                    && next(*offset, items.len(), *next_offset)
                    && items.iter().all(scoped)
            }
            (
                Self::Find { mode, limit, .. },
                Response::Matches {
                    results,
                    requested_mode,
                    examined,
                    semantic_coverage,
                    ..
                },
            ) => {
                mode == requested_mode
                    && results.len() <= *limit
                    && results.iter().all(scoped)
                    && semantic_coverage <= examined
            }
            (
                Self::Read { key, offset, .. },
                Response::Evidence {
                    hit,
                    text,
                    offset: at,
                    next_offset,
                    related,
                },
            ) => {
                offset == at
                    && &hit.key == key
                    && originals::matches_read(hit, *next_offset, related)
                    && scoped(hit)
                    && text.chars().count() <= 4096
                    && next(*offset, text.chars().count(), *next_offset)
                    && related.len() <= 16
                    && related.iter().all(|link| valid_key(&link.key))
            }
            _ => false,
        };
        ensure!(
            valid,
            "Workspace returned evidence outside the requested scope or page"
        );
        Ok(())
    }
}

fn valid_key(key: &str) -> bool {
    let Some((kind, id)) = key.split_once(':') else {
        return false;
    };
    let size = match kind {
        "original" => return originals::parse_key(key).is_some(),
        "event" | "section" => 64,
        "record" | "git" => 32,
        _ => return false,
    };
    id.len() == size && id.bytes().all(|c| c.is_ascii_hexdigit())
}

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub title: String,
    pub events: usize,
    pub imported_events: usize,
    pub earliest_event_ms: Option<i64>,
    pub latest_event_ms: Option<i64>,
    pub records: usize,
    pub documents: usize,
}

/// Present on records-only browse pages. Kept out of search, timelines
/// and citation bodies; older readers ignore this optional metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RecordStamp {
    pub record_id: String,
    pub current: bool,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<resume::Selection>,
    /// Effective retirement from the complete saved history, not authored status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hit {
    pub key: String,
    pub project_id: Option<String>,
    pub kind: String,
    pub title: String,
    pub source: String,
    pub location: String,
    pub timestamp_ms: Option<i64>,
    pub excerpt: String,
    #[serde(default = "one")]
    pub occurrences: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) record_stamp: Option<RecordStamp>,
}

fn one() -> usize {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Link {
    pub key: String,
    pub relation: String,
    pub title: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Response {
    Review {
        #[serde(flatten)]
        report: Box<review::Report>,
    },
    Citations {
        #[serde(flatten)]
        report: Box<citations::Report>,
    },
    Resume {
        #[serde(flatten)]
        brief: Box<resume::Brief>,
    },
    Originals {
        #[serde(flatten)]
        page: originals::Page,
    },
    Timeline {
        items: Vec<TimelineEntry>,
        next_cursor: Option<String>,
    },
    Browse {
        items: Vec<Hit>,
        next_offset: Option<usize>,
    },
    Projects {
        projects: Vec<ProjectSummary>,
        next_offset: Option<usize>,
    },
    Matches {
        requested_mode: SearchMode,
        effective_mode: SearchMode,
        fallback_reason: Option<String>,
        examined: usize,
        #[serde(default, skip_serializing_if = "is_zero")]
        excluded_lookups: usize,
        semantic_coverage: usize,
        results: Vec<Hit>,
    },
    Evidence {
        #[serde(flatten)]
        hit: Box<Hit>,
        text: String,
        offset: usize,
        next_offset: Option<usize>,
        related: Vec<Link>,
    },
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

type Fetch<'a> = dyn FnMut(&Request) -> Result<Response> + 'a;

/// One project, validated pages only. This bounds requests started, not the
/// completion time of an already running read or final publication check.
fn scoped_reader<'a>(
    project: &'a str,
    fetch: &'a mut Fetch<'_>,
) -> impl FnMut(&Request) -> Result<Response> + 'a {
    let started = Instant::now();
    let mut count = 0;
    move |q| {
        count += 1;
        ensure!(
            count <= 192 && started.elapsed() < Duration::from_secs(30),
            "Too many or slow evidence reads. Browse records directly or upgrade the workspace for compact reads."
        );
        ensure!(
            q.project() == Some(project),
            "Evidence outside chosen project"
        );
        q.validate()?;
        let result = fetch(q)?;
        q.validate_response(&result)?;
        Ok(result)
    }
}

enum SourceMode {
    Published,
    Local { allow_cache: bool },
}

/// Execute on the owner's server with the most recent published library, if any.
pub fn execute(journal: &Journal, library: Option<&Path>, request: &Request) -> Result<Response> {
    execute_in(Some(journal), library, request, SourceMode::Published)
}

/// The MCP reader passes allow_cache=false: never create models or indexes in a
/// user profile just because a read-only tool was invoked.
pub fn execute_local(
    journal: Option<&Journal>,
    library: Option<&Path>,
    request: &Request,
    allow_cache: bool,
) -> Result<Response> {
    execute_in(journal, library, request, SourceMode::Local { allow_cache })
}

fn execute_in(
    journal: Option<&Journal>,
    library: Option<&Path>,
    request: &Request,
    source: SourceMode,
) -> Result<Response> {
    request.validate()?;
    ensure!(
        !request.is_original_lookup(),
        "Use the paired HTTPS workspace to verify published originals"
    );
    ensure!(
        journal.is_some() || library.is_some(),
        "No local activity or library. Connect to a workspace or add a project first."
    );
    let guard = library.map(LibraryLock::read).transpose()?;
    let lib = library.map(Library::open_read_only).transpose()?;
    let sources = sources::Sources {
        journal,
        library: lib.as_ref(),
        project: request.project(),
        published: matches!(source, SourceMode::Published),
    };
    match request {
        Request::Review { .. } => {
            ensure!(
                !sources.published,
                "Use verified publication frames for a remote review"
            );
            review::build(request, journal, lib.as_ref(), None)
        }
        Request::CheckCitations { project, key } => {
            ensure!(!sources.published, "Check citations on the reader");
            citations::check(project, key, false, &mut |q| page(&sources, q))
        }
        Request::Resume { project, cursor } => {
            ensure!(!sources.published, "Compose a brief on the reader");
            resume::build(project, cursor.as_deref(), "local", &mut |q| {
                page(&sources, q)
            })
        }
        Request::Find {
            query,
            mode,
            limit,
            category,
            ..
        } => {
            let ranking = rank::Ranking::new(query, *mode).collect(
                &sources,
                *category,
                journal.map(Journal::directory).or(library),
                !matches!(source, SourceMode::Local { allow_cache: false }),
            )?;
            drop(lib);
            drop(guard);
            // Embedding a cold corpus can take seconds; release both
            // the library lock and journal statements before that work.
            ranking.finish(*limit)
        }
        _ => page(&sources, request),
    }
}

fn page(sources: &sources::Sources<'_>, request: &Request) -> Result<Response> {
    match request {
        Request::Timeline { .. } => timeline::Window::parse(request)?.page(sources),
        Request::Browse {
            category, offset, ..
        } => sources.browse(*category, *offset),
        Request::Projects { offset, .. } => sources.projects(*offset),
        Request::Read { key, offset, .. } => sources.read(key, *offset),
        _ => anyhow::bail!("Expected a catalog, inventory, timeline or citation page"),
    }
}
