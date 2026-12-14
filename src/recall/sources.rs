use std::collections::BTreeMap;
use std::fmt::Write;

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use super::{Category, Hit, Link, ProjectSummary, Response, clip, valid_key};
use crate::journal::{Event, Journal};
use crate::library::{Library, digest};
use crate::projects::{self, ProjectRecord, RecordKind};

pub(super) struct Sources<'a> {
    pub journal: Option<&'a Journal>,
    pub library: Option<&'a Library>,
    pub project: Option<&'a str>,
    pub published: bool,
}

pub(super) struct Item {
    pub hit: Hit,
    pub body: String,
    // A verified, complete evidence hash, never a clipped search passage.
    pub event_hash: Option<String>,
    pub lookup: bool,
    related: Vec<Link>,
}

pub(super) fn label(value: impl Serialize) -> Result<String> {
    Ok(serde_json::to_value(value)?
        .as_str()
        .context("Expected an evidence label")?
        .to_owned())
}

pub(super) fn hit(
    key: String,
    project: Option<&str>,
    kind: &str,
    title: &str,
    source: &str,
    location: &str,
) -> Hit {
    Hit {
        key,
        project_id: project.map(str::to_owned),
        kind: kind.to_owned(),
        title: clip(title, 160),
        source: clip(source, 128),
        location: clip(location, 240),
        timestamp_ms: None,
        excerpt: String::new(),
        occurrences: 1,
        document_id: None,
        page: None,
        line_start: None,
        version_id: None,
        matched_by: None,
        record_stamp: None,
    }
}

pub(super) fn event_item(event: Event, read: bool, journal: &Journal) -> Result<Item> {
    let Event {
        header: h,
        evidence: e,
    } = event;
    let lookup = super::lookup::is_lookup(&e);
    let kind = label(h.kind)?;
    let source = label(h.source)?;
    let mut outcome = Vec::new();
    if let Some(code) = e.exit_code {
        outcome.push(format!("exit {code}"));
    }
    if let Some(sig) = e.signal {
        outcome.push(format!("signal {sig}"));
    }
    if let Some(err) = &e.spawn_error {
        outcome.push(format!("launch error: {err}"));
    }
    if e.tool_reported_error {
        outcome.push("tool reported an error".into());
    }
    if e.redacted {
        outcome.push("redacted".into());
    }
    if h.source.is_transcript() {
        outcome.push("imported".into());
    }
    outcome.push(format!("session {}", h.session_id));
    let command = if e.argv.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&e.argv)?)
    };
    let title = command
        .as_deref()
        .or(e.tool.as_deref())
        .or_else(|| {
            e.text
                .as_deref()?
                .lines()
                .find(|line| !line.trim().is_empty())
        })
        .unwrap_or(&kind);
    let mut hit = hit(
        format!("event:{}", h.event_id),
        Some(&h.project_id),
        &kind,
        title,
        &source,
        &outcome.join(" · "),
    );
    hit.timestamp_ms = Some(h.occurred_at_ms.unwrap_or(h.observed_at_ms));
    let mut body = String::new();
    let mut related = Vec::new();
    if read {
        // Keep the text of each retained stream intact. The original source
        // explicitly distinguishes combined hook output from measured stderr.
        writeln!(
            body,
            "Source: {source} · {kind}\nDevice: {}\nSession: {}\nObserved (Unix ms): {}",
            h.device_id, h.session_id, h.observed_at_ms
        )?;
        if let Some(at) = h.occurred_at_ms {
            writeln!(body, "Occurred (Unix ms): {at}")?;
        }
        if let Some(turn) = &h.turn_id {
            writeln!(body, "Turn: {turn}")?;
        }
        if let Some(actor) = &h.actor {
            writeln!(body, "Actor: {actor}")?;
        }
        if let Some(tool) = &e.tool {
            writeln!(body, "Tool: {tool}")?;
        }
        writeln!(body, "{}\n", outcome.join(" · "))?;
        for other in journal.neighbours(&h)? {
            let relation = if h.turn_id.is_some() && other.turn_id == h.turn_id {
                "same turn"
            } else {
                "same session"
            };
            related.push(Link {
                key: format!("event:{}", other.event_id),
                relation: relation.into(),
                title: format!(
                    "{} · {} · {}",
                    label(other.source)?,
                    label(other.kind)?,
                    other.occurred_at_ms.unwrap_or(other.observed_at_ms)
                ),
            });
        }
    }
    if let Some(argv) = command {
        writeln!(body, "argv: {argv}")?;
    }
    if let Some(text) = &e.text {
        if read {
            writeln!(body, "{} ({})", kind, label(e.text_state)?)?;
        }
        writeln!(body, "{text}")?;
    }
    for (name, state, stream) in [
        (
            if e.combined_output {
                "combined output"
            } else {
                "stdout"
            },
            e.stdout_state,
            e.stdout,
        ),
        ("stderr", e.stderr_state, e.stderr),
    ] {
        if read {
            writeln!(body, "\n{name} ({})", label(state)?)?;
        }
        if !stream.is_empty() {
            writeln!(body, "{stream}")?;
        }
    }
    Ok(Item {
        hit,
        body,
        related,
        event_hash: None,
        lookup,
    })
}

pub(super) fn record_text(record: ProjectRecord) -> String {
    [
        record.summary,
        record.rationale,
        record.alternatives.join("\n"),
        record.verification.join("\n"),
        record.references.join("\n"),
        record.open_work.join("\n"),
        record.revision.unwrap_or_default(),
    ]
    .join("\n")
}

impl Sources<'_> {
    pub fn projects(&self, offset: usize) -> Result<Response> {
        let mut catalog = BTreeMap::new();
        if let Some(j) = self.journal {
            for entry in j.recall_catalog(self.project)? {
                catalog.insert(entry.id.clone(), entry);
            }
        }
        if let Some(lib) = self.library
            && lib.schema_version()? >= 6
        {
            let mut query = lib.db.prepare("SELECT id,title,(SELECT count(*) FROM project_records r WHERE r.project_id=p.id) FROM projects p WHERE ?1 IS NULL OR id=?1")?;
            let mut rows = query.query([self.project])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let item = catalog.entry(id.clone()).or_insert_with(|| ProjectSummary {
                    id,
                    ..Default::default()
                });
                item.title = clip(row.get_ref(1)?.as_str()?, 200);
                item.records = row.get::<_, u32>(2)? as usize;
                item.documents = projects::project_document_ids(lib, &item.id)?.len();
            }
        }
        let mut projects: Vec<_> = catalog.into_values().collect();
        projects.sort_by_cached_key(|p| p.title.to_lowercase());
        ensure!(
            offset <= projects.len(),
            "Project offset outside this catalog"
        );
        let end = (offset + 40).min(projects.len());
        let next_offset = (end < projects.len()).then_some(end);
        Ok(Response::Projects {
            projects: projects.drain(offset..end).collect(),
            next_offset,
        })
    }

    /// Enforce ownership before ranking, not after truncating a global result
    /// list. Journal-only projects may have no corresponding library row.
    pub fn visit(
        &self,
        category: Option<Category>,
        key: Option<&str>,
        mut visit: impl FnMut(Item) -> Result<()>,
    ) -> Result<()> {
        let wants = |kind, prefix: &str| {
            category.is_none_or(|c| c == kind) && key.is_none_or(|k| k.starts_with(prefix))
        };
        let id = key.and_then(|k| k.split_once(':').map(|(_, id)| id));
        if wants(Category::Activity, "event:")
            && let Some(journal) = self.journal
        {
            if let Some(id) = id {
                if let Some(event) = journal.find_event(self.project, id)? {
                    visit(event_item(event, true, journal)?)?;
                }
            } else {
                journal.visit_recall(self.project, |event, hash| {
                    let mut item = event_item(event, false, journal)?;
                    item.event_hash = Some(hash.to_owned());
                    visit(item)
                })?;
            }
        }
        let Some(lib) = self.library else {
            return Ok(());
        };
        let version = lib.schema_version()?;
        if let Some(project) = self.project
            && (version < 6
                || !lib.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)",
                    [project],
                    |r| r.get::<_, bool>(0),
                )?)
        {
            return Ok(());
        }
        if version >= 6 && wants(Category::Records, "record:") {
            self.records(lib, id, None, &mut visit)?;
        }
        if version >= 7 && wants(Category::Git, "git:") {
            self.git(lib, id, &mut visit)?;
        }
        if wants(Category::Documents, "section:") {
            self.documents(lib, id, &mut visit)?;
        }
        Ok(())
    }

    /// Old decisions cite a stable record ID. A versioned citation, on the
    /// other hand, must keep pointing to that exact snapshot, not today's.
    fn reference(&self, lib: &Library, project: &str, reference: &str) -> Result<Option<Link>> {
        let key = reference
            .strip_prefix("knowledge://git/")
            .map_or_else(|| reference.to_owned(), |id| format!("git:{id}"));
        let stable = key.len() == 32 && key.bytes().all(|c| c.is_ascii_hexdigit());
        if !stable && !valid_key(&key) {
            return Ok(None);
        }
        if let Some((document, version, _)) = super::originals::parse_key(&key) {
            // This is a pointer from the record, not proof of retained bytes.
            // Resolve the title in this project's current publication only.
            // An explicit open checks the historical scope and the archive.
            if !self.published {
                return Ok(None);
            }
            return Ok(lib
                .db
                .query_row(
                    "SELECT d.title FROM project_documents p JOIN documents d ON d.id=p.document_id
                 JOIN versions v ON v.document_id=d.id
                 WHERE p.project_id=?1 AND d.id=?2 AND v.id=?3 AND v.content_hash IS NOT NULL",
                    params![project, document, version],
                    |row| {
                        Ok(Link {
                            key: key.clone(),
                            relation: "check cited original".into(),
                            title: format!(
                                "{} · version {}",
                                clip(row.get_ref(0)?.as_str()?, 128),
                                &version[..12]
                            ),
                        })
                    },
                )
                .optional()?);
        }
        if stable || key.starts_with("record:") {
            return Ok(lib.db.query_row(
                "SELECT v.id,json_extract(v.snapshot,'$.title') FROM project_record_versions v
                  JOIN project_records r ON v.record_id=r.id AND v.project_id=r.project_id
                  WHERE v.project_id=?1 AND ((?2 AND r.id=?3 AND r.current_version_id=v.id) OR (NOT ?2 AND v.id=?3))",
                params![project,stable,key.strip_prefix("record:").unwrap_or(&key)], |row| Ok(Link {
                    key: format!("record:{}",row.get_ref(0)?.as_str()?),
                    title: clip(row.get_ref(1)?.as_str()?,160),
                    relation: if stable { "cited record · current version" } else { "cited version" }.to_owned(),
                })
            ).optional()?);
        }
        // A stored string is not authority to fetch another project's title.
        // Leave dangling references in the original rather than resolving
        // them in the wider workspace when an agent reads with --all.
        let scoped = Sources {
            project: Some(project),
            journal: self.journal,
            library: Some(lib),
            published: self.published,
        };
        let mut link = None;
        if let Some(id) = key.strip_prefix("event:") {
            if let Some(j) = self.journal
                && let Ok(event) = j.get(Some(project), id)
            {
                let info = event_item(event, false, j)?.hit;
                let outcome = info
                    .location
                    .split("session ")
                    .next()
                    .unwrap_or("")
                    .trim_end_matches(" · ");
                link = Some(Link {
                    key,
                    title: info.title,
                    relation: if outcome.is_empty() {
                        format!("cited {}", info.kind)
                    } else {
                        format!("cited {} · {outcome}", info.kind)
                    },
                });
            }
        } else {
            scoped.visit(None, Some(&key), |item| {
                link = Some(Link {
                    key: item.hit.key,
                    title: item.hit.title,
                    relation: format!("cited {}", item.hit.kind),
                });
                Ok(())
            })?;
        }
        Ok(link)
    }

    fn records(
        &self,
        lib: &Library,
        id: Option<&str>,
        page: Option<(usize, usize)>,
        visit: &mut impl FnMut(Item) -> Result<()>,
    ) -> Result<()> {
        // Keep ordinary visits in insertion order, but page a project-only
        // inventory in SQL. Never deserialize the entire history per page.
        let selection = if page.is_some() {
            "WHERE v.project_id=?1 ORDER BY v.seq DESC LIMIT ?2 OFFSET ?3"
        } else {
            "WHERE (?1 IS NULL OR v.project_id=?1) AND (?2 IS NULL OR v.id=?2) ORDER BY v.seq"
        };
        let retired = projects::EFFECTIVELY_SUPERSEDED;
        let mut stmt=lib.db.prepare(&format!("SELECT v.snapshot, v.project_id, v.id, r.current_version_id,
            v.id=r.current_version_id AND ({retired}), v.record_id
            FROM project_record_versions v JOIN project_records r ON v.record_id=r.id AND v.project_id=r.project_id
            {selection}"))?;
        let mut rows = if let Some((limit, offset)) = page {
            stmt.query(params![
                self.project,
                i64::try_from(limit)?,
                i64::try_from(offset)?
            ])?
        } else {
            stmt.query(params![self.project, id])?
        };
        while let Some(row) = rows.next()? {
            let record: ProjectRecord = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
            ensure!(
                record.project_id == row.get_ref(1)?.as_str()?
                    && record.version_id == row.get_ref(2)?.as_str()?
                    && record.id == row.get_ref(5)?.as_str()?,
                "Mismatched record version"
            );
            let current = record.version_id == row.get_ref(3)?.as_str()?;
            let retired: bool = row.get(4)?;
            let status = if !current {
                "earlier version".to_owned()
            } else if retired {
                "superseded".to_owned()
            } else {
                label(record.status)?
            };
            let mut info = hit(
                format!("record:{}", record.version_id),
                Some(&record.project_id),
                &label(record.kind)?,
                &record.title,
                &record.actor,
                &format!(
                    "{status} · {} · {}",
                    label(record.capture)?,
                    record.occurred_on.as_ref().unwrap_or(&record.created_at)
                ),
            );
            info.version_id = Some(record.version_id.clone());
            if page.is_some() {
                info.record_stamp = Some(super::RecordStamp {
                    record_id: record.id.clone(),
                    current,
                    sha256: digest(&serde_json::to_vec(&record)?),
                    selection: current.then(|| super::resume::Selection::from(&record)),
                    retired: (current && record.kind == RecordKind::Decision).then_some(retired),
                });
            }
            let mut related = Vec::new();
            let body = if id.is_some() {
                if !current {
                    related.push(Link {
                        key: format!("record:{}", row.get_ref(3)?.as_str()?),
                        relation: "latest version".into(),
                        title: info.title.clone(),
                    });
                }
                for reference in &record.references {
                    if related.len() == 8 {
                        break;
                    }
                    if let Some(link) = self.reference(lib, &record.project_id, reference)?
                        && link.key != info.key
                        && !related.iter().any(|r| r.key == link.key)
                    {
                        related.push(link);
                    }
                }
                // Include one exact immutable retirement witness, even if a
                // later draft has changed the effective successor's status.
                if record.kind == RecordKind::Decision
                    && let Some((id, title)) = lib
                        .db
                        .query_row(
                            "SELECT v.id,json_extract(v.snapshot,'$.title')
                           FROM project_record_versions v
                           JOIN project_records r ON r.id=v.record_id
                             AND r.project_id=v.project_id AND r.kind='decision'
                           WHERE v.project_id=?1
                             AND ((v.supersedes=?2 AND v.status='accepted')
                                  OR (v.record_id=?2 AND v.status='superseded'))
                           ORDER BY v.seq LIMIT 1",
                            params![record.project_id, record.id],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?
                {
                    let key = format!("record:{id}");
                    if key != info.key && !related.iter().any(|link| link.key == key) {
                        related.push(Link {
                            key,
                            relation: "saved retirement evidence".into(),
                            title: clip(&title, 160),
                        });
                    }
                }
                // Follow the decision chain even when the replacement happened in a different session.
                let mut links = lib.db.prepare("SELECT v.id,json_extract(v.snapshot,'$.title'),v.record_id FROM project_record_versions v JOIN project_records r ON r.current_version_id=v.id WHERE v.project_id=?1 AND (v.record_id=?2 OR v.supersedes=?3) ORDER BY v.seq DESC LIMIT 4")?;
                let mut linked =
                    links.query(params![record.project_id, record.supersedes, record.id])?;
                while let Some(item) = linked.next()? {
                    let relation =
                        if Some(item.get_ref(2)?.as_str()?) == record.supersedes.as_deref() {
                            "supersedes"
                        } else {
                            "later proposal or replacement"
                        };
                    related.push(Link {
                        key: format!("record:{}", item.get_ref(0)?.as_str()?),
                        relation: relation.into(),
                        title: clip(item.get_ref(1)?.as_str()?, 160),
                    });
                }
                serde_json::to_string_pretty(&record)?
            } else {
                record_text(record)
            };
            visit(Item {
                hit: info,
                body,
                related,
                event_hash: None,
                lookup: false,
            })?;
        }
        Ok(())
    }

    fn git(
        &self,
        lib: &Library,
        id: Option<&str>,
        visit: &mut impl FnMut(Item) -> Result<()>,
    ) -> Result<()> {
        let excerpts:bool = lib.db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='portable_git_excerpts')", [],|row|row.get(0))?;
        let excerpt = if excerpts {
            "(SELECT excerpt FROM portable_git_excerpts x WHERE x.id=g.id)"
        } else {
            "NULL"
        };
        let mut stmt=lib.db.prepare(&format!("SELECT id,project_id,revision,subject,path,line_start,line_end,{excerpt} FROM project_git_evidence g
            WHERE (?1 IS NULL OR project_id=?1) AND (?2 IS NULL OR id=?2) ORDER BY id"))?;
        let mut rows = stmt.query(params![self.project, id])?;
        while let Some(row) = rows.next()? {
            let revision = row.get_ref(2)?.as_str()?;
            let subject = row.get_ref(3)?.as_str()?;
            let place = location(row.get(4)?, None, row.get(5)?, row.get(6)?);
            let info = hit(
                format!("git:{}", row.get_ref(0)?.as_str()?),
                Some(row.get_ref(1)?.as_str()?),
                "git",
                subject,
                revision,
                &place,
            );
            let text: Option<String> = row.get(7)?;
            let body = format!(
                "{revision}\n{subject}\n{place}\n{}",
                text.as_deref()
                    .unwrap_or("Pinned reference only; no retained excerpt.")
            );
            visit(Item {
                hit: info,
                body,
                related: vec![],
                event_hash: None,
                lookup: false,
            })?;
        }
        Ok(())
    }

    fn documents(
        &self,
        lib: &Library,
        id: Option<&str>,
        visit: &mut impl FnMut(Item) -> Result<()>,
    ) -> Result<()> {
        let docs = self
            .project
            .map(|project| projects::project_document_ids(lib, project))
            .transpose()?;
        let filter = docs.as_ref().map(serde_json::to_string).transpose()?;
        let mut stmt=lib.db.prepare("SELECT s.id,d.id,d.title,v.id,d.kind,s.heading,s.page,s.line_start,s.line_end,s.text,d.current_version
            FROM documents d JOIN versions v ON v.document_id=d.id JOIN sections s ON s.version_id=v.id
            WHERE (?1 IS NULL OR d.id IN (SELECT value FROM json_each(?1)))
              AND ((?2 IS NULL AND d.current_version=v.id) OR s.id=?2) ORDER BY d.id,s.position")?;
        let mut rows = stmt.query(params![filter, id])?;
        while let Some(row) = rows.next()? {
            let mut place = location(row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?);
            if row.get_ref(3)?.as_str()? != row.get_ref(10)?.as_str()? {
                place.insert_str(0, "Earlier version · ");
            }
            let mut info = hit(
                format!("section:{}", row.get_ref(0)?.as_str()?),
                self.project,
                "document",
                row.get_ref(2)?.as_str()?,
                row.get_ref(4)?.as_str()?,
                &place,
            );
            info.document_id = Some(row.get(1)?);
            info.page = row.get(6)?;
            info.line_start = row
                .get::<_, Option<i64>>(7)?
                .map(u64::try_from)
                .transpose()?;
            info.version_id = Some(row.get(3)?);
            visit(Item {
                hit: info,
                body: row.get(9)?,
                related: vec![],
                event_hash: None,
                lookup: false,
            })?;
        }
        Ok(())
    }

    /// Interleave source families so a burst of tool output cannot hide the
    /// project's decisions or documents. Activity/records are in arrival order.
    pub fn browse(&self, category: Option<Category>, offset: usize) -> Result<Response> {
        use std::collections::VecDeque;
        const PAGE: usize = 20;
        if category == Some(Category::Records) {
            let project = self.project.context("Record browse needs a project")?;
            let mut items = Vec::new();
            if let Some(lib) = self.library
                && lib.schema_version()? >= 6
            {
                self.records(lib, None, Some((PAGE + 1, offset)), &mut |mut item| {
                    item.hit.excerpt = clip(item.body.trim(), 300);
                    items.push(item.hit);
                    Ok(())
                })?;
                if offset > 0 && items.is_empty() {
                    let count: i64 = lib.db.query_row(
                        "SELECT count(*) FROM project_record_versions WHERE project_id=?1",
                        [project],
                        |row| row.get(0),
                    )?;
                    ensure!(
                        offset == usize::try_from(count)?,
                        "Offset exceeds this project's evidence"
                    );
                }
            } else {
                ensure!(offset == 0, "Offset exceeds this project's evidence");
            }
            let next_offset = (items.len() > PAGE).then(|| offset + PAGE);
            items.truncate(PAGE);
            return Ok(Response::Browse { items, next_offset });
        }
        fn lane(item: &Item) -> usize {
            match item.hit.kind.as_str() {
                "decision" | "iteration" => 0,
                "document" => 2,
                "git" => 3,
                _ => 1,
            }
        }
        // A caller-supplied offset must never determine the size of the
        // buffers. Count only for later pages, then skip the interleaved prefix.
        let mut counts = [0usize; 4];
        let mut skip = [0usize; 4];
        if offset != 0 {
            self.visit(category, None, |item| {
                counts[lane(&item)] += 1;
                Ok(())
            })?;
            ensure!(
                offset <= counts.iter().sum::<usize>(),
                "Offset exceeds this project's evidence"
            );
            let mut left = offset;
            while left > 0 {
                for i in 0..4 {
                    if left > 0 && skip[i] < counts[i] {
                        skip[i] += 1;
                        left -= 1;
                    }
                }
            }
        }
        let mut lanes: [VecDeque<Hit>; 4] = Default::default();
        let mut actual = [0usize; 4];
        self.visit(category, None, |mut item| {
            let i = lane(&item);
            actual[i] += 1;
            let position = if i < 2 {
                counts[i].saturating_sub(actual[i])
            } else {
                actual[i] - 1
            };
            if position < skip[i] {
                return Ok(());
            }
            let queue = &mut lanes[i];
            item.hit.excerpt = clip(item.body.trim(), 300);
            if i < 2 {
                queue.push_front(item.hit);
                if queue.len() > PAGE + 1 {
                    queue.pop_back();
                }
            } else if queue.len() <= PAGE {
                queue.push_back(item.hit);
            }
            Ok(())
        })?;
        ensure!(
            offset == 0 || counts == actual,
            "Project changed while paging. Try again."
        );
        let total: usize = actual.iter().sum();
        let mut items = Vec::new();
        // Resume at the lane immediately after the final skipped item, even
        // if the last page ended partway through a round.
        let start = skip
            .iter()
            .enumerate()
            .filter(|(i, n)| **n < counts[*i])
            .min_by_key(|(i, n)| (**n, *i))
            .map_or(0, |(i, _)| i);
        while offset + items.len() < total && items.len() < PAGE {
            for j in 0..4 {
                if let Some(item) = lanes[(start + j) % 4].pop_front() {
                    items.push(item);
                    if items.len() == PAGE {
                        break;
                    }
                }
            }
        }
        let position = offset + items.len();
        let next_offset = (position < total).then_some(position);
        Ok(Response::Browse { items, next_offset })
    }

    pub fn read(&self, key: &str, offset: usize) -> Result<Response> {
        let mut selected = None;
        self.visit(None, Some(key), |item| {
            selected = Some(item);
            Ok(())
        })?;
        let Item {
            hit,
            body,
            mut related,
            ..
        } = selected.ok_or(super::citations::UnavailableHere)?;
        if let Some(lib) = self.library
            && lib.schema_version()? >= 6
        {
            let alias = if let Some(id) = key.strip_prefix("git:") {
                Some(format!("knowledge://git/{id}"))
            } else if let Some(version) = key.strip_prefix("record:") {
                lib.db.query_row("SELECT id FROM project_records WHERE current_version_id=?1 AND project_id=?2",
                    params![version,hit.project_id], |r|r.get(0)).optional()?
            } else {
                None
            };
            let mut refs=lib.db.prepare("SELECT DISTINCT v.id,json_extract(v.snapshot,'$.title') FROM project_record_refs f
                JOIN project_record_versions v ON v.seq=f.seq WHERE f.reference IN (?1,?3) AND (?2 IS NULL OR f.project_id=?2)
                  AND 'record:' || v.id != ?1
                ORDER BY v.seq DESC LIMIT 4")?;
            let mut rows = refs.query(params![key, hit.project_id, alias])?;
            while let Some(row) = rows.next()? {
                related.insert(
                    0,
                    Link {
                        key: format!("record:{}", row.get_ref(0)?.as_str()?),
                        relation: "referenced by".into(),
                        title: clip(row.get_ref(1)?.as_str()?, 160),
                    },
                );
            }
        }
        let count = body.chars().count();
        if offset > count {
            return Err(super::citations::UnavailableHere).context("Offset exceeds retained text");
        }
        let end = (offset + 4096).min(count);
        let text = body.chars().skip(offset).take(end - offset).collect();
        Ok(Response::Evidence {
            hit: Box::new(hit),
            text,
            offset,
            next_offset: (end < count).then_some(end),
            related,
        })
    }
}

fn location(
    title: Option<String>,
    page: Option<i64>,
    start: Option<i64>,
    end: Option<i64>,
) -> String {
    let mut parts = Vec::new();
    if let Some(name) = title {
        parts.push(name);
    }
    if let Some(page) = page {
        parts.push(format!("p. {page}"));
    }
    if let Some(line) = start {
        parts.push(format!("lines {line}–{}", end.unwrap_or(line)));
    }
    parts.join(" · ")
}
