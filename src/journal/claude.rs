//! Conservative live capture. Claude hooks don't supply a turn identifier; bind
//! only a verified fresh session, observed prompt and pre/post tool pair.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::Value;

use super::assistant::{AssistantSession, Observation, coverage, known_receiver};
use super::capture::{Redactor, active_revision, approved_route, now_ms};
use super::{Evidence, Journal, Kind, Source, StreamState, digest, ensure_workspace, has_table};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS claude_settings (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1),
        enabled INTEGER NOT NULL DEFAULT 0,
        last_event_ms INTEGER
    );
    INSERT OR IGNORE INTO claude_settings(singleton) VALUES(1);
    CREATE TABLE IF NOT EXISTS claude_sessions (
        binding TEXT PRIMARY KEY NOT NULL,
        project_id TEXT NOT NULL,
        revision INTEGER NOT NULL,
        turn_id TEXT,
        touched_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS claude_pending_tools (
        binding TEXT NOT NULL REFERENCES claude_sessions(binding) ON DELETE CASCADE,
        tool_id TEXT NOT NULL,
        PRIMARY KEY(binding, tool_id)
    );";

// Keep only the fields used for routing or evidence; never read transcript_path
// or store arbitrary tool, context, model or configuration objects.
#[derive(Deserialize)]
pub(super) struct HookInput {
    hook_event_name: String,
    session_id: String,
    cwd: PathBuf,
    source: Option<String>,
    directory: Option<PathBuf>,
    new_cwd: Option<PathBuf>,
    agent_id: Option<String>,
    agent_type: Option<String>,
    prompt: Option<String>,
    last_assistant_message: Option<String>,
    tool_name: Option<String>,
    tool_use_id: Option<String>,
    tool_input: Option<Command>,
    tool_response: Option<Value>,
    error: Option<String>,
    stop_hook_active: Option<bool>,
}

#[derive(Deserialize)]
struct Command {
    command: String,
    #[serde(default)]
    run_in_background: bool,
}

impl Journal {
    pub fn claude_enabled(&self) -> Result<bool> {
        if !has_table(&self.db, "claude_settings")? {
            return Ok(false);
        }
        enabled(&self.db)
    }

    pub fn set_claude_enabled(&self, enable: bool) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        ensure!(
            !enable || !known_receiver(&tx)?,
            "Enable assistant capture on a device, not on the workspace receiver"
        );
        tx.execute_batch(SCHEMA)?;
        if tx.execute(
            "UPDATE claude_settings SET enabled=?1 WHERE enabled != ?1",
            [enable],
        )? != 0
        {
            tx.execute("DELETE FROM claude_sessions", [])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Settings changes don't count as observations.
    pub(super) fn clear_claude_observation(&self) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(
            "UPDATE claude_settings SET last_event_ms=NULL;
             DELETE FROM claude_sessions;",
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn last_claude_event_ms(&self) -> Result<Option<i64>> {
        if !has_table(&self.db, "claude_settings")? {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row("SELECT last_event_ms FROM claude_settings", [], |r| {
                r.get(0)
            })?)
    }

    pub(super) fn note_claude_gap(&self) -> Result<()> {
        // Can't route malformed input to one session. Fail closed for all
        // open Claude sessions without invalidating active Codex turns.
        let tx = self.db.unchecked_transaction()?;
        if enabled(&tx)? {
            tx.execute("DELETE FROM claude_sessions", [])?;
            count_gap(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(super) fn capture_claude(&mut self, input: HookInput) -> Result<bool> {
        // Exclude custom agents/subagents. No event may bind a subagent tail to
        // a main-conversation prompt (Claude reports their agent ID/type).
        if input.agent_id.is_some() || input.agent_type.is_some() {
            return Ok(false);
        }
        super::validate_id(&input.session_id)?;
        let binding = digest(input.session_id.as_bytes());
        let result = self.record_claude(input, &binding);
        if result.is_err() {
            let tx = self.db.unchecked_transaction()?;
            if tx.execute("DELETE FROM claude_sessions WHERE binding=?1", [&binding])? > 0 {
                count_gap(&tx)?;
            }
            tx.commit()?;
        }
        result
    }

    fn record_claude(&mut self, input: HookInput, binding: &str) -> Result<bool> {
        let workspace = &self.workspace_id;
        let device = &self.device_id;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_workspace(&tx, workspace)?;
        if !enabled(&tx)? || known_receiver(&tx)? {
            return Ok(false);
        }
        // A resumed/forked conversation may contain activity that was never
        // approved, or activity from another folder. Never reopen it.
        match input.hook_event_name.as_str() {
            "SessionEnd" => {
                tx.execute("DELETE FROM claude_sessions WHERE binding=?1", [binding])?;
                tx.commit()?;
                return Ok(false);
            }
            "SessionStart" if input.source.as_deref() == Some("compact") => return Ok(false),
            "SessionStart" if !matches!(input.source.as_deref(), Some("startup" | "clear")) => {
                tx.execute("DELETE FROM claude_sessions WHERE binding=?1", [binding])?;
                tx.commit()?;
                return Ok(false);
            }
            _ => {}
        }
        let revision = active_revision(&tx)?;
        let project = approved_route(&tx, &checked_directory(&input.cwd)?)?;
        let at = now_ms()?;
        if input.hook_event_name == "SessionStart" {
            // Stale DB-local IDs carry no evidence and need not live forever.
            tx.execute(
                "DELETE FROM claude_sessions WHERE revision!=?1 OR touched_ms < ?2",
                params![revision, at.saturating_sub(7 * 24 * 60 * 60 * 1000)],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO claude_sessions(binding,project_id,revision,touched_ms)
                 VALUES(?1,?2,?3,?4)",
                params![binding, project, revision, at],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        let state: Option<(String, i64, Option<String>)> = tx
            .query_row(
                "SELECT project_id,revision,turn_id FROM claude_sessions WHERE binding=?1",
                [binding],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((bound_project, bound_revision, turn)) = state else {
            return Ok(false);
        };
        ensure!(
            project == bound_project && revision == bound_revision,
            "Claude session crossed a project boundary or capture policy changed"
        );
        if matches!(
            input.hook_event_name.as_str(),
            "DirectoryAdded" | "CwdChanged"
        ) {
            let other = input
                .directory
                .as_deref()
                .or(input.new_cwd.as_deref())
                .context("Claude directory change is not routable")?;
            ensure!(
                approved_route(&tx, &checked_directory(other)?)? == project,
                "Claude session changed to a different project or unapproved directory"
            );
            return Ok(false);
        }

        let event_kind = input.hook_event_name.as_str();
        let mut close_turn = false;
        let observation = if event_kind == "UserPromptSubmit" {
            ensure!(
                turn.is_none(),
                "overlapping or incomplete Claude turns; start a fresh session"
            );
            let turn: String =
                tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
            tx.execute(
                "UPDATE claude_sessions SET turn_id=?1,touched_ms=?2 WHERE binding=?3",
                params![turn, at, binding],
            )?;
            text_observation(
                Kind::Prompt,
                format!("prompt:{turn}"),
                turn,
                Some(input.prompt.context("Claude prompt unavailable")?),
            )
        } else {
            let Some(turn) = turn else {
                return Ok(false);
            };
            match event_kind {
                "PreToolUse" => {
                    if let Some((id, _)) = tool_input(&input)? {
                        // Pending state is durable too, even if the command
                        // never reaches PostToolUse. Keep the ID unchanged or
                        // refuse it, rather than altering the correlation key.
                        Redactor::load(&self.redact_env)?.check(&id)?;
                        tx.execute(
                            "INSERT OR IGNORE INTO claude_pending_tools(binding,tool_id)
                             VALUES(?1,?2)",
                            params![binding, id],
                        )?;
                        tx.commit()?;
                    }
                    return Ok(false);
                }
                "PostToolUse" | "PostToolUseFailure" => {
                    let Some((id, command)) = tool_input(&input)? else {
                        return Ok(false);
                    };
                    if tx.execute(
                        "DELETE FROM claude_pending_tools WHERE binding=?1 AND tool_id=?2",
                        params![binding, id],
                    )? == 0
                    {
                        // Delayed background work, a cancelled call, a duplicate
                        // notification or a tool from a preceding turn.
                        return Ok(false);
                    }
                    tool_observation(&input, id, command, turn)
                }
                "Stop" if input.stop_hook_active != Some(true) => {
                    close_turn = true;
                    text_observation(
                        Kind::Reply,
                        format!("stop:{turn}"),
                        turn,
                        input.last_assistant_message,
                    )
                }
                "StopFailure" | "Interrupt" => {
                    close_turn = true;
                    // Retain a known category, never API error detail (which
                    // may include credential or private endpoint metadata).
                    let category = match input.error.as_deref() {
                        Some(
                            kind @ ("rate_limit"
                            | "authentication_failed"
                            | "oauth_org_not_allowed"
                            | "account_on_hold"
                            | "billing_error"
                            | "invalid_request"
                            | "model_not_found"
                            | "server_error"
                            | "max_output_tokens"
                            | "cloud_credential_error"
                            | "unknown"),
                        ) if event_kind == "StopFailure" => {
                            Some(format!("Claude Code API error: {kind}"))
                        }
                        _ => None,
                    };
                    text_observation(
                        Kind::Interruption,
                        format!("interrupt:{turn}"),
                        turn,
                        category,
                    )
                }
                _ => return Ok(false),
            }
        };
        let session = AssistantSession {
            workspace,
            device,
            project: &project,
            session: &input.session_id,
            source: Source::Claude,
        };
        let mut event = session.event(observation, at, &Redactor::load(&self.redact_env)?)?;
        let receipt = super::insert(&tx, &mut event, true)?;
        if receipt.inserted {
            super::remote::enqueue(&tx, &receipt.event_id)?;
            tx.execute(
                "UPDATE claude_settings SET last_event_ms=?1 WHERE singleton=1",
                [at],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO local_activity(project_id,observed_at_ms) VALUES(?1,?2)",
                params![project, at],
            )?;
        }
        if close_turn {
            tx.execute(
                "DELETE FROM claude_pending_tools WHERE binding=?1",
                [binding],
            )?;
            tx.execute(
                "UPDATE claude_sessions SET turn_id=NULL,touched_ms=?1 WHERE binding=?2",
                params![at, binding],
            )?;
        }
        tx.commit()?;
        Ok(receipt.inserted)
    }
}

fn enabled(db: &Connection) -> Result<bool> {
    Ok(db.query_row("SELECT enabled FROM claude_settings", [], |r| r.get(0))?)
}

fn count_gap(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE device SET capture_gaps=capture_gaps+1,last_gap_ms=?1",
        [now_ms()?],
    )?;
    Ok(())
}

fn checked_directory(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute(),
        "Claude working directory is not absolute"
    );
    let path = path.canonicalize()?;
    ensure!(path.is_dir(), "Claude working directory is unavailable");
    Ok(path)
}

fn text_observation(kind: Kind, id: String, turn: String, text: Option<String>) -> Observation {
    Observation {
        kind,
        id,
        turn,
        occurred_at_ms: None,
        sequence: None,
        evidence: Evidence {
            text_state: text.as_deref().map(|s| coverage(s, StreamState::Complete)),
            text,
            stdout_state: StreamState::Unavailable,
            stderr_state: StreamState::Unavailable,
            ..Default::default()
        },
    }
}

fn tool_input(input: &HookInput) -> Result<Option<(String, String)>> {
    if input.tool_name.as_deref() != Some("Bash") {
        return Ok(None);
    }
    let command = input
        .tool_input
        .as_ref()
        .context("missing Claude Bash input")?;
    if command.run_in_background {
        return Ok(None);
    }
    let id = input
        .tool_use_id
        .as_deref()
        .context("missing Claude tool identity")?;
    super::validate_id(id)?;
    Ok(Some((id.into(), command.command.clone())))
}

fn tool_observation(input: &HookInput, id: String, command: String, turn: String) -> Observation {
    let failed = input.hook_event_name == "PostToolUseFailure";
    let mut observation = text_observation(
        Kind::Command,
        format!("tool:{}", digest(id.as_bytes())),
        turn,
        Some(command),
    );
    let evidence = &mut observation.evidence;
    evidence.tool = Some("Bash".into());
    evidence.tool_reported_error = failed;
    let response = input.tool_response.as_ref();
    let combined = if failed {
        input.error.as_deref()
    } else {
        response.and_then(Value::as_str)
    };
    if let Some(text) = combined {
        evidence.stdout_state = coverage(text, StreamState::SourceBounded);
        evidence.stdout = text.into();
        evidence.combined_output = true;
    } else if !failed && let Some(object) = response.and_then(Value::as_object)
        // Ignore non-text payloads, and never follow a path to spilled output.
        && object.get("isImage").and_then(Value::as_bool) != Some(true)
    {
        if let Some(text) = object.get("stdout").and_then(Value::as_str) {
            evidence.stdout_state = coverage(text, StreamState::SourceBounded);
            evidence.stdout = text.into();
        }
        if let Some(text) = object.get("stderr").and_then(Value::as_str) {
            evidence.stderr_state = coverage(text, StreamState::SourceBounded);
            evidence.stderr = text.into();
        }
    }
    observation
}
