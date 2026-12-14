//! A dated, reproducible reading of retained evidence, not a second journal.
//! Separate an event's source date, its arrival here and a record's publication.
//! Never promote a reported result to a measured one or a proposal to policy.
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Request, Response, TimelineChanged, clip, valid_key};
use crate::journal::{Journal, validate_id};
use crate::library::{Library, digest};

mod activity;
mod documents;
mod records;

const MAX_ITEMS: usize = 20_000;
const PAGE: usize = 24;
const PAGE_BYTES: usize = 40 * 1024;

#[derive(Debug)]
pub(crate) enum Issue {
    HistoryGap,
    Limit,
}

impl std::fmt::Display for Issue {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::HistoryGap => "An earlier decision or iteration is unavailable in the current publication. Cannot verify historical decisions. Choose another period or ask the owner to check the retained versions.",
            Self::Limit => "This review exceeds the evidence budget. Narrow the period or project, or use Timeline.",
        })
    }
}

impl std::error::Error for Issue {}

/// Publication frames as seen by this receiver. None is a real empty
/// publication, never an instruction to fall back to today's records.
pub(crate) struct Frames<'a> {
    pub start: Option<&'a Library>,
    pub end: Option<&'a Library>,
    pub end_at: Option<i64>,
    pub known: Option<&'a Library>,
}

#[derive(Clone, Copy)]
pub(super) struct Window<'a> {
    project: Option<&'a str>,
    since: i64,
    until: i64,
    known: Option<i64>,
    cursor: Option<&'a str>,
}

impl<'a> Window<'a> {
    pub(super) fn parse(request: &'a Request) -> Result<Self> {
        let Request::Review {
            project,
            since_ms,
            until_ms,
            known_before_ms,
            cursor,
        } = request
        else {
            anyhow::bail!("Expected a dated review")
        };
        ensure!(
            *since_ms >= 0 && since_ms < until_ms && known_before_ms.is_none_or(|k| k >= *until_ms),
            "Use nonnegative Unix milliseconds, an exclusive end after the start and a knowledge cutoff no earlier than the end"
        );
        if let Some(c) = cursor {
            parse_cursor(c).context("Invalid review cursor")?;
        }
        Ok(Self {
            project: project.as_deref(),
            since: *since_ms,
            until: *until_ms,
            known: *known_before_ms,
            cursor: cursor.as_deref(),
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub projects: usize,
    pub events: usize,
    pub failures: usize,
    pub passed: usize,
    pub decisions: usize,
    pub changes: usize,
    pub follow_ups: usize,
    pub late: usize,
    pub unknown_arrivals: usize,
    pub skipped_lookups: usize,
    pub compared_publications: bool,
    pub documents_compared: usize,
    pub documents_changed: usize,
    pub document_gaps: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Link {
    pub key: String,
    pub relation: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Row {
    pub project_id: String,
    pub key: String,
    pub kind: String,
    pub title: String,
    pub text: String,
    pub at_ms: i64,
    pub seen_ms: Option<i64>,
    pub source: String,
    pub actor: Option<String>,
    pub status: Option<String>,
    pub active: bool,
    pub late: bool,
    /// Receipt order crossed the period end before this clock reading.
    /// Omit the normal case to preserve existing report identities.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub late_by_order: bool,
    pub previous_key: Option<String>,
    pub replaces_key: Option<String>,
    pub links: Vec<Link>,
    pub open_work: Vec<String>,
    pub verification: Vec<String>,
}

impl Row {
    // Limit presentation only. Original evidence and references remain intact.
    fn link(&mut self, key: &str, relation: &str) {
        if self.links.len() < 6 && self.key != key && !self.links.iter().any(|l| l.key == key) {
            self.links.push(Link {
                key: key.into(),
                relation: relation.into(),
            });
        }
    }

    fn rank(&self) -> u8 {
        match self.kind.as_str() {
            "decision" if self.active => 0,
            "decision" | "iteration" if !self.open_work.is_empty() => 1,
            "decision" | "iteration" | "document" => 2,
            "failure" | "tool_error" | "interruption" => 3,
            "patch" | "reported" | "passed" => 4,
            _ => 5,
        }
    }

    fn valid(&self, w: Window<'_>) -> bool {
        if validate_id(&self.project_id).is_err()
            || w.project.is_some_and(|p| p != self.project_id)
            || self.at_ms < 0
            || !valid_key(&self.key)
            || self.links.len() > 6
            || (self.late_by_order
                && (!self.key.starts_with("event:")
                    || self.seen_ms.is_none_or(|at| at >= w.until)
                    || w.known == Some(w.until)))
            || self
                .links
                .iter()
                .any(|l| !valid_key(&l.key) || l.key == self.key)
        {
            return false;
        }
        if self.key.starts_with("section:") {
            return self.kind == "document"
                && self.source == "library_publication"
                && (w.since..w.until).contains(&self.at_ms)
                && self.seen_ms.is_none()
                && self.status.is_none()
                && !self.active
                && !self.late
                && self
                    .previous_key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("section:") && valid_key(k) && k != self.key)
                && self.replaces_key.is_none();
        }
        if self.key.starts_with("record:") {
            return matches!(self.kind.as_str(), "decision" | "iteration")
                && matches!(
                    self.status.as_deref(),
                    Some("accepted" | "proposed" | "superseded")
                )
                && (!self.active
                    || (self.kind == "decision" && self.status.as_deref() == Some("accepted")))
                && self.seen_ms.is_none()
                && self.source == "record_version"
                && [self.previous_key.as_deref(), self.replaces_key.as_deref()]
                    .into_iter()
                    .flatten()
                    .all(|k| k.starts_with("record:") && valid_key(k) && k != self.key);
        }
        self.key.starts_with("event:")
            && matches!(
                self.kind.as_str(),
                "failure"
                    | "passed"
                    | "tool_error"
                    | "interruption"
                    | "reported"
                    | "prompt"
                    | "reply"
                    | "patch"
                    | "tool"
                    | "command"
            )
            && (w.since..w.until).contains(&self.at_ms)
            && self.seen_ms.is_none_or(|at| at >= 0)
            && w.known
                .is_none_or(|cut| self.seen_ms.is_some_and(|ms| ms < cut))
            && self.late == (self.late_by_order || self.seen_ms.is_some_and(|ms| ms >= w.until))
            && self.status.is_none()
            && !self.active
            && self.previous_key.is_none()
            && self.replaces_key.is_none()
            && (!matches!(self.kind.as_str(), "failure" | "passed") || self.source == "run")
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub project_id: Option<String>,
    pub remote: bool,
    pub since_ms: i64,
    pub until_ms: i64,
    pub known_before_ms: Option<i64>,
    pub report_id: String,
    pub totals: Totals,
    pub items: Vec<Row>,
    pub offset: usize,
    pub total_items: usize,
    pub next_cursor: Option<String>,
}

fn bookmark(report: &str, offset: usize) -> String {
    format!(
        "w1.{offset}.{}",
        digest(format!("{report}:{offset}").as_bytes())
    )
}

fn parse_cursor(token: &str) -> Option<usize> {
    let (value, hash) = token.strip_prefix("w1.")?.split_once('.')?;
    let at = value.parse::<usize>().ok()?;
    ((1..MAX_ITEMS).contains(&at)
        && hash.len() == 64
        && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some(at)
}

impl Report {
    pub(super) fn matches(&self, req: &Request) -> bool {
        let Ok(w) = Window::parse(req) else {
            return false;
        };
        let Some(end) = self.offset.checked_add(self.items.len()) else {
            return false;
        };
        let mut keys = BTreeSet::new();
        self.project_id.as_deref() == w.project
            && self.since_ms == w.since
            && self.until_ms == w.until
            && self.known_before_ms == w.known
            && self.report_id.len() == 64
            && self.report_id.bytes().all(|b| b.is_ascii_hexdigit())
            && self.items.len() <= PAGE
            && (self.total_items == 0 || !self.items.is_empty())
            && end <= self.total_items
            && self.total_items <= MAX_ITEMS
            && self.offset == w.cursor.and_then(parse_cursor).unwrap_or_default()
            && w.cursor
                .is_none_or(|t| t == bookmark(&self.report_id, self.offset))
            && self.next_cursor == (end < self.total_items).then(|| bookmark(&self.report_id, end))
            && self
                .items
                .iter()
                .all(|row| row.valid(w) && keys.insert((&row.project_id, &row.key)))
    }
}

/// A projection identity covers the authorized scope, the question, every
/// displayed row and each complete underlying source. Not an access token.
#[derive(Default)]
struct Draft {
    totals: Totals,
    items: Vec<Row>,
    inputs: Sha256,
}

impl Draft {
    fn push(&mut self, row: Row, hash: &str) -> Result<usize> {
        ensure!(self.items.len() < MAX_ITEMS, Issue::Limit);
        self.inputs.update(hash.as_bytes());
        self.totals.late += usize::from(row.late);
        self.items.push(row);
        Ok(self.items.len() - 1)
    }
}

pub(crate) fn build(
    request: &Request,
    journal: Option<&Journal>,
    current: Option<&Library>,
    frames: Option<Frames<'_>>,
) -> Result<Response> {
    let w = Window::parse(request)?;
    let remote = frames.is_some();
    let mut draft = Draft::default();
    if let Some(j) = journal {
        activity::add(&mut draft, w, j)?;
    }
    if let (Some(lib), Some(f)) = (current, frames.as_ref()) {
        documents::add(&mut draft, w, lib, f)?;
    }
    records::add(&mut draft, w, current, frames)?;
    let Draft {
        mut items,
        mut totals,
        mut inputs,
    } = draft;
    totals.projects = items
        .iter()
        .map(|r| r.project_id.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    items.sort_by(|a, b| {
        a.rank()
            .cmp(&b.rank())
            .then(b.at_ms.cmp(&a.at_ms))
            .then(a.key.cmp(&b.key))
    });
    let identity = journal.map(|j| (j.workspace_id(), j.device_id()));
    inputs.update(serde_json::to_vec(&(
        "review-v1",
        identity,
        remote,
        w.project,
        w.since,
        w.until,
        w.known,
        &totals,
    ))?);
    for row in &items {
        inputs.update(serde_json::to_vec(row)?);
    }
    let report_id = format!("{:x}", inputs.finalize());
    let offset = w.cursor.and_then(parse_cursor).unwrap_or_default();
    if let Some(token) = w.cursor {
        ensure!(
            token == bookmark(&report_id, offset) && offset < items.len(),
            TimelineChanged
        );
    }
    let total_items = items.len();
    let mut page = Vec::new();
    let mut bytes = 0;
    for row in items.into_iter().skip(offset).take(PAGE) {
        bytes += serde_json::to_vec(&row)?.len();
        if bytes > PAGE_BYTES {
            ensure!(!page.is_empty(), "Review row exceeds the response budget");
            break;
        }
        page.push(row);
    }
    let next = offset + page.len();
    let report = Report {
        project_id: w.project.map(str::to_owned),
        remote,
        since_ms: w.since,
        until_ms: w.until,
        known_before_ms: w.known,
        report_id: report_id.clone(),
        totals,
        items: page,
        offset,
        total_items,
        next_cursor: (next < total_items).then(|| bookmark(&report_id, next)),
    };
    ensure!(
        report.matches(request),
        "Review evidence did not match the selected period"
    );
    Ok(Response::Review {
        report: Box::new(report),
    })
}
