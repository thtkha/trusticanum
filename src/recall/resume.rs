//! Project orientation is a read, not a new event or an inferred decision.
//! Compose existing reads under one library lock or one pinned publication.
//! Search rank and device clocks never select the authoritative record heads.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{Category, Fetch, ProjectSummary, Request, Response, clip, scoped_reader};
use crate::journal::handoff::read_record;
use crate::library::digest;
use crate::projects::{ProjectRecord, RecordCapture, RecordKind, RecordStatus};

mod activity;
pub(super) use activity::Observation;
pub use activity::{Attempt, Exchange, Later, Message};

const PAGE: usize = 4;
const MAX_BYTES: usize = 16 * 1024;

/// A newer reader can select the right heads without opening every record.
/// Older publications supply the same fields via their exact record citation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Selection {
    status: RecordStatus,
    supersedes: Option<String>,
    has_open_work: bool,
}

impl From<&ProjectRecord> for Selection {
    fn from(record: &ProjectRecord) -> Self {
        Self {
            status: record.status,
            supersedes: record.supersedes.clone(),
            has_open_work: !record.open_work.is_empty(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Brief {
    pub project_id: String,
    pub project_title: String,
    pub remote: bool,
    pub decisions: Vec<Card>,
    pub updates: Vec<Card>,
    pub exchange: Option<Exchange>,
    pub attempts: Vec<Attempt>,
    pub coverage: Coverage,
    pub offset: usize,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Coverage {
    pub accepted_decisions: usize,
    pub other_current: usize,
    pub superseded: usize,
    pub versions_checked: usize,
    pub events_checked: usize,
    pub events_available: usize,
    pub activity_limited: bool,
    pub skipped_lookups: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Card {
    pub key: String,
    pub kind: RecordKind,
    pub status: RecordStatus,
    pub capture: RecordCapture,
    pub actor: String,
    pub created_at: String,
    pub occurred_on: Option<String>,
    pub title: String,
    pub summary: String,
    pub rationale: String,
    pub open_work: Vec<String>,
    pub verification: Vec<String>,
    pub earlier_key: Option<String>,
    pub replaces_key: Option<String>,
    pub clipped: bool,
}

struct Head {
    id: String,
    key: String,
    hash: String,
    kind: RecordKind,
    selection: Selection,
    retired: Option<bool>,
    earlier: Option<String>,
    legacy: Option<ProjectRecord>,
}

struct Inventory {
    heads: Vec<Head>,
    versions: Vec<(String, super::RecordStamp)>,
}

fn read_checked(
    fetch: &mut Fetch<'_>,
    project: &str,
    id: &str,
    key: &str,
    hash: &str,
    kind: RecordKind,
    expected_latest: Option<&str>,
) -> Result<ProjectRecord> {
    let (record, latest) = read_record(fetch, project, key)?;
    ensure!(
        record.project_id == project
            && record.id == id
            && record.kind == kind
            && latest.as_deref() == expected_latest
            && digest(&serde_json::to_vec(&record)?) == hash,
        "Record version changed; refresh the brief"
    );
    Ok(record)
}

fn short(text: &str, limit: usize, clipped: &mut bool) -> String {
    *clipped |= text.len() > limit;
    clip(text, limit)
}

impl Head {
    fn card(
        &mut self,
        project: &str,
        keys: &BTreeMap<String, String>,
        fetch: &mut Fetch<'_>,
    ) -> Result<Card> {
        let r = match self.legacy.take() {
            Some(r) => r,
            None => read_checked(
                fetch, project, &self.id, &self.key, &self.hash, self.kind, None,
            )?,
        };
        ensure!(
            Selection::from(&r) == self.selection,
            "Record metadata changed; refresh the brief"
        );
        let mut clipped = r.open_work.len() > 2 || r.verification.len() > 1;
        Ok(Card {
            key: self.key.clone(),
            kind: r.kind,
            status: r.status,
            capture: r.capture,
            actor: r.actor,
            created_at: r.created_at,
            occurred_on: r.occurred_on,
            title: r.title,
            summary: short(&r.summary, 340, &mut clipped),
            rationale: short(&r.rationale, 180, &mut clipped),
            open_work: r
                .open_work
                .iter()
                .take(2)
                .map(|w| short(w, 180, &mut clipped))
                .collect(),
            verification: r
                .verification
                .iter()
                .take(1)
                .map(|v| short(v, 130, &mut clipped))
                .collect(),
            earlier_key: self.earlier.clone(),
            replaces_key: r.supersedes.as_ref().and_then(|id| keys.get(id)).cloned(),
            clipped,
        })
    }
}

/// Reduce prose first. Do not lose a citation, change a verdict, trim an
/// identifier or turn a small context window into apparent full coverage.
impl Brief {
    fn bounded(mut self) -> Result<Response> {
        for limit in [160, 96, 48, 24, 12] {
            if serde_json::to_vec(&self)?.len() + 64 <= MAX_BYTES {
                break;
            }
            if let Some(turn) = &mut self.exchange {
                for message in std::iter::once(&mut turn.prompt).chain(turn.reply.as_mut()) {
                    message.excerpt = clip(&message.excerpt, limit);
                }
            }
            for attempt in &mut self.attempts {
                attempt.title = clip(&attempt.title, limit);
            }
            for card in self.updates.iter_mut().chain(&mut self.decisions) {
                for s in [
                    &mut card.rationale,
                    &mut card.summary,
                    &mut card.title,
                    &mut card.actor,
                ]
                .into_iter()
                .chain(&mut card.verification)
                .chain(&mut card.open_work)
                {
                    if s.len() > limit {
                        *s = clip(s, limit);
                        card.clipped = true;
                    }
                }
            }
        }
        let result = Response::Resume {
            brief: Box::new(self),
        };
        ensure!(
            serde_json::to_vec(&result)?.len() <= MAX_BYTES,
            "Brief exceeds its byte budget; browse the project's evidence"
        );
        Ok(result)
    }
}

fn valid_id(id: &str, bytes: usize) -> bool {
    id.len() == bytes && id.bytes().all(|c| c.is_ascii_hexdigit())
}

fn cursor_parts(value: &str) -> Option<(usize, &str)> {
    let (at, seal) = value.strip_prefix("r1.")?.split_once('.')?;
    let offset = at.parse::<usize>().ok()?;
    (valid_id(seal, 64) && offset > 0 && offset.is_multiple_of(PAGE) && at == offset.to_string())
        .then_some((offset, seal))
}

pub(super) fn validate_cursor(value: Option<&str>) -> Result<()> {
    ensure!(
        value.is_none_or(|v| v.len() <= 96 && cursor_parts(v).is_some()),
        "Invalid resume cursor; refresh the brief"
    );
    Ok(())
}

fn inventory(fetch: &mut Fetch<'_>, project: &str, summary: &ProjectSummary) -> Result<Inventory> {
    let mut keys = BTreeSet::new();
    let mut versions = Vec::new();
    let mut heads: Vec<Head> = Vec::new();
    let mut positions = BTreeMap::<String, usize>::new();
    let mut offset = 0;
    loop {
        let Response::Browse { items, next_offset } = fetch(&Request::Browse {
            project: project.to_owned(),
            category: Some(Category::Records),
            offset,
        })?
        else {
            bail!("Expected the record inventory")
        };
        for hit in items {
            let stamp = hit
                .record_stamp
                .context("Resume requires inventory stamps from a 0.9.2 or newer workspace")?;
            ensure!(
                hit.key.starts_with("record:")
                    && hit.version_id.as_deref() == hit.key.strip_prefix("record:")
                    && keys.insert(hit.key.clone())
                    && valid_id(&stamp.record_id, 32)
                    && valid_id(&stamp.sha256, 64),
                "Invalid or duplicate record in the project inventory"
            );
            if stamp.current {
                ensure!(
                    positions
                        .insert(stamp.record_id.clone(), heads.len())
                        .is_none(),
                    "Ambiguous record head"
                );
                let kind = match hit.kind.as_str() {
                    "decision" => RecordKind::Decision,
                    "iteration" => RecordKind::Iteration,
                    _ => bail!("Unexpected project record kind"),
                };
                let (selection, legacy) = if let Some(fields) = &stamp.selection {
                    (fields.clone(), None)
                } else {
                    let r = read_checked(
                        fetch,
                        project,
                        &stamp.record_id,
                        &hit.key,
                        &stamp.sha256,
                        kind,
                        None,
                    )?;
                    (Selection::from(&r), Some(r))
                };
                heads.push(Head {
                    id: stamp.record_id.clone(),
                    key: hit.key.clone(),
                    hash: stamp.sha256.clone(),
                    kind,
                    selection,
                    retired: stamp.retired,
                    earlier: None,
                    legacy,
                });
            } else if let Some(pos) = positions.get(&stamp.record_id) {
                // Pages are in decreasing save sequence. A backfilled version
                // arriving after the current head isn't its prior revision.
                heads[*pos].earlier.get_or_insert_with(|| hit.key.clone());
            }
            versions.push((hit.key, stamp));
        }
        let Some(next) = next_offset else { break };
        offset = next;
    }
    ensure!(
        heads.len() == summary.records
            && versions
                .iter()
                .all(|(_, v)| positions.contains_key(&v.record_id)),
        "Incomplete project inventory; refresh the brief"
    );
    Ok(Inventory { heads, versions })
}

fn retired_decisions(
    fetch: &mut Fetch<'_>,
    project: &str,
    heads: &[Head],
    versions: &[(String, super::RecordStamp)],
) -> Result<BTreeSet<String>> {
    let decisions: BTreeMap<_, _> = heads
        .iter()
        .filter(|h| h.kind == RecordKind::Decision)
        .map(|h| (h.id.as_str(), h))
        .collect();
    let mut retired = BTreeSet::new();
    for head in heads {
        if head.kind == RecordKind::Decision && head.retired == Some(true) {
            retired.insert(head.id.clone());
        }
        ensure!(
            head.selection.supersedes.as_deref().is_none_or(|old| {
                head.kind == RecordKind::Decision && old != head.id && decisions.contains_key(old)
            }),
            "Invalid replacement link"
        );
    }
    if decisions.values().all(|head| head.retired.is_some()) {
        return Ok(retired);
    }
    // Older servers omit retirement metadata. Read their exact, scoped
    // saved decision editions under the existing citation budget. Refuse an
    // incomplete brief rather than revive a policy based on heads alone.
    for (key, stamp) in versions {
        let Some(head) = decisions.get(stamp.record_id.as_str()) else {
            continue;
        };
        let facts = if stamp.current {
            head.selection.clone()
        } else {
            Selection::from(&read_checked(
                fetch,
                project,
                &head.id,
                key,
                &stamp.sha256,
                head.kind,
                Some(&head.key),
            )?)
        };
        match facts.status {
            RecordStatus::Accepted => {
                if let Some(old) = facts.supersedes {
                    ensure!(
                        old != head.id && decisions.contains_key(old.as_str()),
                        "Invalid replacement link"
                    );
                    retired.insert(old);
                }
            }
            RecordStatus::Superseded => {
                retired.insert(head.id.clone());
            }
            RecordStatus::Proposed => {}
        }
    }
    Ok(retired)
}

pub(crate) fn build(
    project: &str,
    cursor: Option<&str>,
    source: &str,
    fetch: &mut Fetch<'_>,
) -> Result<Response> {
    let mut checked = scoped_reader(project, fetch);
    let Response::Projects { mut projects, .. } = checked(&Request::Projects {
        project: Some(project.to_owned()),
        offset: 0,
    })?
    else {
        bail!("Expected a project catalog")
    };
    ensure!(
        projects.len() == 1,
        "Project not found in this source; choose a project from its catalog"
    );
    let summary = projects.pop().unwrap();
    let Inventory { heads, versions } = inventory(&mut checked, project, &summary)?;
    let scope = digest(&serde_json::to_vec(&(source, project, &versions))?);
    let bookmark = |at: usize| format!("r1.{at}.{}", digest(format!("{scope}:{at}").as_bytes()));
    let offset = if let Some(token) = cursor {
        let (at, _) = cursor_parts(token).context("Invalid resume cursor")?;
        ensure!(
            token == bookmark(at) && at < heads.len(),
            "Project records changed or wrong scope; refresh the brief"
        );
        at
    } else {
        0
    };

    let keys: BTreeMap<_, _> = heads
        .iter()
        .map(|h| (h.id.clone(), h.key.clone()))
        .collect();
    let retired = retired_decisions(&mut checked, project, &heads, &versions)?;
    let mut coverage = Coverage {
        versions_checked: versions.len(),
        events_available: summary.events,
        ..Coverage::default()
    };
    let (mut current, mut other): (Vec<_>, Vec<_>) = heads
        .into_iter()
        .filter(|h| {
            let keep = h.selection.status != RecordStatus::Superseded && !retired.contains(&h.id);
            coverage.superseded += usize::from(!keep);
            keep
        })
        .partition(|h| {
            h.kind == RecordKind::Decision && h.selection.status == RecordStatus::Accepted
        });
    // Keep recorded follow-ups visible even across many later iterations.
    other.sort_by_key(|h| !h.selection.has_open_work);
    coverage.accepted_decisions = current.len();
    coverage.other_current = other.len();
    let mut cards = |lane: &mut Vec<Head>| -> Result<Vec<Card>> {
        lane.iter_mut()
            .skip(offset)
            .take(PAGE)
            .map(|h| h.card(project, &keys, &mut checked))
            .collect()
    };
    let decisions = cards(&mut current)?;
    let updates = cards(&mut other)?;
    let next = offset + PAGE;
    let next_cursor = (next < current.len().max(other.len())).then(|| bookmark(next));
    let (attempts, exchange) = if offset == 0 {
        activity::recent(
            &mut checked,
            project,
            summary.latest_event_ms,
            &mut coverage,
        )?
    } else {
        coverage.activity_limited = summary.events > 0;
        (Vec::new(), None)
    };
    Brief {
        project_id: project.to_owned(),
        project_title: summary.title,
        remote: source != "local",
        decisions,
        updates,
        exchange,
        attempts,
        coverage,
        offset,
        next_cursor,
    }
    .bounded()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{projects::RecordInput, workspace::Workspace};

    #[test]
    fn older_receivers_without_retirement_stamps_use_exact_editions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let workspace = Workspace::init(tmp.path())?;
        let project = workspace.create_project("Release policy", "")?;
        let save = |title: &str, status, replaces, revision: Option<&ProjectRecord>| {
            workspace.record_project(
                &project.id,
                RecordKind::Decision,
                RecordInput {
                    title: title.into(),
                    summary: "Review policy".into(),
                    rationale: "Require independent verification".into(),
                    status,
                    supersedes: replaces,
                    record_id: revision.map(|r| r.id.clone()),
                    expected_version_id: revision.map(|r| r.version_id.clone()),
                    ..Default::default()
                },
                "Release owner",
            )
        };
        let a = save("Ask one reviewer", RecordStatus::Accepted, None, None)?;
        let b = save(
            "Ask two reviewers",
            RecordStatus::Accepted,
            Some(a.id),
            None,
        )?;
        save(
            "Discuss two reviewers again",
            RecordStatus::Proposed,
            None,
            Some(&b),
        )?;

        for omit_selection in [false, true] {
            let mut read_approval = false;
            let mut legacy = |req: &Request| {
                let mut reply =
                    super::super::execute_local(None, Some(workspace.root()), req, false)?;
                if let Response::Browse { items, .. } = &mut reply {
                    for stamp in items.iter_mut().filter_map(|hit| hit.record_stamp.as_mut()) {
                        stamp.retired = None;
                        if omit_selection {
                            stamp.selection = None;
                        }
                    }
                }
                if let Request::Read { key, .. } = req {
                    read_approval |= key.strip_prefix("record:") == Some(&b.version_id);
                }
                Ok(reply)
            };
            let Response::Resume { brief } =
                build(&project.id, None, "published-fixture", &mut legacy)?
            else {
                bail!("Expected Resume");
            };
            assert!(read_approval);
            assert!(brief.decisions.is_empty());
            assert_eq!(brief.coverage.superseded, 1);
        }
        Ok(())
    }
}
