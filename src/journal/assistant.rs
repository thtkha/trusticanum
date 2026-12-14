use anyhow::Result;
use rusqlite::Connection;

use super::capture::Redactor;
use super::{Event, Evidence, Header, Kind, MAX_STREAM_BYTES, Source, StreamState};

/// Build one validated observation without relying on process semantics or
/// keeping provider-specific envelope fields, arbitrary JSON, or transcript paths.
pub(super) struct Observation {
    pub turn: String,
    pub id: String,
    pub kind: Kind,
    pub sequence: Option<i64>,
    pub occurred_at_ms: Option<i64>,
    pub evidence: Evidence,
}

pub(super) struct AssistantSession<'a> {
    pub workspace: &'a str,
    pub device: &'a str,
    pub project: &'a str,
    pub session: &'a str,
    pub source: Source,
}

impl AssistantSession<'_> {
    pub fn event(
        &self,
        observation: Observation,
        observed_at_ms: i64,
        redactor: &Redactor,
    ) -> Result<Event> {
        let mut header = Header {
            event_id: String::new(),
            workspace_id: self.workspace.into(),
            project_id: self.project.into(),
            device_id: self.device.into(),
            session_id: self.session.into(),
            turn_id: Some(observation.turn),
            kind: observation.kind,
            actor: Some(
                if observation.kind == Kind::Prompt {
                    if self.source.is_transcript() {
                        "transcript-user"
                    } else {
                        "user"
                    }
                } else if matches!(self.source, Source::Claude | Source::ClaudeTranscript) {
                    "claude"
                } else {
                    "codex"
                }
                .into(),
            ),
            source: self.source,
            source_id: observation.id,
            source_sequence: observation.sequence,
            started_at_ms: None,
            occurred_at_ms: observation.occurred_at_ms,
            observed_at_ms,
        };
        header.event_id = header.identity()?;
        let mut evidence = observation.evidence;
        redactor.redact_evidence(&mut evidence);
        let event = Event { header, evidence };
        event.header.validate()?;
        event.evidence.validate(&event.header)?;
        redactor.check_event(&event)?;
        Ok(event)
    }
}

pub(super) fn coverage(text: &str, normal: StreamState) -> StreamState {
    if text.len() > MAX_STREAM_BYTES {
        StreamState::TailOnly
    } else {
        normal
    }
}

pub(super) fn known_receiver(db: &Connection) -> Result<bool> {
    Ok(super::has_table(db, "https_access")?
        || super::has_table(db, "backup_destinations")?
        || super::has_table(db, "grants")?
            && db.query_row("SELECT EXISTS(SELECT 1 FROM grants)", [], |r| r.get(0))?)
}
