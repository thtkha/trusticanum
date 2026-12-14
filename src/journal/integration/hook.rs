use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::{DEVICE_MARKER, Journal};
use crate::journal::{CodexObservation, Kind, MAX_STREAM_BYTES};

pub(super) const MAX_HOOK_BYTES: u64 = (12 * MAX_STREAM_BYTES + 64 * 1024) as u64;

pub(super) fn bounded(reader: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "input exceeds the size limit");
    Ok(data)
}

#[derive(Deserialize)]
struct CommandInput {
    command: String,
}

// The allowlist intentionally omits transcript_path, configuration, injected
// context, model internals, and descriptions of why permission was requested.
#[derive(Deserialize)]
struct WireEvent {
    hook_event_name: String,
    cwd: PathBuf,
    workspace_cwd: Option<PathBuf>,
    session_id: String,
    turn_id: String,
    prompt: Option<String>,
    last_assistant_message: Option<String>,
    tool_name: Option<String>,
    tool_use_id: Option<String>,
    tool_input: Option<CommandInput>,
    tool_response: Option<Value>,
    #[serde(default)]
    tool_target_is_remote: bool,
}

fn observation(data: &[u8], journal: &mut Journal) -> Result<Option<CodexObservation>> {
    let wire: WireEvent =
        serde_json::from_slice(data).context("unrecognized Codex hook payload")?;
    if wire.tool_target_is_remote {
        // A later assistant message can repeat the remote tool output.
        journal.skip_codex_turn(&wire.session_id, &wire.turn_id)?;
        return Ok(None);
    }
    let (kind, source_id, text, tool, output) = match wire.hook_event_name.as_str() {
        "UserPromptSubmit" => (
            Kind::Prompt,
            format!("prompt:{}", wire.turn_id),
            Some(wire.prompt.context("prompt unavailable")?),
            None,
            None,
        ),
        "Stop" => (
            Kind::Reply,
            format!("stop:{}", wire.turn_id),
            wire.last_assistant_message,
            None,
            None,
        ),
        "Interrupt" => (
            Kind::Interruption,
            format!("interrupt:{}", wire.turn_id),
            None,
            None,
            None,
        ),
        "PostToolUse" => {
            let tool = wire.tool_name.context("tool information unavailable")?;
            let kind = match tool.as_str() {
                "Bash" => Kind::Command,
                "apply_patch" => Kind::Patch,
                _ => return Ok(None),
            };
            let Some(Value::String(output)) = wire.tool_response else {
                bail!("tool output unavailable or unsupported");
            };
            let command = wire.tool_input.context("tool input unavailable")?.command;
            let id = wire
                .tool_use_id
                .filter(|id| !id.is_empty())
                .context("tool identity unavailable")?;
            let source_id = format!("tool:{id}");
            (kind, source_id, Some(command), Some(tool), Some(output))
        }
        _ => return Ok(None),
    };
    ensure!(
        wire.cwd.is_absolute() && wire.workspace_cwd.as_ref().is_none_or(|p| p.is_absolute()),
        "absolute Codex working directory unavailable"
    );
    ensure!(
        !wire.session_id.is_empty() && !wire.turn_id.is_empty(),
        "Codex identity unavailable"
    );
    Ok(Some(CodexObservation {
        cwd: wire.cwd,
        workspace_cwd: wire.workspace_cwd,
        session_id: wire.session_id,
        turn_id: wire.turn_id,
        source_id,
        kind,
        text,
        tool,
        output,
    }))
}

/// Never emit hook-visible context, feedback, or even a diagnostic containing
/// source text. Policy/validation failures are tracked by the local journal.
pub fn hook(dir: &Path) {
    // Consume a whole bounded message from Codex before returning success
    // even if recording is disabled; an early close can break its stdin write.
    let data = bounded(io::stdin().lock(), MAX_HOOK_BYTES);
    let Ok(mut journal) = Journal::open(dir) else {
        return;
    };
    // A trusted definition for an old journal is not consent for a new journal
    // that happens to occupy the same state directory.
    let device_marker = std::env::var_os(DEVICE_MARKER);
    if device_marker
        .as_deref()
        .is_some_and(|device| device != journal.device_id())
    {
        return;
    }
    if journal.codex_enabled().ok() != Some(true) {
        return;
    }
    match data.and_then(|data| observation(&data, &mut journal)) {
        Ok(Some(event)) => {
            if journal
                .capture_codex_observation(event, device_marker.as_deref())
                .is_ok()
            {
                journal.resume_after_capture();
            }
        }
        Ok(None) => {}
        Err(_) => {
            let _ = journal.note_gap();
        }
    }
}
