//! Append-only history for evidence deliberately shared with a team. Every
//! read and edge belongs to one project, independent of the owner library.
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;

use super::{Action, Content, Entry, Grant, Reply, Role, Summary, packet_digest};
use crate::journal::{capture::now_ms, digest, validate_id};
use crate::projects::RecordStatus;

const PAGE: usize = 20;
const MAX_RECORD: usize = 24 * 1024;
pub(super) const MAX_EVIDENCE: usize = 48 * 1024;
const MAX_REPLY: usize = 256 * 1024;
const NO_ENTRY: &str = "Shared entry not found in this project";

pub(crate) fn setup(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS team_entries (
            seq INTEGER PRIMARY KEY,
            project_id TEXT NOT NULL,
            version_key TEXT UNIQUE NOT NULL,
            operation_id TEXT NOT NULL,
            grant_id TEXT NOT NULL,
            request_hash TEXT NOT NULL,
            entry TEXT NOT NULL,
            UNIQUE(grant_id, operation_id),
            CHECK(seq>0),
            CHECK(version_key IS json_extract(entry,'$.key')),
            CHECK(project_id IS json_extract(entry,'$.project_id')),
            CHECK(project_id IS json_extract(entry,'$.author.project_id')),
            CHECK(grant_id IS json_extract(entry,'$.author.grant_id')),
            CHECK('editor' IS json_extract(entry,'$.author.role')),
            CHECK(coalesce(json_type(entry,'$.conflict') IN ('true','false'), 0))
        );
        CREATE INDEX IF NOT EXISTS team_entries_project_sequence
            ON team_entries(project_id, seq DESC);
        CREATE INDEX IF NOT EXISTS team_entries_history
            ON team_entries(project_id, json_extract(entry,'$.record_id'), seq DESC);
        CREATE INDEX IF NOT EXISTS team_entries_head
            ON team_entries(project_id, json_extract(entry,'$.record_id'), seq DESC)
            WHERE json_extract(entry,'$.conflict')=0;
        CREATE INDEX IF NOT EXISTS team_entries_resolves
            ON team_entries(project_id, json_extract(entry,'$.resolves'))
            WHERE json_extract(entry,'$.resolves') IS NOT NULL;
        CREATE INDEX IF NOT EXISTS team_entries_retirements
            ON team_entries(project_id, json_extract(entry,'$.content.supersedes'))
            WHERE json_extract(entry,'$.conflict')=0
                AND json_extract(entry,'$.content.status')='accepted'
                AND json_extract(entry,'$.content.supersedes') IS NOT NULL;",
    )?;
    Ok(())
}

fn hash(value: impl Serialize) -> Result<String> {
    Ok(digest(&serde_json::to_vec(&value)?))
}

fn hex(value: &str, width: usize) -> bool {
    value.len() == width
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn shared_key(value: &str) -> bool {
    value.strip_prefix("shared:").is_some_and(|id| hex(id, 64))
}

fn source_key(value: &str) -> bool {
    let Some((kind, key)) = value.split_once(':') else {
        return false;
    };
    match kind {
        "event" | "section" => hex(key, 64),
        "record" | "git" => hex(key, 32),
        "original" => {
            let ids: Vec<_> = key.split(':').take(4).collect();
            ids.len() == 3 && ids.into_iter().all(|id| hex(id, 64))
        }
        _ => false,
    }
}

fn text(value: &str, max: usize, required: bool) -> Result<()> {
    ensure!(
        value.len() <= max && !value.contains('\0') && (!required || !value.trim().is_empty()),
        "Invalid shared text length or content"
    );
    Ok(())
}

fn entries(values: &[String], max: usize) -> Result<()> {
    ensure!(values.len() <= 32, "Too many shared references or notes");
    for value in values {
        text(value, max, true)?;
    }
    Ok(())
}

impl Content {
    fn title(&self) -> &str {
        match self {
            Self::Evidence { packet } => &packet.title,
            Self::Decision { title, .. } | Self::Iteration { title, .. } => title,
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Evidence { .. } => "evidence",
            Self::Decision { .. } => "decision",
            Self::Iteration { .. } => "iteration",
        }
    }

    fn supersedes(&self) -> Option<&str> {
        match self {
            Self::Decision { supersedes, .. } => supersedes.as_deref(),
            _ => None,
        }
    }

    fn status(&self) -> Option<RecordStatus> {
        match self {
            Self::Decision { status, .. } => Some(*status),
            _ => None,
        }
    }

    fn references(&self) -> &[String] {
        match self {
            Self::Decision { references, .. } | Self::Iteration { references, .. } => references,
            Self::Evidence { .. } => &[],
        }
    }

    fn validate(&self, project: &str, reviewed: Option<&str>) -> Result<()> {
        text(self.title(), 200, true)?;
        match self {
            Self::Evidence { packet } => {
                ensure!(
                    packet.project_id == project && source_key(&packet.key),
                    "Choose a version-pinned source from this project"
                );
                text(&packet.text, MAX_EVIDENCE, true)?;
                text(&packet.source, 256, true)?;
                ensure!(
                    reviewed == Some(packet_digest(packet)?.as_str()),
                    "Review the exact evidence packet before sharing"
                );
            }
            Self::Decision {
                summary,
                rationale,
                status,
                alternatives,
                open_work,
                verification,
                ..
            } => {
                text(summary, 8 * 1024, true)?;
                text(rationale, 8 * 1024, *status == RecordStatus::Accepted)?;
                entries(alternatives, 1024)?;
                entries(open_work, 1024)?;
                entries(verification, 1024)?;
            }
            Self::Iteration {
                summary,
                open_work,
                verification,
                ..
            } => {
                text(summary, 8 * 1024, true)?;
                entries(open_work, 1024)?;
                entries(verification, 1024)?;
            }
        }
        if !matches!(self, Self::Evidence { .. }) {
            ensure!(
                reviewed.is_none(),
                "This operation does not accept a review digest"
            );
            ensure!(
                serde_json::to_vec(self)?.len() <= MAX_RECORD,
                "Shared record exceeds the size limit"
            );
        }
        entries(self.references(), 71)?;
        ensure!(
            self.references().iter().all(|key| shared_key(key))
                && self.supersedes().is_none_or(shared_key),
            "Use exact shared citations from this project"
        );
        Ok(())
    }
}

fn validate_grant(grant: &Grant) -> Result<()> {
    validate_id(&grant.workspace_id)?;
    validate_id(&grant.project_id)?;
    ensure!(
        hex(&grant.server_id, 32) && hex(&grant.grant_id, 32),
        "Invalid team grant identity"
    );
    text(&grant.member, 128, true)?;
    text(&grant.device, 128, true)
}

fn row_entry(row: &Row<'_>) -> rusqlite::Result<(String, String)> {
    Ok((row.get(0)?, row.get(1)?))
}

fn entry_in(data: (String, String), project: &str) -> Result<Entry> {
    let (version_key, json) = data;
    let entry: Entry = serde_json::from_str(&json)?;
    ensure!(
        entry.project_id == project
            && entry.author.project_id == project
            && entry.key == version_key,
        "Inconsistent shared entry scope"
    );
    Ok(entry)
}

fn load(db: &Connection, project: &str, key: &str) -> Result<Entry> {
    ensure!(shared_key(key), NO_ENTRY);
    let data = db
        .query_row(
            "SELECT version_key,entry FROM team_entries WHERE project_id=?1 AND version_key=?2",
            params![project, key],
            row_entry,
        )
        .optional()?
        .context(NO_ENTRY)?;
    entry_in(data, project)
}

fn head(db: &Connection, project: &str, id: &str) -> Result<Option<Entry>> {
    db.query_row(
        "SELECT version_key,entry FROM team_entries WHERE project_id=?1
          AND json_extract(entry,'$.record_id')=?2 AND json_extract(entry,'$.conflict')=0
          ORDER BY seq DESC LIMIT 1",
        params![project, id],
        row_entry,
    )
    .optional()?
    .map(|row| entry_in(row, project))
    .transpose()
}

fn is_resolved(db: &Connection, project: &str, key: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM team_entries WHERE project_id=?1
           AND json_extract(entry,'$.resolves') IS NOT NULL
           AND json_extract(entry,'$.resolves')=?2)",
        params![project, key],
        |row| row.get(0),
    )?)
}

/// Authority is append-only. A non-conflicting accepted version can retire
/// its predecessor. Editing the successor later, following another link, or
/// abandoning an unapproved proposal must not rewrite this historical fact.
fn is_retired(db: &Connection, project: &str, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM team_entries
           WHERE project_id=?1 AND json_extract(entry,'$.record_id')=?2
             AND json_extract(entry,'$.conflict')=0
             AND json_extract(entry,'$.content.status')='superseded')
         OR EXISTS(SELECT 1 FROM team_entries AS old JOIN team_entries AS replacement
           ON replacement.project_id=old.project_id
              AND json_extract(replacement.entry,'$.content.supersedes')=old.version_key
           WHERE old.project_id=?1 AND json_extract(old.entry,'$.record_id')=?2
             AND json_extract(replacement.entry,'$.conflict')=0
             AND json_extract(replacement.entry,'$.content.status')='accepted'
             AND json_extract(replacement.entry,'$.content.supersedes') IS NOT NULL)",
        params![project, id],
        |row| row.get(0),
    )?)
}

fn check_predecessors(db: &Connection, project: &str, stable_id: &str, key: &str) -> Result<()> {
    let mut next = Some(key.to_owned());
    let mut seen = BTreeSet::new();
    while let Some(key) = next {
        let target = load(db, project, &key)?;
        ensure!(
            target.content.kind() == "decision"
                && !target.conflict
                && target.record_id != stable_id
                && seen.insert(target.record_id.clone()),
            "Choose a decision predecessor without a cycle"
        );
        ensure!(seen.len() <= 512, "Decision predecessor chain is too deep");
        let current = head(db, project, &target.record_id)?.context(NO_ENTRY)?;
        next = current.content.supersedes().map(str::to_owned);
    }
    Ok(())
}

fn request_hash(
    operation: &str,
    base: Option<&str>,
    resolves: Option<&str>,
    content: &Content,
    reviewed: Option<&str>,
) -> Result<String> {
    hash((
        "team-request-v1",
        operation,
        base,
        resolves,
        content,
        reviewed,
    ))
}

fn stable_id(grant: &Grant, operation: &str) -> Result<String> {
    Ok(hash((
        "team-record-v1",
        &grant.workspace_id,
        &grant.server_id,
        &grant.project_id,
        &grant.grant_id,
        operation,
    ))?[..32]
        .to_owned())
}

// Hash all immutable fields other than the key. Include the operation and
// request digest to bind retries and restore to precisely this saved edition.
fn version_key(entry: &Entry, operation: &str, request_hash: &str) -> Result<String> {
    Ok(format!(
        "shared:{}",
        hash((
            "team-version-v1",
            &entry.author,
            &entry.record_id,
            entry.created_at_ms,
            &entry.base,
            entry.conflict,
            &entry.resolves,
            &entry.content,
            operation,
            request_hash,
        ))?
    ))
}

fn disposition(
    db: &Connection,
    grant: &Grant,
    operation: &str,
    base: Option<&str>,
    resolves: Option<&str>,
    content: &Content,
) -> Result<(String, bool)> {
    let project = &grant.project_id;
    for reference in content.references() {
        load(db, project, reference)?;
    }
    let (id, conflict) = if let Some(base) = base {
        let ancestor = load(db, project, base)?;
        ensure!(
            !matches!(content, Content::Evidence { .. })
                && ancestor.content.kind() == content.kind()
                && !ancestor.conflict,
            "An edit must be based on a saved record of the same kind"
        );
        let current = head(db, project, &ancestor.record_id)?.context(NO_ENTRY)?;
        ensure!(
            [&ancestor, &current]
                .into_iter()
                .all(|version| version.content.supersedes().is_none()
                    || version.content.supersedes() == content.supersedes()),
            "Keep the exact predecessor link when revising a decision"
        );
        (ancestor.record_id, current.key != base)
    } else {
        (stable_id(grant, operation)?, false)
    };
    if let Some(resolved) = resolves {
        ensure!(
            base.is_some() && !conflict,
            "Resolve a conflict against the latest saved version"
        );
        let branch = load(db, project, resolved)?;
        ensure!(
            branch.record_id == id && branch.conflict && !is_resolved(db, project, resolved)?,
            "Choose an unresolved branch of this record"
        );
    }
    if let Some(predecessor) = content.supersedes() {
        check_predecessors(db, project, &id, predecessor)?;
    }
    if !conflict && content.status() == Some(RecordStatus::Accepted) {
        ensure!(
            !is_retired(db, project, &id)?,
            "A retired decision cannot be reactivated. Publish a new decision instead."
        );
    }
    Ok((id, conflict))
}

fn check_reply_size(reply: &Reply) -> Result<()> {
    ensure!(
        serde_json::to_vec(reply)?.len() <= MAX_REPLY,
        "Shared reply exceeds the size limit"
    );
    Ok(())
}

fn insert(
    db: &Connection,
    seq: Option<i64>,
    operation: &str,
    request_hash: &str,
    entry: &Entry,
) -> Result<()> {
    db.execute(
        "INSERT INTO team_entries(seq,project_id,version_key,operation_id,grant_id,request_hash,entry)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![seq, entry.project_id, entry.key, operation, entry.author.grant_id,
            request_hash, serde_json::to_string(entry)?],
    )?;
    Ok(())
}

fn write(
    db: &Connection,
    grant: &Grant,
    operation: &str,
    base: Option<String>,
    resolves: Option<String>,
    content: Content,
    reviewed: Option<&str>,
) -> Result<Reply> {
    ensure!(grant.role == Role::Editor, "This team grant is read-only");
    ensure!(!db.is_autocommit(), "A shared write requires a transaction");
    validate_id(operation)?;
    content.validate(&grant.project_id, reviewed)?;
    let hash = request_hash(
        operation,
        base.as_deref(),
        resolves.as_deref(),
        &content,
        reviewed,
    )?;
    let replay: Option<(String, String, String)> = db
        .query_row(
            "SELECT version_key,entry,request_hash FROM team_entries
           WHERE grant_id=?1 AND operation_id=?2 AND project_id=?3",
            params![grant.grant_id, operation, grant.project_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((key, raw, saved_hash)) = replay {
        ensure!(
            hash == saved_hash,
            "Operation ID already used for a different edit"
        );
        let entry = entry_in((key, raw), &grant.project_id)?;
        // A verified browser account may change its display name between
        // committing a write and retrieving its receipt. Preserve attribution
        // at the time of writing, while comparing every immutable scope field.
        let mut writer = grant.clone();
        if writer.channel == super::Channel::Browser && writer.device == "web" {
            writer.member.clone_from(&entry.author.member);
        }
        ensure!(
            entry.author == writer,
            "Operation already belongs to a different grant"
        );
        return Ok(Reply::Written {
            grant: grant.clone(),
            entry: Box::new(entry),
            replayed: true,
        });
    }
    let (record_id, conflict) = disposition(
        db,
        grant,
        operation,
        base.as_deref(),
        resolves.as_deref(),
        &content,
    )?;
    let mut entry = Entry {
        project_id: grant.project_id.clone(),
        record_id,
        key: String::new(),
        created_at_ms: now_ms()?,
        author: grant.clone(),
        base,
        conflict,
        resolves,
        content,
    };
    entry.key = version_key(&entry, operation, &hash)?;
    let reply = Reply::Written {
        grant: grant.clone(),
        entry: Box::new(entry),
        replayed: false,
    };
    check_reply_size(&reply)?;
    let Reply::Written { entry, .. } = &reply else {
        unreachable!()
    };
    insert(db, None, operation, &hash, entry)?;
    Ok(reply)
}

const CURRENT: &str =
    "NOT EXISTS(SELECT 1 FROM team_entries AS newer WHERE newer.project_id=e.project_id
        AND json_extract(newer.entry,'$.record_id')=json_extract(e.entry,'$.record_id')
        AND json_extract(newer.entry,'$.conflict')=0 AND newer.seq>e.seq)";

fn summary(db: &Connection, entry: Entry, current: bool) -> Result<Summary> {
    let mut status = entry.content.status();
    if current && status.is_some() && is_retired(db, &entry.project_id, &entry.record_id)? {
        status = Some(RecordStatus::Superseded);
    }
    let unresolved = if entry.conflict {
        usize::from(!is_resolved(db, &entry.project_id, &entry.key)?)
    } else {
        usize::try_from(db.query_row(
            "SELECT count(*) FROM team_entries AS fork
         WHERE fork.project_id=?1 AND json_extract(fork.entry,'$.record_id')=?2
         AND json_extract(fork.entry,'$.conflict')=1
         AND NOT EXISTS(SELECT 1 FROM team_entries AS resolution
             WHERE resolution.project_id=fork.project_id
             AND json_extract(resolution.entry,'$.resolves') IS NOT NULL
             AND json_extract(resolution.entry,'$.resolves')=fork.version_key)",
            params![entry.project_id, entry.record_id],
            |row| row.get::<_, i64>(0),
        )?)?
    };
    Ok(Summary {
        record_id: entry.record_id,
        key: entry.key,
        title: entry.content.title().into(),
        kind: entry.content.kind().into(),
        member: entry.author.member,
        created_at_ms: entry.created_at_ms,
        conflict: entry.conflict,
        unresolved,
        status,
    })
}

enum Page<'a> {
    List(Option<&'a str>),
    History(&'a str),
}

fn page(
    db: &Connection,
    grant: &Grant,
    filter: Page<'_>,
    offset: usize,
    snapshot: Option<&str>,
) -> Result<Reply> {
    let offset_i64 = i64::try_from(offset)?;
    let is_list = matches!(filter, Page::List(_));
    let (clause, selection) = match filter {
        Page::List(q) => {
            if let Some(q) = q {
                text(q, 512, true)?;
            }
            (
                format!(
                    "AND json_extract(e.entry,'$.conflict')=0 AND {CURRENT}
                 AND (?2 IS NULL OR EXISTS(SELECT 1 FROM json_tree(e.entry,'$.content')
                    WHERE type='text' AND instr(lower(atom), lower(?2))>0))"
                ),
                q,
            )
        }
        Page::History(id) => {
            ensure!(hex(id, 32), "Invalid shared record ID");
            (
                "AND json_extract(e.entry,'$.record_id')=?2".into(),
                Some(id),
            )
        }
    };
    // The admission transaction pins the scoped key and page reads to the
    // same state. The opaque snapshot commits to no other project's ordinal.
    let latest: Option<String> = db
        .query_row(
            "SELECT version_key FROM team_entries WHERE project_id=?1 ORDER BY seq DESC LIMIT 1",
            [&grant.project_id],
            |row| row.get(0),
        )
        .optional()?;
    let bucket = if is_list { "list" } else { "history" };
    let expected = hash(("team-page-v1", grant, bucket, selection, latest))?;
    ensure!(
        if let Some(snapshot) = snapshot {
            snapshot == expected
        } else {
            offset == 0
        },
        "Shared history changed or this snapshot belongs to another request. Start again from the first page."
    );
    let mut stmt = db.prepare(&format!(
        "SELECT e.version_key,e.entry FROM team_entries e WHERE e.project_id=?1
         {clause} ORDER BY e.seq DESC LIMIT ?3 OFFSET ?4"
    ))?;
    let mut rows = stmt.query(params![
        grant.project_id,
        selection,
        PAGE as i64 + 1,
        offset_i64
    ])?;
    let mut items = Vec::new();
    let mut next_offset = None;
    while let Some(row) = rows.next()? {
        if items.len() == PAGE {
            next_offset = Some(
                offset
                    .checked_add(PAGE)
                    .context("Invalid pagination offset")?,
            );
            break;
        }
        let entry = entry_in(row_entry(row)?, &grant.project_id)?;
        items.push(summary(db, entry, is_list)?);
    }
    Ok(if is_list {
        Reply::List {
            grant: grant.clone(),
            items,
            next_offset,
            snapshot: expected,
        }
    } else {
        Reply::History {
            grant: grant.clone(),
            items,
            next_offset,
            snapshot: expected,
        }
    })
}

pub(in crate::journal) fn execute(db: &Connection, grant: &Grant, action: Action) -> Result<Reply> {
    validate_grant(grant)?;
    let reply = match action {
        Action::Status => Reply::Status {
            grant: grant.clone(),
        },
        Action::List {
            query,
            offset,
            snapshot,
        } => page(
            db,
            grant,
            Page::List(query.as_deref()),
            offset,
            snapshot.as_deref(),
        )?,
        Action::Read { key } => Reply::Read {
            grant: grant.clone(),
            entry: Box::new(load(db, &grant.project_id, &key)?),
        },
        Action::ReadWithContext { key } => {
            // The grant check and both lookups share the admission transaction.
            // A branch can be arbitrarily far back in the paged activity list.
            let entry = load(db, &grant.project_id, &key)?;
            let current = head(db, &grant.project_id, &entry.record_id)?.context(NO_ENTRY)?;
            let unresolved = entry.conflict && !is_resolved(db, &grant.project_id, &key)?;
            Reply::ReadWithContext {
                grant: grant.clone(),
                entry: Box::new(entry),
                current: Box::new(summary(db, current, true)?),
                unresolved,
            }
        }
        Action::History {
            record_id,
            offset,
            snapshot,
        } => page(
            db,
            grant,
            Page::History(&record_id),
            offset,
            snapshot.as_deref(),
        )?,
        Action::Write {
            operation_id,
            base,
            resolves,
            content,
            reviewed,
        } => write(
            db,
            grant,
            &operation_id,
            base,
            resolves,
            *content,
            reviewed.as_deref(),
        )?,
    };
    check_reply_size(&reply)?;
    Ok(reply)
}

/// Restore a verified export into a new server. This rechecks the exact
/// chain and append order using the stored author, never a recovered grant.
pub(crate) fn restore_entry(
    db: &Connection,
    seq: i64,
    operation_id: &str,
    saved_hash: &str,
    entry: Entry,
) -> Result<()> {
    ensure!(
        !db.is_autocommit(),
        "Restoring shared history requires a transaction"
    );
    validate_grant(&entry.author)?;
    validate_id(operation_id)?;
    ensure!(
        seq > 0
            && entry.created_at_ms >= 0
            && entry.project_id == entry.author.project_id
            && entry.author.role == Role::Editor
            && hex(&entry.record_id, 32),
        "Invalid shared history attribution"
    );
    let reviewed = if let Content::Evidence { packet } = &entry.content {
        Some(packet_digest(packet)?)
    } else {
        None
    };
    entry
        .content
        .validate(&entry.project_id, reviewed.as_deref())?;
    ensure!(
        saved_hash
            == request_hash(
                operation_id,
                entry.base.as_deref(),
                entry.resolves.as_deref(),
                &entry.content,
                reviewed.as_deref()
            )?
            && entry.key == version_key(&entry, operation_id, saved_hash)?,
        "Shared history digest mismatch"
    );
    let existing: Option<(String, String, String)> = db
        .query_row(
            "SELECT operation_id,request_hash,entry FROM team_entries WHERE seq=?1",
            [seq],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((old_op, old_hash, old_entry)) = existing {
        ensure!(
            old_op == operation_id
                && old_hash == saved_hash
                && old_entry == serde_json::to_string(&entry)?,
            "Conflicting shared history entry"
        );
        return Ok(());
    }
    let last: i64 = db.query_row("SELECT coalesce(max(seq),0) FROM team_entries", [], |row| {
        row.get(0)
    })?;
    ensure!(
        last.checked_add(1) == Some(seq),
        "Shared history has a missing or out-of-order entry"
    );
    let (id, conflict) = disposition(
        db,
        &entry.author,
        operation_id,
        entry.base.as_deref(),
        entry.resolves.as_deref(),
        &entry.content,
    )?;
    ensure!(
        entry.record_id == id && entry.conflict == conflict,
        "Shared history does not preserve the reviewed branch"
    );
    check_reply_size(&Reply::Written {
        grant: entry.author.clone(),
        entry: Box::new(entry.clone()),
        replayed: false,
    })?;
    insert(db, Some(seq), operation_id, saved_hash, &entry)
}

#[cfg(test)]
mod tests {
    use rusqlite::TransactionBehavior;

    use super::*;
    use crate::journal::team::{Channel, MemberKind, Packet};

    fn grant(project: &str, id: char, role: Role) -> Grant {
        Grant {
            workspace_id: "fixture".into(),
            server_id: "0".repeat(32),
            project_id: project.into(),
            grant_id: id.to_string().repeat(32),
            member: format!("member-{id}"),
            kind: MemberKind::Person,
            role,
            channel: Channel::Device,
            device: "test-device".into(),
        }
    }

    fn iteration(title: &str, references: Vec<String>) -> Content {
        Content::Iteration {
            title: title.into(),
            summary: "Observed build result".into(),
            references,
            open_work: vec![],
            verification: vec![],
        }
    }

    fn decision(title: &str, status: RecordStatus, target: Option<&str>) -> Content {
        Content::Decision {
            title: title.into(),
            summary: "Review the change".into(),
            rationale: "Preserve source semantics.".into(),
            status,
            supersedes: target.map(str::to_owned),
            alternatives: vec![],
            references: vec![],
            open_work: vec![],
            verification: vec![],
        }
    }

    fn edit(op: &str, base: Option<&str>, resolves: Option<&str>, content: Content) -> Action {
        Action::Write {
            operation_id: op.into(),
            base: base.map(str::to_owned),
            resolves: resolves.map(str::to_owned),
            content: Box::new(content),
            reviewed: None,
        }
    }

    fn apply(db: &mut Connection, g: &Grant, action: Action) -> Result<(Entry, bool)> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Reply::Written {
            entry, replayed, ..
        } = execute(&tx, g, action)?
        else {
            anyhow::bail!("Expected a write reply");
        };
        tx.commit()?;
        Ok((*entry, replayed))
    }

    fn roster(
        db: &Connection,
        g: &Grant,
        q: Option<&str>,
        offset: usize,
    ) -> Result<(Vec<Summary>, Option<usize>)> {
        catalog(db, g, q, offset, None).map(|(items, next, _)| (items, next))
    }

    fn catalog(
        db: &Connection,
        g: &Grant,
        q: Option<&str>,
        offset: usize,
        snapshot: Option<&str>,
    ) -> Result<(Vec<Summary>, Option<usize>, String)> {
        let Reply::List {
            items,
            next_offset,
            snapshot,
            ..
        } = execute(
            db,
            g,
            Action::List {
                query: q.map(str::to_owned),
                offset,
                snapshot: snapshot.map(str::to_owned),
            },
        )?
        else {
            anyhow::bail!("Expected a list reply");
        };
        Ok((items, next_offset, snapshot))
    }

    fn history(db: &Connection, g: &Grant, id: &str) -> Result<Vec<Summary>> {
        let Reply::History { items, .. } = execute(
            db,
            g,
            Action::History {
                record_id: id.into(),
                offset: 0,
                snapshot: None,
            },
        )?
        else {
            anyhow::bail!("Expected history");
        };
        Ok(items)
    }

    #[test]
    fn exact_context_finds_old_conflicts_without_paging_or_rewriting_approval() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let author = grant("one", 'a', Role::Editor);
        let reader = grant("one", 'b', Role::Reader);
        let other = grant("two", 'c', Role::Reader);
        let check = |key: &str| Action::ReadWithContext {
            key: key.to_owned(),
        };
        let save = |db: &mut Connection, op: &str, base: Option<&str>, resolves: Option<&str>| {
            apply(db, &author, edit(op, base, resolves, iteration(op, vec![])))
                .map(|(entry, _)| entry)
        };
        let original = save(&mut db, "start", None, None)?;
        let mut current = save(&mut db, "new", Some(&original.key), None)?;
        let conflict = save(&mut db, "stale", Some(&original.key), None)?;
        for n in 0..201 {
            current = save(&mut db, &format!("advance-{n}"), Some(&current.key), None)?;
        }
        let Reply::ReadWithContext {
            entry,
            current: head,
            unresolved,
            ..
        } = execute(&db, &reader, check(&conflict.key))?
        else {
            anyhow::bail!("Expected an exact version and its head")
        };
        assert_eq!(*entry, conflict);
        assert_eq!(current.key, head.key);
        assert!(unresolved);
        assert!(execute(&db, &other, check(&original.key)).is_err());
        assert!(execute(&db, &reader, check("event:private")).is_err());
        assert!(
            save(
                &mut db,
                "stale-base",
                Some(&original.key),
                Some(&conflict.key)
            )
            .is_err()
        );
        let merged = save(&mut db, "merged", Some(&current.key), Some(&conflict.key))?;
        let Reply::ReadWithContext {
            entry,
            current: head,
            unresolved,
            ..
        } = execute(&db, &reader, check(&conflict.key))?
        else {
            unreachable!()
        };
        assert_eq!(*entry, conflict);
        assert_eq!(merged.key, head.key);
        assert!(!unresolved);
        assert!(save(&mut db, "twice", Some(&merged.key), Some(&conflict.key)).is_err());

        let (old, _) = apply(
            &mut db,
            &author,
            edit(
                "approval",
                None,
                None,
                decision("Approval", RecordStatus::Accepted, None),
            ),
        )?;
        apply(
            &mut db,
            &author,
            edit(
                "replacement",
                None,
                None,
                decision("Replacement", RecordStatus::Accepted, Some(&old.key)),
            ),
        )?;
        let Reply::ReadWithContext { entry, current, .. } = execute(&db, &reader, check(&old.key))?
        else {
            unreachable!()
        };
        assert_eq!(*entry, old);
        assert_eq!(current.key, old.key);
        assert_eq!(current.status, Some(RecordStatus::Superseded));
        Ok(())
    }

    #[test]
    fn exact_evidence_requires_review_and_remains_project_scoped() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let editor = grant("one", 'a', Role::Editor);
        let reader = grant("one", 'b', Role::Reader);
        let other = grant("two", 'c', Role::Editor);
        let packet = Packet {
            project_id: "one".into(),
            key: format!("event:{}", "f".repeat(64)),
            title: "A recorded result".into(),
            source: "Fixture run".into(),
            text: "failure: \"test chain\"".into(),
        };
        let prepare = |operation: &str, packet: Packet, reviewed: Option<String>| Action::Write {
            operation_id: operation.into(),
            base: None,
            resolves: None,
            content: Box::new(Content::Evidence { packet }),
            reviewed,
        };
        let approved = packet_digest(&packet)?;
        assert!(apply(&mut db, &editor, prepare("share", packet.clone(), None)).is_err());
        let mut changed = packet.clone();
        changed.text.push_str(" edited after review");
        assert!(
            apply(
                &mut db,
                &editor,
                prepare("share", changed, Some(approved.clone()))
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &other,
                prepare("share", packet.clone(), Some(approved.clone()))
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &reader,
                prepare("share", packet.clone(), Some(approved.clone()))
            )
            .is_err()
        );
        let (shared, replay) = apply(
            &mut db,
            &editor,
            prepare("share", packet.clone(), Some(approved.clone())),
        )?;
        assert!(!replay);
        assert_eq!(
            apply(
                &mut db,
                &editor,
                prepare("share", packet.clone(), Some(approved))
            )?,
            (shared.clone(), true)
        );
        assert_eq!(
            roster(&db, &reader, Some("\"test chain\""), 0)?.0[0].key,
            shared.key
        );
        assert!(roster(&db, &other, Some("test chain"), 0)?.0.is_empty());
        assert!(load(&db, &other.project_id, &shared.key).is_err());
        assert!(history(&db, &other, &shared.record_id)?.is_empty());
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "rewrite",
                    Some(&shared.key),
                    None,
                    Content::Evidence {
                        packet: packet.clone()
                    }
                )
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &other,
                edit(
                    "link",
                    None,
                    None,
                    iteration("cross link", vec![shared.key.clone()])
                )
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "link",
                    None,
                    None,
                    iteration("original private pointer", vec![packet.key])
                )
            )
            .is_err()
        );
        let (note, _) = apply(
            &mut db,
            &editor,
            edit(
                "link",
                None,
                None,
                iteration("valid link", vec![shared.key.clone()]),
            ),
        )?;
        assert_eq!(note.content.references(), [shared.key]);
        Ok(())
    }

    #[test]
    fn conflicts_survive_and_require_latest_base_to_resolve() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let alice = grant("one", 'a', Role::Editor);
        let bob = grant("one", 'b', Role::Editor);
        let (original, _) = apply(
            &mut db,
            &alice,
            edit("new", None, None, iteration("Initial", vec![])),
        )?;
        let (head, _) = apply(
            &mut db,
            &alice,
            edit(
                "edit",
                Some(&original.key),
                None,
                iteration("Current", vec![]),
            ),
        )?;
        let stale = edit(
            "edit",
            Some(&original.key),
            None,
            iteration("Stale", vec![]),
        );
        let (branch, replay) = apply(&mut db, &bob, stale.clone())?;
        assert!(!replay && branch.conflict && branch.author == bob);
        assert_eq!(branch.record_id, head.record_id);
        assert_eq!(apply(&mut db, &bob, stale)?, (branch.clone(), true));
        assert!(
            apply(
                &mut db,
                &bob,
                edit(
                    "edit",
                    Some(&original.key),
                    None,
                    iteration("Different request", vec![])
                )
            )
            .is_err()
        );
        let list = roster(&db, &alice, None, 0)?.0;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].key, head.key);
        assert_eq!(list[0].unresolved, 1);
        assert_eq!(history(&db, &alice, &original.record_id)?[0].unresolved, 1);
        assert!(
            apply(
                &mut db,
                &bob,
                edit(
                    "resolve",
                    Some(&original.key),
                    Some(&branch.key),
                    iteration("Stale resolve", vec![])
                )
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &bob,
                edit(
                    "resolve",
                    Some(&head.key),
                    Some(&original.key),
                    iteration("Non-branch", vec![])
                )
            )
            .is_err()
        );
        let (merged, _) = apply(
            &mut db,
            &bob,
            edit(
                "resolve",
                Some(&head.key),
                Some(&branch.key),
                iteration("Both preserved", vec![]),
            ),
        )?;
        assert!(!merged.conflict);
        assert_eq!(merged.resolves.as_deref(), Some(branch.key.as_str()));
        let rows = history(&db, &alice, &merged.record_id)?;
        assert_eq!(
            rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            [&merged.key, &branch.key, &head.key, &original.key]
        );
        assert!(rows[1].conflict);
        assert!(rows.iter().all(|r| r.unresolved == 0));
        assert!(
            apply(
                &mut db,
                &bob,
                edit(
                    "another",
                    Some(&merged.key),
                    Some(&branch.key),
                    iteration("Already merged", vec![])
                )
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn proposals_do_not_retire_decisions_and_cycles_are_rejected() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let editor = grant("one", 'a', Role::Editor);
        let (old, _) = apply(
            &mut db,
            &editor,
            edit(
                "new",
                None,
                None,
                decision("Original", RecordStatus::Accepted, None),
            ),
        )?;
        let (proposal, _) = apply(
            &mut db,
            &editor,
            edit(
                "replacement",
                None,
                None,
                decision("Proposed", RecordStatus::Proposed, Some(&old.key)),
            ),
        )?;
        let state = |db: &Connection, key: &str| {
            Ok::<_, anyhow::Error>(
                roster(db, &editor, None, 0)?
                    .0
                    .into_iter()
                    .find(|r| r.key == key)
                    .context("No state")?
                    .status,
            )
        };
        assert_eq!(state(&db, &old.key)?, Some(RecordStatus::Accepted));
        let (accepted, _) = apply(
            &mut db,
            &editor,
            edit(
                "accept",
                Some(&proposal.key),
                None,
                decision("Accepted", RecordStatus::Accepted, Some(&old.key)),
            ),
        )?;
        assert_eq!(state(&db, &old.key)?, Some(RecordStatus::Superseded));
        assert_eq!(state(&db, &accepted.key)?, Some(RecordStatus::Accepted));
        assert_eq!(
            history(&db, &editor, &old.record_id)?[0].status,
            Some(RecordStatus::Accepted)
        );
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "cycle",
                    Some(&old.key),
                    None,
                    decision("Cycle", RecordStatus::Accepted, Some(&accepted.key))
                )
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "remove",
                    Some(&accepted.key),
                    None,
                    decision("No target", RecordStatus::Accepted, None)
                )
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "kind",
                    Some(&accepted.key),
                    None,
                    iteration("Unexpected type", vec![])
                )
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn effective_retirement_survives_later_proposals_conflicts_and_replacement_chains() -> Result<()>
    {
        use RecordStatus::{Accepted, Proposed, Superseded};

        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let editor = grant("one", 'a', Role::Editor);
        let other = grant("one", 'b', Role::Editor);
        let statuses = |db: &Connection| -> Result<_> {
            Ok(roster(db, &editor, None, 0)?
                .0
                .into_iter()
                .map(|r| (r.title, r.status))
                .collect::<std::collections::BTreeMap<_, _>>())
        };
        let (a, _) = apply(
            &mut db,
            &editor,
            edit("a", None, None, decision("A", Accepted, None)),
        )?;
        let (d, _) = apply(
            &mut db,
            &editor,
            edit("d", None, None, decision("D", Accepted, None)),
        )?;
        let (m, _) = apply(
            &mut db,
            &editor,
            edit("b", None, None, decision("B", Proposed, None)),
        )?;
        let (p, _) = apply(
            &mut db,
            &editor,
            edit(
                "link-b",
                Some(&m.key),
                None,
                decision("B", Proposed, Some(&a.key)),
            ),
        )?;
        assert_eq!(statuses(&db)?["A"], Some(Accepted));
        let (branch, _) = apply(
            &mut db,
            &other,
            edit(
                "stale",
                Some(&m.key),
                None,
                decision("B", Accepted, Some(&a.key)),
            ),
        )?;
        assert!(branch.conflict);
        assert_eq!(statuses(&db)?["A"], Some(Accepted));
        let (b, _) = apply(
            &mut db,
            &editor,
            edit(
                "accept-b",
                Some(&p.key),
                None,
                decision("B", Accepted, Some(&a.key)),
            ),
        )?;
        assert_eq!(statuses(&db)?["A"], Some(Superseded));
        for (i, pointer) in [None, Some(d.key.as_str())].into_iter().enumerate() {
            assert!(
                apply(
                    &mut db,
                    &other,
                    edit(
                        &format!("stale-{i}"),
                        Some(&m.key),
                        None,
                        decision("B", Accepted, pointer)
                    )
                )
                .is_err()
            );
            assert!(
                apply(
                    &mut db,
                    &editor,
                    edit(
                        &format!("retarget-{i}"),
                        Some(&b.key),
                        None,
                        decision("B", Accepted, pointer)
                    )
                )
                .is_err()
            );
        }
        let (unapproved, _) = apply(
            &mut db,
            &editor,
            edit(
                "reopen-b",
                Some(&b.key),
                None,
                decision("B", Proposed, Some(&a.key)),
            ),
        )?;
        let status = statuses(&db)?;
        assert_eq!(
            status["A"],
            Some(Superseded),
            "Later proposals never reactivate a retired policy"
        );
        assert_eq!(
            status["B"],
            Some(Proposed),
            "History can't masquerade as a currently accepted edition"
        );
        assert_eq!(
            status["D"],
            Some(Accepted),
            "Unrelated policy wasn't retired"
        );
        let (c, _) = apply(
            &mut db,
            &editor,
            edit(
                "c",
                None,
                None,
                decision("C", Accepted, Some(&unapproved.key)),
            ),
        )?;
        let status = statuses(&db)?;
        assert_eq!(status["A"], Some(Superseded));
        assert_eq!(status["B"], Some(Superseded));
        assert_eq!(status["C"], Some(Accepted));
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "reactivate-a",
                    Some(&a.key),
                    None,
                    decision("A", Accepted, None)
                )
            )
            .is_err()
        );
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "reactivate-b",
                    Some(&unapproved.key),
                    None,
                    decision("B", Accepted, Some(&a.key))
                )
            )
            .is_err()
        );

        let (c_retired, _) = apply(
            &mut db,
            &editor,
            edit(
                "retire-c",
                Some(&c.key),
                None,
                decision("C", Superseded, Some(&unapproved.key)),
            ),
        )?;
        let status = statuses(&db)?;
        assert_eq!(status["A"], Some(Superseded));
        assert_eq!(status["B"], Some(Superseded));
        assert_eq!(status["C"], Some(Superseded));
        assert!(
            apply(
                &mut db,
                &editor,
                edit(
                    "reactivate-c",
                    Some(&c_retired.key),
                    None,
                    decision("C", Accepted, Some(&unapproved.key))
                )
            )
            .is_err()
        );
        let (_, _) = apply(
            &mut db,
            &editor,
            edit(
                "abandoned-plan",
                None,
                None,
                decision("Unadopted successor", Superseded, Some(&d.key)),
            ),
        )?;
        assert_eq!(
            statuses(&db)?["D"],
            Some(Accepted),
            "An abandoned plan was never an approval"
        );
        assert_eq!(
            history(&db, &editor, &a.record_id)?[0].status,
            Some(Accepted),
            "Exact historical status is immutable"
        );
        Ok(())
    }

    #[test]
    fn bounded_lists_continue_without_other_projects_or_old_versions() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let editor = grant("one", 'a', Role::Editor);
        let other = grant("two", 'b', Role::Editor);
        for n in 0..PAGE + 3 {
            apply(
                &mut db,
                &editor,
                edit(
                    &format!("op-{n}"),
                    None,
                    None,
                    iteration(&format!("Task {n}"), vec![]),
                ),
            )?;
            apply(
                &mut db,
                &other,
                edit(
                    &format!("op-{n}"),
                    None,
                    None,
                    iteration("Counterexample", vec![]),
                ),
            )?;
        }
        let (first, next, snapshot) = catalog(&db, &editor, None, 0, None)?;
        assert_eq!(first.len(), PAGE);
        assert!(hex(&snapshot, 64));
        let offset = next.context("No continuation")?;
        assert!(catalog(&db, &editor, None, offset, None).is_err());
        assert!(catalog(&db, &other, None, offset, Some(&snapshot)).is_err());
        assert!(
            catalog(
                &db,
                &grant("one", 'c', Role::Reader),
                None,
                offset,
                Some(&snapshot)
            )
            .is_err()
        );
        assert!(catalog(&db, &editor, Some("Task"), offset, Some(&snapshot)).is_err());
        assert!(catalog(&db, &editor, None, 0, Some(&"0".repeat(64))).is_err());
        apply(
            &mut db,
            &other,
            edit(
                "another-private",
                None,
                None,
                iteration("Private edit", vec![]),
            ),
        )?;
        let (rest, tail, repeated) = catalog(&db, &editor, None, offset, Some(&snapshot))?;
        assert_eq!(repeated, snapshot);
        assert_eq!(rest.len(), 3);
        assert!(tail.is_none());
        let keys: BTreeSet<_> = first.iter().chain(&rest).map(|r| r.key.as_str()).collect();
        assert_eq!(keys.len(), PAGE + 3);
        // An older head moving across the page boundary must not be reported
        // a second time (or cause another item to drop out) in an old view.
        apply(
            &mut db,
            &editor,
            edit(
                "across-page-boundary",
                Some(&rest[0].key),
                None,
                iteration("Updated task", vec![]),
            ),
        )?;
        assert!(catalog(&db, &editor, None, offset, Some(&snapshot)).is_err());
        let (updated, _, updated_pin) = catalog(&db, &editor, None, 0, None)?;
        assert_ne!(updated_pin, snapshot);
        assert_eq!(updated[0].title, "Updated task");
        assert!(
            roster(&db, &editor, Some("Counterexample"), 0)?
                .0
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn history_continuation_is_bound_to_its_record_and_not_to_global_activity() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let editor = grant("one", 'a', Role::Editor);
        let other = grant("two", 'b', Role::Editor);
        let (mut current, _) = apply(
            &mut db,
            &editor,
            edit("initial", None, None, iteration("History", vec![])),
        )?;
        let (unrelated, _) = apply(
            &mut db,
            &editor,
            edit("unrelated", None, None, iteration("Other record", vec![])),
        )?;
        for n in 0..PAGE {
            (current, _) = apply(
                &mut db,
                &editor,
                edit(
                    &format!("revise-{n}"),
                    Some(&current.key),
                    None,
                    iteration("History", vec![]),
                ),
            )?;
        }
        let read = |db: &Connection, id: &str, offset: usize, snapshot: Option<&str>| {
            execute(
                db,
                &editor,
                Action::History {
                    record_id: id.into(),
                    offset,
                    snapshot: snapshot.map(str::to_owned),
                },
            )
        };
        let Reply::History {
            items,
            next_offset: Some(offset),
            snapshot,
            ..
        } = read(&db, &current.record_id, 0, None)?
        else {
            anyhow::bail!("Expected a paged record history");
        };
        assert_eq!(items.len(), PAGE);
        assert!(read(&db, &current.record_id, offset, None).is_err());
        assert!(read(&db, &unrelated.record_id, offset, Some(&snapshot)).is_err());
        assert!(
            catalog(
                &db,
                &editor,
                Some(&current.record_id),
                offset,
                Some(&snapshot)
            )
            .is_err()
        );
        apply(
            &mut db,
            &other,
            edit(
                "another-project",
                None,
                None,
                iteration("Private edit", vec![]),
            ),
        )?;
        let Reply::History {
            items: continued,
            next_offset: None,
            snapshot: repeated,
            ..
        } = read(&db, &current.record_id, offset, Some(&snapshot))?
        else {
            anyhow::bail!("Expected the saved last record version");
        };
        assert_eq!(repeated, snapshot);
        assert_eq!(continued.len(), 1);
        assert!(items.iter().all(|item| item.key != continued[0].key));
        apply(
            &mut db,
            &editor,
            edit(
                "same-project",
                None,
                None,
                iteration("Separate edit", vec![]),
            ),
        )?;
        assert!(read(&db, &current.record_id, offset, Some(&snapshot)).is_err());
        Ok(())
    }

    #[test]
    fn restore_rechecks_order_digests_and_conflict_semantics() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        setup(&db)?;
        let editor = grant("one", 'a', Role::Editor);
        let (original, _) = apply(
            &mut db,
            &editor,
            edit("new", None, None, iteration("Initial", vec![])),
        )?;
        let (head, _) = apply(
            &mut db,
            &editor,
            edit(
                "edit",
                Some(&original.key),
                None,
                iteration("Current", vec![]),
            ),
        )?;
        let (branch, _) = apply(
            &mut db,
            &editor,
            edit("fork", Some(&original.key), None, iteration("Fork", vec![])),
        )?;
        apply(
            &mut db,
            &editor,
            edit(
                "merge",
                Some(&head.key),
                Some(&branch.key),
                iteration("Resolution", vec![]),
            ),
        )?;
        let (retired, _) = apply(
            &mut db,
            &editor,
            edit(
                "policy-original",
                None,
                None,
                decision("Original policy", RecordStatus::Accepted, None),
            ),
        )?;
        let (successor, _) = apply(
            &mut db,
            &editor,
            edit(
                "policy-replacement",
                None,
                None,
                decision("Replacement", RecordStatus::Accepted, Some(&retired.key)),
            ),
        )?;
        apply(
            &mut db,
            &editor,
            edit(
                "policy-reconsideration",
                Some(&successor.key),
                None,
                decision("Replacement", RecordStatus::Proposed, Some(&retired.key)),
            ),
        )?;

        let mut stmt = db
            .prepare("SELECT seq,operation_id,request_hash,entry FROM team_entries ORDER BY seq")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .map(|r| {
                let (seq, op, hash, entry) = r?;
                Ok((seq, op, hash, serde_json::from_str::<Entry>(&entry)?))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut dst = Connection::open_in_memory()?;
        setup(&dst)?;
        let tx = dst.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let restore = |(seq, op, hash, entry): &(i64, String, String, Entry)| {
            restore_entry(&tx, *seq, op, hash, entry.clone())
        };
        assert!(restore(&rows[1]).is_err(), "Out of order input accepted");
        assert!(restore_entry(&tx, 1, &rows[0].1, &"0".repeat(64), rows[0].3.clone()).is_err());
        restore(&rows[0])?;
        restore(&rows[1])?;
        let (seq, op, hash, mut wrong) = rows[2].clone();
        wrong.conflict = false;
        wrong.key = version_key(&wrong, &op, &hash)?;
        assert!(
            restore_entry(&tx, seq, &op, &hash, wrong).is_err(),
            "Stale edit became effective on restore"
        );
        for row in &rows[2..] {
            restore(row)?;
        }
        restore(&rows[0])?; // Exact replay is not a second version.
        tx.commit()?;
        assert!(
            is_retired(&dst, "one", &retired.record_id)?,
            "Retirement must replay from saved approvals"
        );
        assert!(!is_retired(&dst, "one", &successor.record_id)?);
        assert!(
            apply(
                &mut dst,
                &editor,
                edit(
                    "repeat-policy",
                    Some(&retired.key),
                    None,
                    decision("Original policy", RecordStatus::Accepted, None)
                )
            )
            .is_err()
        );
        assert_eq!(
            roster(&db, &editor, None, 0)?,
            roster(&dst, &editor, None, 0)?
        );
        assert_eq!(
            history(&db, &editor, &original.record_id)?,
            history(&dst, &editor, &original.record_id)?
        );
        assert_eq!(load(&dst, "one", &branch.key)?, branch);
        Ok(())
    }
}
