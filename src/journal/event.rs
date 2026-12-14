use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::library::digest;

/// Limits are applied independently, never by silently cutting off a log line.
pub const MAX_STREAM_BYTES: usize = 4 * 1024 * 1024;
const MAX_ARGV_JSON_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Run,
    Record,
    Codex,
    Claude,
    CodexTranscript,
    ClaudeTranscript,
}

impl Source {
    pub fn is_assistant(self) -> bool {
        matches!(
            self,
            Self::Codex | Self::Claude | Self::CodexTranscript | Self::ClaudeTranscript
        )
    }

    pub fn is_transcript(self) -> bool {
        matches!(self, Self::CodexTranscript | Self::ClaudeTranscript)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Command,
    Prompt,
    Reply,
    Patch,
    Tool,
    Interruption,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub event_id: String,
    pub workspace_id: String,
    pub project_id: String,
    pub device_id: String,
    pub session_id: String,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub kind: Kind,
    pub actor: Option<String>,
    pub source: Source,
    pub source_id: String,
    pub source_sequence: Option<i64>,
    pub started_at_ms: Option<i64>,
    pub occurred_at_ms: Option<i64>,
    pub observed_at_ms: i64,
}

impl Header {
    // Neither output nor the mutable project route is an occurrence ID. A retry
    // after relinking must find the original binding and conflict, never be
    // accepted as a fresh event in a different project.
    pub(super) fn identity(&self) -> Result<String> {
        Ok(digest(&serde_json::to_vec(&(
            "knowledge.command.v1",
            &self.workspace_id,
            &self.device_id,
            self.source,
            &self.session_id,
            &self.source_id,
        ))?))
    }

    pub(super) fn validate(&self) -> Result<()> {
        for id in [
            &self.workspace_id,
            &self.project_id,
            &self.session_id,
            &self.source_id,
        ] {
            validate_id(id)?;
        }
        if let Some(actor) = &self.actor {
            validate_id(actor)?;
        }
        if let Some(turn) = &self.turn_id {
            validate_id(turn)?;
        }
        ensure!(
            self.source.is_assistant() == self.turn_id.is_some(),
            "invalid turn provenance"
        );
        ensure!(
            self.kind == Kind::Command || self.source.is_assistant(),
            "invalid event kind"
        );
        ensure!(
            !self.source.is_transcript()
                || self.occurred_at_ms.is_some() && self.source_sequence.is_some(),
            "transcript evidence must include its source timestamp and order"
        );
        ensure!(
            self.device_id.len() == 32 && self.device_id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid device ID"
        );
        ensure!(self.event_id == self.identity()?, "event identity mismatch");
        ensure!(
            self.source_sequence.is_none_or(|n| n >= 0)
                && self.started_at_ms.is_none_or(|n| n >= 0)
                && self.occurred_at_ms.is_none_or(|n| n >= 0)
                && self.observed_at_ms >= 0,
            "source sequence and timestamps must be nonnegative"
        );
        Ok(())
    }
}

pub(crate) fn validate_id(id: &str) -> Result<()> {
    ensure!(
        (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)),
        "IDs must be 1–128 ASCII letters, numbers, '.', '_', ':' or '-'"
    );
    Ok(())
}

pub fn validate_argv(argv: &[String]) -> Result<()> {
    ensure!(
        argv.first().is_some_and(|s| !s.is_empty())
            && !argv.iter().any(|arg| arg.contains('\0'))
            && serde_json::to_vec(argv)?.len() <= MAX_ARGV_JSON_BYTES,
        "expected command arguments without NULs, up to 16 KiB encoded"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamState {
    #[default]
    Complete,
    Truncated,
    SourceBounded,
    Unavailable,
    TailOnly,
    OmittedNonUtf8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub argv: Vec<String>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub spawn_error: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_bytes: Option<u64>,
    pub stderr_bytes: Option<u64>,
    pub stdout_state: StreamState,
    pub stderr_state: StreamState,
    pub redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_state: Option<StreamState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub combined_output: bool,
    /// The assistant exposed an error, not a measured operating-system exit code.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tool_reported_error: bool,
}

impl Evidence {
    pub(super) fn validate(&self, header: &Header) -> Result<()> {
        if header.source.is_assistant() {
            ensure!(
                self.argv.is_empty()
                    && self.exit_code.is_none()
                    && self.signal.is_none()
                    && self.spawn_error.is_none(),
                "assistant evidence does not attest a process exit status"
            );
            ensure!(
                self.text
                    .as_ref()
                    .is_none_or(|v| v.len() <= MAX_STREAM_BYTES)
                    && self.text.is_some() == self.text_state.is_some(),
                "invalid hook text"
            );
            if let Some(tool) = &self.tool {
                validate_id(tool)?;
            }
            ensure!(
                !self.tool_reported_error
                    || self.tool.is_some() && matches!(header.kind, Kind::Command | Kind::Tool),
                "an assistant-reported tool error must identify its tool"
            );
        } else {
            validate_argv(&self.argv)?;
            ensure!(
                self.text.is_none()
                    && self.tool.is_none()
                    && !self.combined_output
                    && !self.tool_reported_error
                    && self.text_state.is_none(),
                "unexpected tool metadata"
            );
            ensure!(
                matches!(
                    (self.exit_code, self.signal, self.spawn_error.as_deref()),
                    (Some(_), None, None)
                        | (None, Some(1..=127), None)
                        | (
                            None,
                            None,
                            Some(
                                "not_found"
                                    | "permission_denied"
                                    | "invalid_input"
                                    | "would_block"
                                    | "other"
                            )
                        )
                ),
                "expected one exit code, signal, or launch failure"
            );
        }
        for (text, state) in [
            (&self.stdout, self.stdout_state),
            (&self.stderr, self.stderr_state),
        ] {
            ensure!(
                text.len() <= MAX_STREAM_BYTES,
                "command output exceeds 4 MiB per stream"
            );
            ensure!(
                !matches!(
                    state,
                    StreamState::Unavailable | StreamState::OmittedNonUtf8
                ) || text.is_empty(),
                "omitted stream must be empty"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub header: Header,
    pub evidence: Evidence,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    #[serde(flatten)]
    pub header: Header,
    /// Bounded display only. Get the event by ID for complete arguments.
    pub argv_preview: Vec<String>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub spawn_error: Option<String>,
    pub stdout_state: StreamState,
    pub stderr_state: StreamState,
    pub redacted: bool,
    pub text_preview: Option<String>,
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tool_reported_error: bool,
    pub delivery: &'static str,
    /// Based on this occurrence's server receipt, never its device timestamp.
    pub backed_up: bool,
}

impl From<Event> for Summary {
    fn from(event: Event) -> Self {
        let Event { header, evidence } = event;
        // Keep argument boundaries; joining arguments can falsely reconstruct
        // secret phrases or make two different invocations look identical.
        let mut remaining = 160usize;
        let mut argv_preview = Vec::new();
        for mut arg in evidence.argv {
            if remaining == 0 {
                argv_preview.push("…".into());
                break;
            }
            if arg.len() > remaining {
                arg.truncate(arg.floor_char_boundary(remaining));
                arg.push('…');
                argv_preview.push(arg);
                break;
            }
            remaining = remaining.saturating_sub(arg.len() + 1);
            argv_preview.push(arg);
        }
        Self {
            header,
            argv_preview,
            exit_code: evidence.exit_code,
            signal: evidence.signal,
            spawn_error: evidence.spawn_error,
            stdout_state: evidence.stdout_state,
            stderr_state: evidence.stderr_state,
            redacted: evidence.redacted,
            text_preview: evidence
                .text
                .as_ref()
                .map(|text| text.chars().take(100).collect()),
            tool: evidence.tool,
            tool_reported_error: evidence.tool_reported_error,
            delivery: "local_only",
            backed_up: false,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub events: Vec<Summary>,
    pub next_before: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub event_id: String,
    pub inserted: bool,
    pub redacted: bool,
}
