//! Accept individual local hook observations, never a transcript or a directory scan.
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};

use super::capture::now_ms;
use super::{Evidence, Header, Journal, Kind, MAX_STREAM_BYTES, Origin, StreamState, digest};

pub struct CodexObservation {
    pub cwd: PathBuf,
    pub workspace_cwd: Option<PathBuf>,
    pub session_id: String,
    pub turn_id: String,
    pub source_id: String,
    pub kind: Kind,
    pub text: Option<String>,
    pub tool: Option<String>,
    pub output: Option<String>,
}

fn binding(session: &str, turn: &str) -> Result<String> {
    Ok(digest(&serde_json::to_vec(&(session, turn))?))
}

// A PostToolUse or Stop without the corresponding approved prompt could contain
// output from another project. Never reconstruct that missing context.
pub(super) fn bind_turn(db: &Connection, header: &Header, revision: i64) -> Result<()> {
    let key = binding(
        &header.session_id,
        header.turn_id.as_deref().context("missing turn")?,
    )?;
    let session = digest(header.session_id.as_bytes());
    if header.kind == Kind::Prompt {
        // A resumed conversation can quote earlier work even on a new turn.
        // Require a fresh conversation when switching projects.
        db.execute(
            "INSERT OR IGNORE INTO codex_sessions(binding,project_id) VALUES(?1,?2)",
            params![session, header.project_id],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO codex_turns(binding,project_id,revision) VALUES(?1,?2,?3)",
            params![key, header.project_id, revision],
        )?;
    }
    let approved: bool = db.query_row(
        "SELECT codex_enabled AND EXISTS(SELECT 1 FROM codex_turns
            WHERE binding=?1 AND project_id=?2 AND revision=?3 AND blocked=0)
            AND EXISTS(SELECT 1 FROM codex_sessions WHERE binding=?4 AND project_id=?2 AND blocked=0)
            FROM device",
        params![key, header.project_id, revision,session],
        |row| row.get(0),
    )?;
    ensure!(approved, "unapproved or interrupted Codex turn");
    Ok(())
}

fn coverage(text: &str, normal: StreamState) -> StreamState {
    if text.len() > MAX_STREAM_BYTES {
        StreamState::TailOnly
    } else {
        normal
    }
}

impl Journal {
    pub fn codex_enabled(&self) -> Result<bool> {
        if self.legacy {
            return Ok(false);
        }
        Ok(self
            .db
            .query_row("SELECT codex_enabled FROM device", [], |row| row.get(0))?)
    }

    pub fn set_codex_enabled(&self, enabled: bool) -> Result<()> {
        self.db.execute(
            "UPDATE device SET codex_enabled=?1,policy_revision=policy_revision+1 WHERE codex_enabled!=?1",
            [enabled])?;
        Ok(())
    }

    /// The hook payload could not even be routed. Count a gap without keeping
    /// any source data, and invalidate open turns rather than accepting a tail.
    pub fn note_gap(&self) -> Result<()> {
        self.db.execute(
            "UPDATE device SET capture_gaps=capture_gaps+1,last_gap_ms=?1,policy_revision=policy_revision+1
             WHERE codex_enabled=1", [now_ms()?])?;
        Ok(())
    }

    pub fn capture_codex(&mut self, input: CodexObservation) -> Result<()> {
        self.capture_codex_observation(input, None)
    }

    /// A matching marker identifies the origin as our managed hook command.
    /// It is not a credential and cannot attest to Codex's trust policy.
    pub(super) fn capture_codex_observation(
        &mut self,
        input: CodexObservation,
        device_marker: Option<&std::ffi::OsStr>,
    ) -> Result<()> {
        let from_managed_hook = device_marker.is_some();
        if device_marker.is_some_and(|marker| marker != self.device_id.as_str()) {
            return Ok(());
        }
        if !self.codex_enabled()? {
            return Ok(());
        }
        let key = binding(&input.session_id, &input.turn_id)?;
        let session = digest(input.session_id.as_bytes());
        if let Err(error) = self.record_observation(input, from_managed_hook) {
            self.block_turn(&session, &key)?;
            return Err(error);
        }
        Ok(())
    }

    pub fn skip_codex_turn(&mut self, session: &str, turn: &str) -> Result<()> {
        self.block_turn(&digest(session.as_bytes()), &binding(session, turn)?)
    }

    fn block_turn(&mut self, session: &str, key: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        // Suppressing one reply is not enough. Later turns can quote it.
        // Store no identifiers for a never-authorized conversation.
        tx.execute(
            "UPDATE codex_sessions SET blocked=1 WHERE binding=?1",
            [session],
        )?;
        tx.execute("UPDATE codex_turns SET blocked=1 WHERE binding=?1", [key])?;
        tx.execute(
            "UPDATE device SET capture_gaps=capture_gaps+1,last_gap_ms=?1 WHERE codex_enabled=1",
            [now_ms()?],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn record_observation(
        &mut self,
        input: CodexObservation,
        from_managed_hook: bool,
    ) -> Result<()> {
        let cwd = input.cwd.canonicalize()?;
        ensure!(cwd.is_dir(), "expected a local working directory");
        let capture = self.prepare(
            &cwd,
            Origin::Codex {
                source_id: input.source_id,
                turn_id: input.turn_id,
                kind: input.kind,
            },
            input.session_id,
            Some(
                if input.kind == Kind::Prompt {
                    "user"
                } else {
                    "codex"
                }
                .into(),
            ),
            &[],
        )?;
        let project = self.route(&cwd)?;
        if let Some(workspace) = input.workspace_cwd {
            ensure!(
                self.route(&workspace.canonicalize()?)? == project,
                "ambiguous Codex workspace"
            );
        }
        if input.kind == Kind::Patch {
            self.check_patch(
                &cwd,
                &project,
                input.text.as_deref().context("missing patch")?,
            )?;
        }
        let text_state = input
            .text
            .as_deref()
            .map(|text| coverage(text, StreamState::Complete));
        let stdout_state = input
            .output
            .as_deref()
            .map(|text| coverage(text, StreamState::SourceBounded))
            .unwrap_or(StreamState::Unavailable);
        self.finish_observation(
            capture,
            Evidence {
                text: input.text,
                text_state,
                tool: input.tool,
                combined_output: input.output.is_some(),
                stdout: input.output.unwrap_or_default(),
                stdout_state,
                stderr_state: StreamState::Unavailable,
                ..Default::default()
            },
            from_managed_hook,
        )?;
        Ok(())
    }

    // Inspect path markers only. A patch can reference a different project even
    // though its hook runs at the approved root. Fail closed on ambiguous paths.
    fn check_patch(&self, cwd: &Path, project: &str, patch: &str) -> Result<()> {
        let mut found = false;
        for line in patch.lines() {
            let Some(name) = [
                "*** Update File: ",
                "*** Add File: ",
                "*** Delete File: ",
                "*** Move to: ",
            ]
            .iter()
            .find_map(|prefix| line.trim_start().strip_prefix(prefix)) else {
                continue;
            };
            let path = cwd.join(name.trim());
            ensure!(
                !name.trim().is_empty() && !path.components().any(|c| c == Component::ParentDir),
                "ambiguous patch path"
            );
            // New files and removals may not exist at hook time. Check both the
            // lexical path and every existing ancestor; do not follow a link.
            ensure!(
                self.route(&path)? == project,
                "patch crosses project boundaries"
            );
            for parent in path.ancestors() {
                match std::fs::symlink_metadata(parent) {
                    Ok(meta) => ensure!(!meta.is_symlink(), "ambiguous patch path"),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                }
            }
            found = true;
        }
        ensure!(found, "unrecognized patch format");
        Ok(())
    }
}
