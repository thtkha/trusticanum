//! Only directly measured, byte-identical argv for the same device, session
//! and actor may be paired. CWD, environment and causation are unknown.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{Coverage, Fetch, PAGE};
use crate::journal::{Event, Kind, Source};
use crate::library::digest;
use crate::recall::{Request, Response, TimeBasis, TimelineEntry, TimelineSource, clip, lookup};

#[cfg(test)]
mod tests;

#[derive(Debug, Serialize, Deserialize)]
pub struct Exchange {
    pub source: String,
    pub prompt: Message,
    pub reply: Option<Message>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Message {
    pub key: String,
    pub timestamp_ms: i64,
    pub time_basis: TimeBasis,
    pub excerpt: String,
}

impl Message {
    fn from_entry(event: &TimelineEntry) -> Result<Self> {
        Ok(Self {
            key: event.hit.key.clone(),
            timestamp_ms: event.hit.timestamp_ms.context("Missing message time")?,
            time_basis: event.time_basis,
            excerpt: clip(&event.hit.excerpt, 260),
        })
    }
}

/// Never attach a reply from an adjacent turn just because it came next.
/// A pre-0.10 receiver can still supply an explicit same-turn relationship.
fn exchange(
    fetch: &mut Fetch<'_>,
    project: &str,
    events: &[TimelineEntry],
) -> Result<Option<Exchange>> {
    let Some(prompt) = events.iter().find(|e| e.hit.kind == "prompt") else {
        return Ok(None);
    };
    // Live hooks can share a millisecond and lack a sequence number. Key
    // order breaks the display tie but says nothing about conversational order.
    let candidate = |e: &TimelineEntry| {
        e.hit.kind == "reply"
            && e.hit.source == prompt.hit.source
            && e.device_id == prompt.device_id
            && e.session_id == prompt.session_id
            && e.hit.timestamp_ms >= prompt.hit.timestamp_ms
    };
    let mut same_turn = BTreeSet::new();
    if prompt.turn_id.is_none() && events.iter().any(candidate) {
        let Response::Evidence { related, .. } = fetch(&Request::Read {
            project: Some(project.to_owned()),
            key: prompt.hit.key.clone(),
            offset: 0,
        })?
        else {
            bail!("Expected a prompt citation")
        };
        same_turn.extend(
            related
                .into_iter()
                .filter(|l| l.relation == "same turn")
                .map(|l| l.key),
        );
    }
    let reply = events.iter().find(|e| {
        candidate(e)
            && match &prompt.turn_id {
                Some(id) => e.turn_id.as_ref() == Some(id),
                None => same_turn.contains(&e.hit.key),
            }
    });
    Ok(Some(Exchange {
        source: prompt.hit.source.clone(),
        prompt: Message::from_entry(prompt)?,
        reply: reply.map(Message::from_entry).transpose()?,
    }))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub key: String,
    pub title: String,
    pub kind: String,
    pub source: String,
    pub timestamp_ms: i64,
    pub time_basis: TimeBasis,
    pub outcome: String,
    pub failed: bool,
    pub later: Option<Later>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Later {
    pub key: String,
    pub timestamp_ms: i64,
    pub time_basis: TimeBasis,
    pub outcome: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Exit(i32),
    Signal(i32),
    LaunchError,
    ReportedError,
    Interrupted,
}

/// Optional timeline metadata. Never expose a digest of a masked command,
/// or assert a shell outcome for a transcript or a tool-reported failure.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Observation {
    result: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    argv_sha256: Option<String>,
    lookup: bool,
}

impl Observation {
    pub(crate) fn matches(&self, hit: &crate::recall::Hit) -> bool {
        let command = matches!(hit.source.as_str(), "run" | "record");
        let valid = match self.result {
            Outcome::Exit(_) | Outcome::LaunchError => command && hit.kind == "command",
            Outcome::Signal(n) => command && hit.kind == "command" && (1..=127).contains(&n),
            Outcome::ReportedError => !command && matches!(hit.kind.as_str(), "tool" | "command"),
            Outcome::Interrupted => !command && hit.kind == "interruption",
        };
        valid
            && (!self.lookup || matches!(self.result, Outcome::Exit(0)))
            && self
                .argv_sha256
                .as_deref()
                .is_none_or(|hash| hit.source == "run" && super::valid_id(hash, 64))
    }

    pub(crate) fn from_event(event: &Event) -> Result<Option<Self>> {
        let e = &event.evidence;
        let result = if let Some(code) = e.exit_code {
            Outcome::Exit(code)
        } else if let Some(signal) = e.signal {
            Outcome::Signal(signal)
        } else if e.spawn_error.is_some() {
            Outcome::LaunchError
        } else if e.tool_reported_error {
            Outcome::ReportedError
        } else if event.header.kind == Kind::Interruption {
            Outcome::Interrupted
        } else {
            return Ok(None);
        };
        let argv_sha256 = if event.header.source == Source::Run && !e.redacted && !e.argv.is_empty()
        {
            Some(digest(&serde_json::to_vec(&e.argv)?))
        } else {
            None
        };
        Ok(Some(Self {
            result,
            argv_sha256,
            lookup: lookup::is_lookup(e),
        }))
    }

    /// Older receivers expose a fixed outcome label and a JSON argv prefix.
    /// Never inspect stdout, a transcript or an assistant assertion for an
    /// exit code. Ignore clipped arrays and masked IDs for comparisons.
    fn legacy(entry: &TimelineEntry) -> Option<Self> {
        let h = &entry.hit;
        let session = entry.session_id.as_deref()?;
        let label = h
            .location
            .strip_suffix(&format!(" · session {session}"))
            .unwrap_or("");
        let source = h.source.as_str();
        let mut argv_sha256 = None;
        let mut lookup = false;
        let result = if h.kind == "command" && matches!(source, "run" | "record") {
            let code = label.split(" · ").next()?;
            if let Some(exit) = code.strip_prefix("exit ") {
                let value: i32 = exit.parse().ok()?;
                if label == code
                    && let Some((args, complete)) = argv_excerpt(h)
                {
                    lookup = value == 0 && lookup::is_lookup_argv(&args);
                    if complete && source == "run" {
                        argv_sha256 = Some(digest(&serde_json::to_vec(&args).ok()?));
                    }
                }
                Outcome::Exit(value)
            } else if let Some(number) = code.strip_prefix("signal ") {
                Outcome::Signal(number.parse().ok()?)
            } else if code.starts_with("launch error: ") {
                Outcome::LaunchError
            } else {
                return None;
            }
        } else if h.kind == "interruption" {
            Outcome::Interrupted
        } else if matches!(h.kind.as_str(), "tool" | "command")
            && label.split(" · ").next()? == "tool reported an error"
        {
            Outcome::ReportedError
        } else {
            return None;
        };
        Some(Self {
            result,
            argv_sha256,
            lookup,
        })
    }

    fn label(&self, source: &str) -> String {
        let detail = match self.result {
            Outcome::Exit(n) => format!("exit {n}"),
            Outcome::Signal(n) => format!("signal {n}"),
            Outcome::LaunchError => "launch failed".to_owned(),
            Outcome::ReportedError => "tool reported an error".to_owned(),
            Outcome::Interrupted => "interruption".to_owned(),
        };
        if source == "record" {
            format!("reported {detail}")
        } else {
            detail
        }
    }
}

// A 0.9 timeline can clip very long argv. Complete leading arguments still
// identify a direct lookup, but are never enough to link two attempts.
fn argv_excerpt(hit: &crate::recall::Hit) -> Option<(Vec<String>, bool)> {
    let first = hit.excerpt.lines().next()?.strip_prefix("argv: ")?;
    if clip(first, 160) != hit.title {
        return None;
    }
    let complete = !first.ends_with('…');
    let array = if complete {
        first.to_owned()
    } else {
        let (prefix, _) = first.rsplit_once(",\"")?;
        format!("{prefix}]")
    };
    let args: Vec<String> = serde_json::from_str(&array).ok()?;
    (!args.is_empty() && serde_json::to_string(&args).ok()? == array).then_some((args, complete))
}

pub(super) fn recent(
    fetch: &mut Fetch<'_>,
    project: &str,
    latest_event_ms: Option<i64>,
    coverage: &mut Coverage,
) -> Result<(Vec<Attempt>, Option<Exchange>)> {
    let mut events = Vec::new();
    let mut seen = BTreeSet::new();
    // Reserve a window per source. Revisions never consume an event slot;
    // a noisy terminal cannot crowd out both assistant histories or vice versa.
    for source in [
        TimelineSource::Commands,
        TimelineSource::Codex,
        TimelineSource::Claude,
    ] {
        if events.len() == coverage.events_available {
            break;
        }
        let Response::Timeline { items, next_cursor } = fetch(&Request::Timeline {
            project: Some(project.to_owned()),
            source: Some(source),
            device_id: None,
            session_id: None,
            query: None,
            since_ms: None,
            until_ms: latest_event_ms.and_then(|t| t.checked_add(1)),
            oldest_first: false,
            limit: 50,
            cursor: None,
        })?
        else {
            bail!("Expected the project timeline")
        };
        for entry in items {
            ensure!(
                seen.insert(entry.hit.key.clone()),
                "Duplicate timeline occurrence; refresh the brief"
            );
            events.push(entry);
        }
        coverage.activity_limited |= next_cursor.is_some();
    }
    events.sort_by(|a, b| {
        b.hit
            .timestamp_ms
            .cmp(&a.hit.timestamp_ms)
            .then_with(|| {
                b.source_sequence
                    .unwrap_or(0)
                    .cmp(&a.source_sequence.unwrap_or(0))
            })
            .then_with(|| b.hit.key.cmp(&a.hit.key))
    });
    coverage.events_checked = events.len();
    coverage.activity_limited |= coverage.events_checked != coverage.events_available;
    let turn = exchange(fetch, project, &events)?;
    Ok((select(events, coverage)?, turn))
}

fn select(events: Vec<TimelineEntry>, coverage: &mut Coverage) -> Result<Vec<Attempt>> {
    // Timeline order is newest first. Include the nearest strictly later
    // occurrence, even if it failed too, rather than fishing for a success.
    let mut subsequent = BTreeMap::<_, Later>::new();
    let mut rows = Vec::new();
    for mut e in events {
        let Some(observation) = e.observation.take().or_else(|| Observation::legacy(&e)) else {
            continue;
        };
        let h = e.hit;
        let failed = !matches!(observation.result, Outcome::Exit(0));
        let outcome = observation.label(&h.source);
        let timestamp_ms = h.timestamp_ms.context("Missing attempt time")?;
        let mut later = None;
        if h.source == "run"
            && h.kind == "command"
            && let Some(hash) = observation.argv_sha256
            && super::valid_id(&hash, 64)
        {
            let group = (e.device_id, e.session_id, e.actor, hash);
            let next = Later {
                key: h.key.clone(),
                timestamp_ms,
                time_basis: e.time_basis,
                outcome: outcome.clone(),
            };
            let candidate = subsequent.insert(group, next);
            if failed {
                later = candidate.filter(|c| c.timestamp_ms > timestamp_ms);
            }
        }
        if observation.lookup && !failed {
            coverage.skipped_lookups += 1;
            continue;
        }
        let title = if h.kind == "command"
            && let Some((args, complete)) = argv_excerpt(&h)
        {
            let mut line = args.join(" ");
            if !complete {
                line.push_str(" …");
            }
            clip(&line, 200)
        } else {
            h.title
        };
        rows.push(Attempt {
            key: h.key,
            title,
            kind: h.kind,
            source: h.source,
            timestamp_ms,
            time_basis: e.time_basis,
            outcome,
            failed,
            later,
        });
    }
    rows.sort_by_key(|row| !row.failed);
    // Hide a success only if its citation will actually appear on this page.
    let linked: BTreeSet<_> = rows
        .iter()
        .filter(|row| row.failed)
        .take(PAGE - 1)
        .filter_map(|row| row.later.as_ref().map(|later| later.key.clone()))
        .collect();
    rows.retain(|row| row.failed || !linked.contains(&row.key));
    // Reserve room for the latest independent positive observation; a
    // failure-heavy past should not hide evidence of more recent work.
    if let Some(ok) = rows.iter().position(|row| !row.failed)
        && ok >= PAGE
    {
        rows.swap(PAGE - 1, ok);
    }
    rows.truncate(PAGE);
    Ok(rows)
}
