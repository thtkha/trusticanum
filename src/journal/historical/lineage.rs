//! Local attestations for explicitly reviewed copies of a Codex rollout.
//! Declaring a parent is not evidence that any of its content was inherited.
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::parse::{source_time, str_at};
use crate::journal::assistant::{AssistantSession, Observation};
use crate::journal::{Event, Kind, StreamState, digest, has_table, validate_id};

const RECEIPTS: &str = "codex_transcript_receipts";
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS codex_transcript_receipts(
        device_id TEXT NOT NULL, session_id TEXT NOT NULL, project_id TEXT NOT NULL,
        binding TEXT NOT NULL, turns TEXT NOT NULL,
        PRIMARY KEY(device_id, session_id)
    );
";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Fork {
    pub parent_session_id: String,
    pub inherited_turns: usize,
    pub inherited_events: usize,
    pub last_inherited_evidence: String,
}

struct Parent {
    session_id: String,
    original_cutoff: Option<i64>,
}

#[derive(Default)]
pub(super) struct Layout {
    session: Option<String>,
    parent: Option<Parent>,
    copied_metadata: bool,
    saw_content: bool,
    valid: bool,
    turns: Vec<Turn>,
    open: Option<Turn>,
    seen_turns: BTreeSet<String>,
}

struct Turn {
    id: String,
    thread_id: Option<String>,
    first_event: usize,
    // Source chronology for the explicit boundaries, not arrival time.
    started_at: i64,
    closed: Option<Completion>,
    calls: Vec<Option<String>>,
}

struct Completion {
    at: i64,
    kind: &'static str,
    end_ordinal: Option<i64>,
}

fn present(payload: &Value, key: &str) -> bool {
    payload.get(key).is_some_and(|field| !field.is_null())
}

fn optional_id<'a>(payload: &'a Value, key: &str) -> Result<Option<&'a str>> {
    if !present(payload, key) {
        return Ok(None);
    }
    let id = str_at(payload, key).context("Malformed Codex source identity")?;
    validate_id(id)?;
    Ok(Some(id))
}

fn ordinal(row: &Value, key: &str) -> Result<Option<i64>> {
    if !present(row, key) {
        return Ok(None);
    }
    let value = row[key]
        .as_i64()
        .filter(|value| *value >= 0)
        .context("Invalid Codex rollout ordinal")?;
    Ok(Some(value))
}

impl Layout {
    /// A copied rollout can contain one parent header directly after the
    /// authoritative child header. Never let it rebind the importing session.
    pub(super) fn metadata(&mut self, payload: &Value, id: &str) -> Result<bool> {
        validate_id(id)?;
        ensure!(
            [
                "parent_thread_id",
                "agent_path",
                "agent_role",
                "agent_nickname",
                "subagent_history_start_ordinal",
                "history_base"
            ]
            .iter()
            .all(|field| !present(payload, field))
                && (!present(payload, "source")
                    || matches!(
                        str_at(payload, "source"),
                        Some("cli" | "exec" | "vscode" | "mcp")
                    ))
                && (!present(payload, "thread_source")
                    || str_at(payload, "thread_source") == Some("user"))
                && (!present(payload, "history_mode")
                    || matches!(
                        str_at(payload, "history_mode"),
                        Some("legacy" | "paginated")
                    ))
                && (!present(payload, "attached_thread")
                    || payload["attached_thread"].as_bool() == Some(false))
                && optional_id(payload, "session_id")?.is_none_or(|session| session == id),
            "Only recognized main-session Codex rollouts are supported; referenced histories and subagents cannot be imported"
        );
        let parent = optional_id(payload, "forked_from_id")?;
        let original_cutoff = ordinal(payload, "forked_from_ordinal_exclusive")?;
        ensure!(
            parent.is_some() || original_cutoff.is_none(),
            "A Codex fork boundary requires a parent"
        );
        if let Some(session) = self.session.as_deref() {
            ensure!(
                !self.saw_content
                    && !self.copied_metadata
                    && id != session
                    && parent.is_none()
                    && self.parent.as_ref().is_some_and(|p| p.session_id == id),
                "Unexpected second Codex session identity or nested fork"
            );
            self.copied_metadata = true;
            return Ok(false);
        }
        ensure!(parent != Some(id), "A Codex session cannot fork itself");
        ensure!(
            parent.is_none() || !self.saw_content,
            "The fork header must be the first Codex record"
        );
        self.parent = parent.map(|id| Parent {
            session_id: id.into(),
            original_cutoff,
        });
        self.session = Some(id.into());
        self.valid = !self.saw_content;
        Ok(true)
    }

    pub(super) fn observe(
        &mut self,
        db: &Connection,
        row: &Value,
        offset: usize,
        picked: &[Observation],
        pending_before: bool,
    ) -> Result<()> {
        if str_at(row, "type") == Some("session_meta") {
            return Ok(());
        }
        self.saw_content = true;
        if let Some(thread) = optional_id(&row["payload"], "thread_id")? {
            ensure!(
                self.session.as_deref() == Some(thread)
                    || self.parent.as_ref().is_some_and(|p| p.session_id == thread),
                "Unexpected Codex thread identity in a rollout row"
            );
        }
        if !self.valid {
            return Ok(());
        }
        let result = self.track(db, row, offset, picked, pending_before);
        if self.parent.is_some() {
            result?;
        } else if result.is_err() {
            // A standalone transcript with older implicit turn boundaries can
            // still be imported normally. It cannot certify another rollout.
            self.valid = false;
        }
        Ok(())
    }

    fn track(
        &mut self,
        db: &Connection,
        row: &Value,
        offset: usize,
        picked: &[Observation],
        pending_before: bool,
    ) -> Result<()> {
        let payload = &row["payload"];
        let row_kind = str_at(row, "type");
        let kind = str_at(payload, "type");
        ensure!(
            !matches!(
                row_kind,
                Some(
                    "compacted"
                        | "inter_agent_communication"
                        | "inter_agent_communication_metadata"
                )
            ) && !matches!(
                kind,
                Some("thread_rolled_back" | "context_compacted" | "history_replaced")
            ),
            "Cannot prove lineage across rewritten or inter-agent Codex history"
        );
        let announced =
            optional_id(payload, "turn_id")?.map(|id| format!("turn:{}", digest(id.as_bytes())));
        let thread_id = str_at(payload, "thread_id");
        let time = || {
            source_time(
                db,
                str_at(row, "timestamp").context("Missing turn boundary time")?,
            )
        };
        let explicit_start =
            row_kind == Some("event_msg") && matches!(kind, Some("task_started" | "turn_started"));
        let typed_start = row_kind == Some("event_msg")
            && kind == Some("item_completed")
            && str_at(&payload["item"], "type") == Some("UserMessage")
            && self.open.is_none();
        if explicit_start || typed_start {
            let id = announced
                .clone()
                .context("Missing explicit Codex turn identity")?;
            ensure!(
                self.open.is_none() && self.seen_turns.insert(id.clone()),
                "Ambiguous Codex turn boundary or repeated turn identity"
            );
            self.open = Some(Turn {
                id,
                thread_id: None,
                first_event: offset,
                started_at: time()?,
                closed: None,
                calls: Vec::new(),
            });
        }
        let terminal = if row_kind == Some("event_msg") {
            match kind {
                Some("task_complete" | "turn_complete" | "turn_completed") => Some("completed"),
                Some("turn_aborted") => Some("aborted"),
                _ => None,
            }
        } else {
            None
        };
        let Some(turn) = self.open.as_mut() else {
            ensure!(
                picked.is_empty() && terminal.is_none(),
                "Codex evidence or completion without an explicit turn"
            );
            return Ok(());
        };
        if let Some(id) = thread_id {
            ensure!(
                turn.thread_id.as_deref().is_none_or(|thread| thread == id),
                "A Codex turn mixes different thread identities"
            );
            turn.thread_id = Some(id.into());
        }
        ensure!(
            announced.as_ref().is_none_or(|id| id == &turn.id)
                && picked.iter().all(|observation| observation.turn == turn.id),
            "Codex evidence does not belong to its explicit turn"
        );
        if !picked.is_empty() {
            ensure!(
                (offset > turn.first_event || picked[0].kind == Kind::Prompt)
                    && !(pending_before && picked[0].kind == Kind::Prompt),
                "A verified Codex turn must start with a visible prompt"
            );
            // On legacy rollouts, line numbers may shift after a copied header.
            // Retain the selected call id as part of the proof, not the offset.
            let call = (row_kind == Some("response_item") && kind == Some("function_call_output"))
                .then(|| str_at(payload, "call_id"))
                .flatten()
                .map(|id| digest(id.as_bytes()));
            turn.calls.extend(picked.iter().map(|_| call.clone()));
        }
        if let Some(kind) = terminal {
            ensure!(
                announced.as_ref() == Some(&turn.id) && !turn.calls.is_empty() && !pending_before,
                "Unclosed or incomplete Codex turn cannot establish lineage"
            );
            let end_ordinal = ordinal(row, "ordinal")?
                .map(|value| value.checked_add(1).context("Codex ordinal overflow"))
                .transpose()?;
            let at = time()?;
            ensure!(
                at >= turn.started_at,
                "Reversed Codex turn boundary timestamps"
            );
            let mut closed = self.open.take().expect("explicit turn is open");
            closed.closed = Some(Completion {
                at,
                kind,
                end_ordinal,
            });
            self.turns.push(closed);
        }
        Ok(())
    }
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Stamp {
    turn_id: String,
    fingerprint: String,
    end_ordinal: Option<i64>,
    event_ids: Vec<String>,
}

struct Receipt {
    binding: String,
    turns: Vec<Stamp>,
}

impl Turn {
    fn events<'a>(&self, events: &'a [Event]) -> Result<&'a [Event]> {
        events
            .get(self.first_event..self.first_event + self.calls.len())
            .context("Codex turn evidence is outside the transcript")
    }

    fn stamp(&self, events: &[Event]) -> Result<Option<Stamp>> {
        let events = self.events(events)?;
        let Some(closed) = &self.closed else {
            return Ok(None);
        };
        // Redacted content can compare equal after masking different values.
        // Never accept it as exact inheritance or persist a digest of raw secrets.
        let lossy = |state| {
            matches!(
                state,
                StreamState::TailOnly | StreamState::Truncated | StreamState::OmittedNonUtf8
            )
        };
        if events.iter().any(|e| {
            e.evidence.redacted
                || e.evidence.text_state.is_some_and(lossy)
                || lossy(e.evidence.stdout_state)
                || lossy(e.evidence.stderr_state)
        }) {
            return Ok(None);
        }
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(
            "trusticanum-codex-turn-v1",
            &self.id,
            self.started_at,
            closed.at,
            closed.kind,
        ))?);
        let mut event_ids = Vec::with_capacity(events.len());
        for (event, call) in events.iter().zip(&self.calls) {
            let h = &event.header;
            let source_id = (!h.source_id.starts_with("line:")).then_some(&h.source_id);
            hash.update(serde_json::to_vec(&(
                h.kind,
                h.occurred_at_ms,
                source_id,
                call,
                &event.evidence,
            ))?);
            event_ids.push(h.event_id.clone());
        }
        Ok(Some(Stamp {
            turn_id: self.id.clone(),
            fingerprint: format!("{:x}", hash.finalize()),
            end_ordinal: closed.end_ordinal,
            event_ids,
        }))
    }
}

pub(super) struct Plan {
    session: String,
    project: String,
    device: String,
    binding: String,
    attest: Vec<Stamp>,
    inherited: Vec<Stamp>,
    suffix_ids: BTreeSet<String>,
    pub(super) fork: Option<Fork>,
}

impl Plan {
    pub(super) fn prepare(
        db: &Connection,
        session: &AssistantSession<'_>,
        mut layout: Layout,
        events: &[Event],
    ) -> Result<Self> {
        let mut plan = Self {
            session: session.session.into(),
            project: session.project.into(),
            device: session.device.into(),
            binding: "standalone".into(),
            attest: Vec::new(),
            inherited: Vec::new(),
            suffix_ids: BTreeSet::new(),
            fork: None,
        };
        if let Some(tail) = layout.open.take() {
            layout.turns.push(tail);
        }
        if let Some(parent) = layout.parent {
            plan.prove(db, &parent, &layout.turns, events)?;
        } else if layout.valid {
            for turn in layout.turns {
                let Some(stamp) = turn.stamp(events)? else {
                    break;
                };
                plan.attest.push(stamp);
            }
        }
        plan.recheck(db)?;
        Ok(plan)
    }

    fn prove(
        &mut self,
        db: &Connection,
        parent: &Parent,
        turns: &[Turn],
        events: &[Event],
    ) -> Result<()> {
        let receipt = self.load(db, &parent.session_id)?
            .filter(|r| r.binding == "standalone")
            .context("Review and apply the standalone Codex parent in the same project and on this device before importing its fork")?;
        let mut matched = 0;
        for (turn, saved) in turns.iter().zip(receipt.turns) {
            let Some(found) = turn.stamp(events)? else {
                break;
            };
            if found.turn_id != saved.turn_id || found.fingerprint != saved.fingerprint {
                break;
            }
            ensure!(
                saved.event_ids.len() == found.event_ids.len(),
                "Codex inherited turn is incomplete"
            );
            matched += found.event_ids.len();
            self.inherited.push(saved);
        }
        let last = self.inherited.last().context(
            "Cannot prove a copied prefix of complete Codex parent turns; no transcript was imported",
        )?;
        ensure!(
            parent.original_cutoff.is_none() || parent.original_cutoff == last.end_ordinal,
            "The declared Codex fork boundary differs from the verified parent prefix"
        );
        let suffix = &turns[self.inherited.len()..];
        ensure!(
            suffix
                .first()
                .is_some_and(|t| t.first_event == matched && !t.calls.is_empty())
                && suffix.iter().map(|t| t.calls.len()).sum::<usize>() + matched == events.len(),
            "A Codex fork must start its own visible prompt in a new explicit turn after the inherited prefix"
        );
        ensure!(
            suffix.iter().all(|turn| turn
                .thread_id
                .as_deref()
                .is_none_or(|id| id == self.session)),
            "The divergent Codex history has the wrong thread identity"
        );
        self.suffix_ids = suffix.iter().map(|turn| turn.id.clone()).collect();
        let prefix: Vec<_> = self
            .inherited
            .iter()
            .map(|stamp| &stamp.fingerprint)
            .collect();
        self.binding = digest(&serde_json::to_vec(&(&parent.session_id, prefix))?);
        self.fork = Some(Fork {
            parent_session_id: parent.session_id.clone(),
            inherited_turns: self.inherited.len(),
            inherited_events: matched,
            last_inherited_evidence: format!(
                "event:{}",
                last.event_ids
                    .last()
                    .context("The inherited turn has no evidence")?
            ),
        });
        Ok(())
    }

    // Only the active local authoring device can prove inheritance. Ordinary
    // archive export/import and HTTPS sync do not enroll ancestry.
    fn load(&self, db: &Connection, session: &str) -> Result<Option<Receipt>> {
        if !has_table(db, RECEIPTS)? {
            return Ok(None);
        }
        db.query_row(
            "SELECT binding, project_id, turns FROM codex_transcript_receipts WHERE device_id=?1 AND session_id=?2",
            params![self.device, session],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        )
        .optional()?
        .map(|(binding, project, raw)| {
            ensure!(project == self.project, "Codex import provenance is outside this project");
            Ok(Receipt { binding, turns: serde_json::from_str(&raw)? })
        })
        .transpose()
    }

    pub(super) fn recheck(&self, db: &Connection) -> Result<()> {
        if let Some(previous) = self.load(db, &self.session)? {
            ensure!(
                previous.binding == self.binding,
                "The retained Codex session has different ancestry"
            );
        } else if self.fork.is_some() {
            let recorded = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE project_id=?1
                    AND json_extract(header,'$.device_id')=?2
                    AND json_extract(header,'$.session_id')=?3
                    AND json_extract(header,'$.source')='codex_transcript')",
                params![self.project, self.device, self.session],
                |r| r.get::<_, bool>(0),
            )?;
            ensure!(
                !recorded,
                "Cannot label an already imported Codex session as a new fork"
            );
        }
        let Some(fork) = &self.fork else {
            return Ok(());
        };
        let current = self
            .load(db, &fork.parent_session_id)?
            .context("Codex parent provenance is no longer available")?;
        ensure!(
            current.binding == "standalone" && current.turns.starts_with(&self.inherited),
            "Codex lineage changed since the preview"
        );
        let mut statement = db.prepare(
            "SELECT event_id,json_extract(header,'$.turn_id') FROM events
             WHERE project_id=?1 AND json_extract(header,'$.device_id')=?2
                AND json_extract(header,'$.session_id')=?3
                AND json_extract(header,'$.source')='codex_transcript'
             ORDER BY json_extract(header,'$.source_sequence'),seq LIMIT ?4",
        )?;
        let mut actual = statement.query(params![
            self.project,
            self.device,
            fork.parent_session_id,
            super::MAX_EVENTS as i64 + 1
        ])?;
        let mut inherited_turns = BTreeSet::new();
        for saved in &self.inherited {
            inherited_turns.insert(saved.turn_id.as_str());
            for id in &saved.event_ids {
                let row = actual
                    .next()?
                    .context("Codex inherited evidence is no longer available")?;
                ensure!(
                    row.get_ref(0)?.as_str()? == id && row.get_ref(1)?.as_str()? == saved.turn_id,
                    "The retained Codex parent no longer has the exact inherited prefix"
                );
            }
        }
        let mut count = fork.inherited_events;
        while let Some(row) = actual.next()? {
            count += 1;
            let turn = row.get_ref(1)?.as_str()?;
            ensure!(
                count <= super::MAX_EVENTS
                    && !inherited_turns.contains(turn)
                    && !self.suffix_ids.contains(turn),
                "The divergent Codex history overlaps a retained parent turn, or its proof exceeds the import limit"
            );
        }
        Ok(())
    }

    pub(super) fn new_complete_turns(&self, db: &Connection) -> Result<usize> {
        let Some(old) = self.load(db, &self.session)? else {
            return Ok(self.attest.len());
        };
        ensure!(
            self.attest.iter().zip(&old.turns).all(|(a, b)| a == b),
            "Codex complete-turn proof conflicts with an earlier import"
        );
        Ok(self.attest.len().saturating_sub(old.turns.len()))
    }

    pub(super) fn remember(&self, db: &Connection) -> Result<()> {
        db.execute_batch(SCHEMA)?;
        let additional = self.new_complete_turns(db)?;
        db.execute(
            "INSERT INTO codex_transcript_receipts(device_id,session_id,project_id,binding,turns)
             VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(device_id,session_id) DO UPDATE SET turns=excluded.turns WHERE ?6>0",
            params![
                self.device,
                self.session,
                self.project,
                self.binding,
                serde_json::to_string(&self.attest)?,
                additional as i64
            ],
        )?;
        Ok(())
    }
}
