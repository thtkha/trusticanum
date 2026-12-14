//! Chronological recall is not ranked search. An occurrence or an immutable
//! record version appears once, including retries with identical output.
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::rank::{original_offset, passage};
use super::sources::{Sources, event_item, hit, label, record_text};
use super::{Hit, Request, Response, clip, valid_key};
use crate::journal::validate_id;
use crate::library::{Library, digest};
use crate::projects::ProjectRecord;

#[derive(Debug)]
pub(crate) struct TimelineChanged;

impl std::fmt::Display for TimelineChanged {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Evidence changed; refresh the timeline from the first page")
    }
}

impl std::error::Error for TimelineChanged {}

pub(super) fn default_limit() -> usize {
    20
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
pub enum TimelineSource {
    Codex,
    Claude,
    Commands,
    Imports,
    Records,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeBasis {
    Occurred,
    Observed,
    Recorded,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TimelineEntry {
    #[serde(flatten)]
    pub hit: Hit,
    pub project_title: String,
    pub time_basis: TimeBasis,
    pub observed_at_ms: Option<i64>,
    pub occurred_on: Option<String>,
    pub device_id: Option<String>,
    pub session_id: Option<String>,
    pub actor: Option<String>,
    pub source_sequence: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) observation: Option<super::resume::Observation>,
}

// Source sequence preserves the order of co-timed transcript lines. The key
// breaks ties across devices deterministically, without claiming causality.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Position {
    at: i64,
    sequence: i64,
    key: String,
}

#[derive(Default, Eq, PartialEq)]
struct Anchors {
    event: Option<String>,
    version: Option<String>,
}

struct Cursor {
    anchors: Anchors,
    tail: Position,
}

pub(super) struct Window<'a> {
    since: i64,
    until: Option<i64>,
    source: Option<TimelineSource>,
    device: Option<&'a str>,
    session: Option<&'a str>,
    needle: Option<String>,
    limit: usize,
    oldest: bool,
    scope: String,
    cursor: Option<Cursor>,
}

fn valid_device(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

impl<'a> Window<'a> {
    pub fn parse(request: &'a Request) -> Result<Self> {
        let Request::Timeline {
            project,
            since_ms,
            until_ms,
            source,
            device_id,
            session_id,
            query,
            cursor,
            limit,
            oldest_first,
        } = request
        else {
            unreachable!()
        };
        let since = since_ms.unwrap_or(0);
        ensure!(
            since >= 0 && until_ms.is_none_or(|end| since < end),
            "Use nonnegative Unix milliseconds and an exclusive end after the start"
        );
        ensure!((1..=50).contains(limit), "Timeline limit must be in 1..=50");
        ensure!(
            device_id.as_deref().is_none_or(valid_device),
            "Expected a 32-digit hexadecimal device ID"
        );
        if let Some(session) = session_id {
            validate_id(session)?;
        }
        if let Some(q) = query {
            ensure!(
                !q.trim().is_empty() && q.len() <= 2048 && !q.contains('\0'),
                "Enter a timeline query of up to 2048 bytes"
            );
        }
        let needle = query.as_deref().map(|q| q.trim().to_lowercase());
        let scope = digest(&serde_json::to_vec(&(
            project,
            since,
            until_ms,
            source,
            device_id,
            session_id,
            &needle,
            oldest_first,
        ))?);
        let mut window = Self {
            since,
            until: *until_ms,
            source: *source,
            device: device_id.as_deref(),
            session: session_id.as_deref(),
            needle,
            limit: *limit,
            oldest: *oldest_first,
            scope,
            cursor: None,
        };
        if let Some(token) = cursor {
            window.cursor = Some(
                window
                    .decode(token)
                    .context("Invalid timeline cursor or changed filters; refresh the timeline")?,
            );
        }
        Ok(window)
    }

    // A continuation is a bookmark, not an authorization token. Recheck the
    // requested project and resolve both anchors inside that scope on every page.
    fn encode(&self, anchors: &Anchors, tail: &Position) -> String {
        let event = anchors.event.as_deref().unwrap_or("-");
        let version = anchors.version.as_deref().unwrap_or("-");
        let prefix = format!(
            "t1.{event}.{version}.{}.{}.{}",
            tail.at, tail.sequence, tail.key
        );
        let checksum = digest(format!("{}:{prefix}", self.scope).as_bytes());
        format!("{prefix}.{checksum}")
    }

    fn decode(&self, token: &str) -> Option<Cursor> {
        if token.len() > 320 || !token.is_ascii() {
            return None;
        }
        let mut parts = token.split('.');
        if parts.next()? != "t1" {
            return None;
        }
        let event = parts.next()?;
        let version = parts.next()?;
        let anchors = Anchors {
            event: (event != "-").then(|| event.to_owned()),
            version: (version != "-").then(|| version.to_owned()),
        };
        let tail = Position {
            at: parts.next()?.parse().ok()?,
            sequence: parts.next()?.parse().ok()?,
            key: parts.next()?.to_owned(),
        };
        if !self.in_range(tail.at)
            || tail.sequence < 0
            || !valid_key(&tail.key)
            || anchors
                .event
                .as_ref()
                .is_some_and(|id| !valid_key(&format!("event:{id}")))
            || anchors
                .version
                .as_ref()
                .is_some_and(|id| !valid_key(&format!("record:{id}")))
            || !(tail.key.starts_with("event:") && anchors.event.is_some()
                || tail.key.starts_with("record:") && anchors.version.is_some())
            || self.encode(&anchors, &tail) != token
        {
            return None;
        }
        Some(Cursor { anchors, tail })
    }

    fn in_range(&self, at: i64) -> bool {
        self.since <= at && self.until.is_none_or(|end| at < end)
    }

    fn follows(&self, position: &Position, previous: &Position) -> bool {
        if self.oldest {
            position > previous
        } else {
            position < previous
        }
    }

    fn matches_source(&self, source: &str, device: Option<&str>, session: Option<&str>) -> bool {
        use TimelineSource::*;
        let matches = match source {
            "run" | "record" => self.source.is_none_or(|s| s == Commands),
            "codex" => self.source.is_none_or(|s| s == Codex),
            "claude" => self.source.is_none_or(|s| s == Claude),
            "codex_transcript" => self.source.is_none_or(|s| matches!(s, Codex | Imports)),
            "claude_transcript" => self.source.is_none_or(|s| matches!(s, Claude | Imports)),
            "record_version" => self.source.is_none_or(|s| s == Records),
            _ => false,
        };
        matches
            && self.device.is_none_or(|id| Some(id) == device)
            && self.session.is_none_or(|id| Some(id) == session)
    }

    pub fn check_page(&self, items: &[TimelineEntry], next: Option<&str>) -> bool {
        if items.len() > self.limit {
            return false;
        }
        let mut previous = self.cursor.as_ref().map(|c| c.tail.clone());
        let mut seen = BTreeSet::new();
        if let Some(cursor) = &self.cursor {
            seen.insert(cursor.tail.key.as_str());
        }
        for entry in items {
            let h = &entry.hit;
            let Some(at) = h.timestamp_ms else {
                return false;
            };
            let pos = Position {
                at,
                sequence: entry.source_sequence.unwrap_or(0),
                key: h.key.clone(),
            };
            if !self.in_range(at)
                || pos.sequence < 0
                || h.occurrences != 1
                || !seen.insert(h.key.as_str())
                || previous.as_ref().is_some_and(|p| !self.follows(&pos, p))
                || !h
                    .project_id
                    .as_deref()
                    .is_some_and(|id| validate_id(id).is_ok())
                || !self.matches_source(
                    &h.source,
                    entry.device_id.as_deref(),
                    entry.session_id.as_deref(),
                )
                || !entry.valid_provenance(at)
            {
                return false;
            }
            previous = Some(pos);
        }
        next.is_none_or(|token| {
            !items.is_empty()
                && self.decode(token).is_some_and(|next| {
                    self.cursor
                        .as_ref()
                        .is_none_or(|c| c.anchors == next.anchors)
                        && previous.as_ref() == Some(&next.tail)
                })
        })
    }

    pub fn page(&self, sources: &Sources<'_>) -> Result<Response> {
        // Keep only a page and one look-ahead key, never every output stream.
        // Without a literal query, read bodies only for the rows we will show.
        let mut selected = BTreeSet::new();
        let mut consider = |p: Position| -> Result<()> {
            if !self.in_range(p.at)
                || self
                    .cursor
                    .as_ref()
                    .is_some_and(|c| !self.follows(&p, &c.tail))
            {
                return Ok(());
            }
            if selected.len() > self.limit {
                let worst = if self.oldest {
                    selected.last()
                } else {
                    selected.first()
                };
                if worst.is_some_and(|last| !self.follows(last, &p)) {
                    return Ok(());
                }
            }
            if self.needle.is_some() && self.load(sources, &p)?.is_none() {
                return Ok(());
            }
            selected.insert(p);
            if selected.len() > self.limit + 1 {
                if self.oldest {
                    selected.pop_last();
                } else {
                    selected.pop_first();
                }
            }
            Ok(())
        };

        // None on an existing cursor means this stream was empty on page one.
        let initial = self.cursor.is_none();
        let prior = self.cursor.as_ref().map(|c| &c.anchors);
        let mut anchors = Anchors::default();
        let event = prior.and_then(|a| a.event.as_deref());
        if (initial || event.is_some())
            && self.source != Some(TimelineSource::Records)
            && let Some(j) = sources.journal
        {
            anchors.event = j.timeline_headers(sources.project, event, self.oldest, |header| {
                if self.matches_source(
                    &label(header.source)?,
                    Some(&header.device_id),
                    Some(&header.session_id),
                ) {
                    consider(Position {
                        at: header.occurred_at_ms.unwrap_or(header.observed_at_ms),
                        sequence: header.source_sequence.unwrap_or(0),
                        key: format!("event:{}", header.event_id),
                    })?;
                }
                Ok(())
            })?;
        }
        let version = prior.and_then(|a| a.version.as_deref());
        if (initial || version.is_some())
            && self.matches_source("record_version", None, None)
            && let Some(lib) = sources.library
            && lib.schema_version()? >= 6
        {
            anchors.version = versions(lib, sources.project, version, self.oldest, &mut consider)?;
        }
        ensure!(prior.is_none_or(|a| a == &anchors), TimelineChanged);
        let mut items = Vec::new();
        let mut last = None;
        let mut bytes = 0;
        while items.len() < self.limit && !selected.is_empty() {
            let p = if self.oldest {
                selected.pop_first()
            } else {
                selected.pop_last()
            }
            .unwrap();
            let entry = self.load(sources, &p)?.context(TimelineChanged)?;
            // Leave room for the cursor and envelope in the 64 KiB MCP result.
            bytes += serde_json::to_vec(&entry)?.len();
            if bytes > 56 * 1024 {
                ensure!(
                    !items.is_empty(),
                    "Timeline entry exceeds the response budget"
                );
                selected.insert(p);
                break;
            }
            items.push(entry);
            last = Some(p);
        }
        let next_cursor = last
            .filter(|_| !selected.is_empty())
            .map(|p| self.encode(&anchors, &p));
        Ok(Response::Timeline { items, next_cursor })
    }

    fn load(&self, sources: &Sources<'_>, p: &Position) -> Result<Option<TimelineEntry>> {
        let (mut entry, body) = if let Some(id) = p.key.strip_prefix("event:") {
            let journal = sources.journal.context("Missing timeline journal")?;
            let event = journal.get(sources.project, id)?;
            let h = &event.header;
            let basis = if h.occurred_at_ms.is_some() {
                TimeBasis::Occurred
            } else {
                TimeBasis::Observed
            };
            let (observed, device, session, actor, sequence) = (
                h.observed_at_ms,
                h.device_id.clone(),
                h.session_id.clone(),
                h.actor.clone(),
                h.source_sequence,
            );
            let turn_id = h.turn_id.clone();
            let observation = super::resume::Observation::from_event(&event)?;
            let item = event_item(event, false, journal)?;
            (
                TimelineEntry {
                    hit: item.hit,
                    project_title: String::new(),
                    time_basis: basis,
                    observed_at_ms: Some(observed),
                    occurred_on: None,
                    device_id: Some(device),
                    session_id: Some(session),
                    actor,
                    source_sequence: sequence,
                    turn_id,
                    observation,
                },
                item.body,
            )
        } else {
            version_entry(sources, p)?
        };
        let at = if let Some(needle) = &self.needle {
            if let Some(folded) = body.to_lowercase().find(needle) {
                original_offset(&body, folded)
            } else if [
                &entry.hit.title,
                &entry.hit.location,
                entry.actor.as_ref().unwrap_or(&entry.hit.source),
            ]
            .iter()
            .any(|s| s.to_lowercase().contains(needle))
            {
                0
            } else {
                return Ok(None);
            }
        } else {
            0
        };
        entry.hit.excerpt = passage(&body, at);
        let id = entry
            .hit
            .project_id
            .as_deref()
            .context("Missing timeline project")?;
        entry.project_title = project_title(sources, id)?;
        Ok(Some(entry))
    }
}

impl TimelineEntry {
    fn valid_provenance(&self, at: i64) -> bool {
        let h = &self.hit;
        if h.source == "record_version" {
            return self.time_basis == TimeBasis::Recorded
                && matches!(h.kind.as_str(), "decision" | "iteration")
                && h.key.starts_with("record:")
                && h.version_id.as_deref() == h.key.strip_prefix("record:")
                && self.device_id.is_none()
                && self.session_id.is_none()
                && self.turn_id.is_none()
                && self.observation.is_none()
                && self.source_sequence.is_none_or(|v| v > 0)
                && self.observed_at_ms.is_none()
                && self
                    .actor
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty() && s.len() <= 128);
        }
        let kind_ok = match h.kind.as_str() {
            "command" => true,
            "prompt" | "reply" | "patch" | "tool" | "interruption" => {
                !matches!(h.source.as_str(), "run" | "record")
            }
            _ => false,
        };
        kind_ok
            && h.key.starts_with("event:")
            && self
                .turn_id
                .as_deref()
                .is_none_or(|id| validate_id(id).is_ok())
            && self.observation.as_ref().is_none_or(|o| o.matches(h))
            && self.actor.as_deref().is_none_or(|a| validate_id(a).is_ok())
            && h.version_id.is_none()
            && self.occurred_on.is_none()
            && self.device_id.as_deref().is_some_and(valid_device)
            && self
                .session_id
                .as_deref()
                .is_some_and(|s| validate_id(s).is_ok())
            && self.observed_at_ms.is_some_and(|t| {
                t >= 0
                    && match self.time_basis {
                        TimeBasis::Occurred => true,
                        TimeBasis::Observed => t == at,
                        TimeBasis::Recorded => false,
                    }
            })
            && (!h.source.ends_with("_transcript")
                || self.time_basis == TimeBasis::Occurred && self.source_sequence.is_some())
    }
}

fn versions(
    lib: &Library,
    project: Option<&str>,
    anchor: Option<&str>,
    oldest: bool,
    mut visit: impl FnMut(Position) -> Result<()>,
) -> Result<Option<String>> {
    let scope = if project.is_some() {
        "project_id=?1"
    } else {
        "?1 IS NULL"
    };
    let bound = if anchor.is_some() {
        "id=?2"
    } else {
        "?2 IS NULL"
    };
    let last = lib
        .db
        .query_row(
            &format!(
                "SELECT seq,id FROM project_record_versions WHERE {scope} AND {bound}
                      ORDER BY seq DESC LIMIT 1"
            ),
            params![project, anchor],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((seq, id)) = last else {
        ensure!(anchor.is_none(), TimelineChanged);
        return Ok(None);
    };
    // created_at is the UTC instant this immutable version was written. A
    // retrospective occurred_on is a date, not a midnight timestamp.
    // SQLite can persist more than one revision in a millisecond. Preserve
    // save order within ties, not the lexical order of random IDs. Calculate
    // the ordinal inside this scope/prefix; never expose global row numbers.
    let direction = if oldest { "ASC" } else { "DESC" };
    let mut stmt = lib.db.prepare(&format!(
        "WITH clocks AS (
            SELECT id,seq,json_extract(snapshot,'$.created_at') AS stamp
            FROM project_record_versions WHERE {scope} AND seq<=?2
         )
         SELECT id, CAST(round(unixepoch(stamp,'subsec') * 1000) AS INTEGER),
                row_number() OVER (PARTITION BY stamp ORDER BY seq) - 1
         FROM clocks ORDER BY seq {direction}"
    ))?;
    let mut rows = stmt.query(params![project, seq])?;
    while let Some(row) = rows.next()? {
        visit(Position {
            at: row.get(1)?,
            sequence: row.get(2)?,
            key: format!("record:{}", row.get_ref(0)?.as_str()?),
        })?;
    }
    Ok(Some(id))
}

fn version_entry(sources: &Sources<'_>, p: &Position) -> Result<(TimelineEntry, String)> {
    let lib = sources.library.context("Missing timeline library")?;
    let id = p
        .key
        .strip_prefix("record:")
        .context("Invalid record version")?;
    let (project, snapshot): (String, String) = lib.db.query_row(
        "SELECT project_id,snapshot FROM project_record_versions
         WHERE id=?1 AND (?2 IS NULL OR project_id=?2)",
        params![id, sources.project],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let record: ProjectRecord = serde_json::from_str(&snapshot)?;
    ensure!(
        project == record.project_id && id == record.version_id,
        "Mismatched record version"
    );
    let mut info = hit(
        p.key.clone(),
        Some(&project),
        &label(record.kind)?,
        &record.title,
        "record_version",
        &format!(
            "{} · {} · {}",
            label(record.status)?,
            label(record.capture)?,
            record.created_at
        ),
    );
    // Record titles are already bounded to 200 bytes. Literal matches
    // must include the final bytes, not just the generic 160-byte preview.
    info.title = clip(&record.title, 200);
    info.version_id = Some(id.to_owned());
    info.timestamp_ms = Some(p.at);
    Ok((
        TimelineEntry {
            hit: info,
            project_title: String::new(),
            time_basis: TimeBasis::Recorded,
            observed_at_ms: None,
            occurred_on: record.occurred_on.clone(),
            device_id: None,
            session_id: None,
            actor: Some(clip(&record.actor, 160)),
            source_sequence: (p.sequence > 0).then_some(p.sequence),
            turn_id: None,
            observation: None,
        },
        record_text(record),
    ))
}

fn project_title(sources: &Sources<'_>, id: &str) -> Result<String> {
    if let Some(lib) = sources.library
        && lib.schema_version()? >= 6
        && let Some(title) = lib
            .db
            .query_row("SELECT title FROM projects WHERE id=?1", [id], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
    {
        return Ok(clip(&title, 160));
    }
    if let Some(j) = sources.journal
        && let Some(title) = j.cached_project_title(id)?
    {
        return Ok(clip(&title, 160));
    }
    Ok(id.to_owned())
}
