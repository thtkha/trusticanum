use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{
    Event, Evidence, Header, Journal, Kind, MAX_STREAM_BYTES, Receipt, Source, StreamState, insert,
    validate_argv, validate_id,
};

#[derive(Serialize)]
pub struct Route {
    pub path: PathBuf,
    /// None means this subtree is excluded, even under an approved root.
    pub project_id: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExclusionReview {
    pub device_id: String,
    pub path: PathBuf,
    pub project_folder: PathBuf,
    pub project_id: String,
}

pub enum Origin {
    Run,
    Codex {
        source_id: String,
        turn_id: String,
        kind: Kind,
    },
    Record {
        source_id: String,
        source_sequence: Option<i64>,
        occurred_at_ms: Option<i64>,
    },
}

/// An in-memory authorization, not a held SQLite lock. No command, output or
/// redaction value is staged to disk while an external process runs.
pub struct Capture {
    revision: i64,
    header: Header,
    argv: Vec<String>,
    redacted: bool,
    redactor: Redactor,
}

impl Capture {
    /// Keep a private lookbehind in the ring buffer so a configured literal
    /// crossing the retained tail boundary can be masked before clipping.
    pub fn stream_window(&self) -> usize {
        MAX_STREAM_BYTES + self.redactor.0.first().map_or(0, String::len) + 3
    }
}

pub(super) fn now_ms() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

pub(super) fn validate_names(names: &[String]) -> Result<()> {
    ensure!(
        names.len() <= 64
            && names.iter().all(|s| (1..=128).contains(&s.len())
                && s.bytes().enumerate().all(|(i, b)| b == b'_'
                    || b.is_ascii_alphabetic()
                    || (i > 0 && b.is_ascii_digit()))),
        "invalid redaction variable configuration"
    );
    Ok(())
}

pub(super) struct Redactor(Vec<String>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Coverage {
    Clear,
    Start,
    Inside,
}

/// Visit overlapping occurrences in ascending byte order. A literal and the
/// input are valid UTF-8, so any full byte match is on character boundaries.
fn visit_matches(input: &str, literal: &str, mut visit: impl FnMut(usize)) {
    let pattern = literal.as_bytes();
    let mut prefix = vec![0; pattern.len()];
    let mut matched = 0;
    for (i, &b) in pattern.iter().enumerate().skip(1) {
        while matched != 0 && b != pattern[matched] {
            matched = prefix[matched - 1];
        }
        matched += usize::from(b == pattern[matched]);
        prefix[i] = matched;
    }
    // Rust's string search is sufficient when a pattern cannot overlap itself.
    if matched == 0 {
        input.match_indices(literal).for_each(|(at, _)| visit(at));
        return;
    }
    matched = 0;
    for (i, b) in input.bytes().enumerate() {
        while matched != 0 && b != pattern[matched] {
            matched = prefix[matched - 1];
        }
        matched += usize::from(b == pattern[matched]);
        if matched == pattern.len() {
            visit(i + 1 - matched);
            matched = prefix[matched - 1];
        }
    }
}

impl Redactor {
    pub(super) fn load(names: &[String]) -> Result<Self> {
        let mut values = Vec::new();
        for name in names {
            let value = std::env::var(name).ok().filter(|v| !v.is_empty()).context(
                "capture refused: a required redaction variable is missing, empty or not UTF-8",
            )?;
            values.push(value);
        }
        values.sort_by_key(|s| std::cmp::Reverse(s.len()));
        values.dedup();
        Ok(Self(values))
    }

    pub(super) fn redact(&self, text: &mut String) -> bool {
        self.mask(text, false)
    }

    fn mask(&self, text: &mut String, keep_byte_positions: bool) -> bool {
        let mut coverage = None;
        for value in &self.0 {
            if !text.contains(value) {
                continue;
            }
            let marks = coverage.get_or_insert_with(|| vec![Coverage::Clear; text.len()]);
            let mut covered_until = 0;
            visit_matches(text, value, |at| {
                let end = at + value.len();
                if marks[at] == Coverage::Clear {
                    marks[at] = Coverage::Start;
                }
                // A match starting earlier can cover another literal's start.
                // Adjacent (non-overlapping) matches keep separate markers.
                marks[(at + 1).max(covered_until)..end].fill(Coverage::Inside);
                covered_until = end;
            });
        }
        let Some(marks) = coverage else { return false };
        let mut masked = String::with_capacity(text.len());
        let mut at = 0;
        while at < marks.len() {
            let start = at;
            at += 1;
            let rest = &marks[at..];
            let follow = if marks[start] == Coverage::Clear {
                Coverage::Clear
            } else {
                Coverage::Inside
            };
            at += rest.iter().take_while(|&&mark| mark == follow).count();
            if marks[start] == Coverage::Clear {
                masked.push_str(&text[start..at]);
            } else if keep_byte_positions {
                masked.extend(std::iter::repeat_n('*', at - start));
            } else {
                // Masking must never grow the output, even for short values.
                const MASK: &str = "[REDACTED]";
                masked.push_str(if at - start >= MASK.len() { MASK } else { "*" });
            }
        }
        *text = masked;
        true
    }

    pub(super) fn redact_stream(&self, text: &mut String, state: StreamState) -> bool {
        if state != StreamState::TailOnly || text.len() <= MAX_STREAM_BYTES {
            return self.redact(text);
        }
        // Preserve byte positions until the lookbehind has been discarded.
        // Shortening a match could otherwise expose part of an earlier secret.
        let changed = self.mask(text, true);
        let cut = text.ceil_char_boundary(text.len() - MAX_STREAM_BYTES);
        text.drain(..cut);
        changed
    }

    // IDs must remain stable. Refuse a sensitive identifier instead of silently
    // changing it or letting two unrelated attempts acquire the same identity.
    fn check_header(&self, header: &Header) -> Result<()> {
        for field in [
            &header.workspace_id,
            &header.project_id,
            &header.session_id,
            &header.source_id,
            header.actor.as_deref().unwrap_or(""),
            header.turn_id.as_deref().unwrap_or(""),
        ] {
            self.check(field)?;
        }
        Ok(())
    }

    pub(super) fn check(&self, value: &str) -> Result<()> {
        ensure!(
            !self.0.iter().any(|v| value.contains(v)),
            "capture refused by redaction policy"
        );
        Ok(())
    }

    pub(super) fn check_event(&self, event: &Event) -> Result<()> {
        self.check_header(&event.header)?;
        for arg in &event.evidence.argv {
            self.check(arg)?;
        }
        self.check(&event.evidence.stdout)?;
        self.check(event.evidence.tool.as_deref().unwrap_or(""))?;
        self.check(event.evidence.text.as_deref().unwrap_or(""))?;
        self.check(&event.evidence.stderr)
    }

    pub(super) fn redact_evidence(&self, evidence: &mut Evidence) {
        evidence.redacted |= self.redact_stream(&mut evidence.stdout, evidence.stdout_state);
        evidence.redacted |= self.redact_stream(&mut evidence.stderr, evidence.stderr_state);
        if let Some(text) = &mut evidence.text {
            evidence.redacted |= self.redact_stream(text, evidence.text_state.unwrap_or_default());
        }
    }
}

pub(super) fn routes(db: &Connection) -> Result<Vec<Route>> {
    let mut stmt = db.prepare("SELECT path, project_id FROM routes ORDER BY path")?;
    let rows = stmt.query_map([], |r| {
        Ok(Route {
            path: PathBuf::from(r.get::<_, String>(0)?),
            project_id: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn active_revision(db: &Connection) -> Result<i64> {
    let (paused, revision): (bool, i64) =
        db.query_row("SELECT paused, policy_revision FROM device", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    ensure!(!paused, "journal capture is paused");
    Ok(revision)
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .context("journal routing requires a UTF-8 path")
}

impl Journal {
    /// Approve exactly the folders displayed by setup. Commit the whole batch
    /// or none of it. Never reassign an existing route or turn an exclusion
    /// into consent, even if a directory moved after the preview.
    pub fn approve_folders(&mut self, approvals: &[Route]) -> Result<()> {
        self.commit_approvals(approvals, || Ok(()))
    }

    /// Validate the entire selection before saving any new library projects.
    /// The library commits first: a storage failure must never leave a new
    /// recording permission for a project that failed to save.
    pub(crate) fn commit_approvals(
        &mut self,
        approvals: &[Route],
        save_projects: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::ensure_workspace(&tx, &self.workspace_id)?;
        for approval in approvals {
            let id = approval
                .project_id
                .as_deref()
                .context("An approval requires a project")?;
            validate_id(id)?;
            let path = &approval.path;
            ensure!(
                path.is_absolute()
                    && path.parent().is_some()
                    && path.is_dir()
                    && path.canonicalize()? == *path,
                "The project folder changed. Review it again before approving capture."
            );
            ensure!(
                !self.dir.starts_with(path) && !path.starts_with(&self.dir),
                "Keep activity storage outside project folders"
            );
            Self::add_route(&tx, path, Some(id))?;
        }
        save_projects()?;
        tx.commit().context(
            "Could not save capture permissions. Check activity settings before continuing",
        )?;
        Ok(())
    }

    pub(crate) fn retire_project(dir: &Path, path: &Path, project: &str) -> Result<()> {
        Self::retire_projects(dir, &[path_text(path)?.to_owned()], project)
    }

    pub(crate) fn retire_projects(dir: &Path, paths: &[String], project: &str) -> Result<()> {
        // A library edit must not provision, migrate or otherwise modify an
        // unrelated journal. Match both the library-generated ID and path.
        if paths.is_empty() || !dir.join("journal.sqlite").try_exists()? {
            return Ok(());
        }
        let matches: bool = Self::open_read_only(dir)?.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM routes WHERE project_id=?1 AND path IN(SELECT value FROM json_each(?2)))",
            params![project, serde_json::to_string(paths)?],
            |r| r.get(0),
        )?;
        if matches {
            Self::open(dir)?.revoke_project_approvals(project, paths)?;
        }
        Ok(())
    }

    pub(crate) fn revoke_project_approvals(
        &mut self,
        project: &str,
        paths: &[String],
    ) -> Result<usize> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::ensure_workspace(&tx, &self.workspace_id)?;
        let changed = tx.execute(
            "DELETE FROM routes WHERE project_id=?1 AND path IN(SELECT value FROM json_each(?2))",
            params![project, serde_json::to_string(paths)?],
        )?;
        if changed != 0 {
            tx.execute("UPDATE device SET policy_revision=policy_revision+1", [])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Revoke the stored permission itself, even when its old directory now
    /// points elsewhere. This never removes a privacy exclusion.
    pub fn revoke_approval(&mut self, path: &Path, project: Option<&str>) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "DELETE FROM routes WHERE path=?1 AND project_id IS NOT NULL AND (?2 IS NULL OR project_id=?2)",
            params![path_text(path)?, project],
        )? != 0;
        if changed {
            tx.execute("UPDATE device SET policy_revision=policy_revision+1", [])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn pause(&self, paused: bool) -> Result<()> {
        self.db.execute(
            "UPDATE device SET paused=?1, policy_revision=policy_revision+1 WHERE paused!=?1",
            [paused],
        )?;
        Ok(())
    }

    /// Preview only a specific subdirectory of one currently approved project.
    /// Directory aliases are resolved before presenting the scope to the user.
    pub fn preview_exclusion(&self, directory: &Path) -> Result<ExclusionReview> {
        super::ensure_workspace(&self.db, &self.workspace_id)?;
        let path = exclusion_path(directory)?;
        exclusion_review(&self.db, &self.device_id, path)
    }

    /// Revalidate the exact approved project and path under the write lock.
    /// Unlike unscoped unlink, remove_exclusion below cannot remove an approval.
    pub fn apply_exclusion(&mut self, review: &ExclusionReview) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::ensure_workspace(&tx, &self.workspace_id)?;
        let path = exclusion_path(&review.path)?;
        ensure!(
            review == &exclusion_review(&tx, &self.device_id, path)?,
            "The reviewed folder or project changed. Choose the folder again."
        );
        Self::add_route(&tx, &review.path, None)?;
        tx.commit()?;
        Ok(())
    }

    /// Remove one reviewed deny rule, even if the directory no longer exists.
    /// Never follow a symlink during removal or change any other rule.
    pub fn remove_exclusion(&mut self, path: &Path, device: &str) -> Result<()> {
        ensure!(
            path.is_absolute() && device == self.device_id,
            "The activity device changed. Refresh and review the exclusion again."
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::ensure_workspace(&tx, &self.workspace_id)?;
        ensure!(
            tx.execute(
                "DELETE FROM routes WHERE path=?1 AND project_id IS NULL",
                [path_text(path)?],
            )? == 1,
            "That folder is no longer excluded. Refresh to see the current permissions."
        );
        tx.execute("UPDATE device SET policy_revision=policy_revision+1", [])?;
        tx.commit()?;
        Ok(())
    }

    /// Mapping changes are explicit. A child cannot silently steal the parent's
    /// activity, and a denied subtree takes precedence over any approved root.
    pub fn link(&mut self, directory: &Path, project: Option<&str>) -> Result<()> {
        let path = directory
            .canonicalize()
            .context("open the directory to link")?;
        ensure!(
            path.is_dir() && path.parent().is_some(),
            "choose a project directory, not the filesystem root"
        );
        ensure!(
            !self.dir.starts_with(&path) && !path.starts_with(&self.dir),
            "keep journal storage outside project folders"
        );
        if let Some(id) = project {
            validate_id(id)?;
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::add_route(&tx, &path, project)?;
        tx.commit()?;
        Ok(())
    }

    /// Validate exactly the mappings shown in the preview. No recursive
    /// discovery, symlinks, hidden projects, or automatic approvals in future.
    pub fn link_children(&mut self, parent: &Path, apply: bool) -> Result<Vec<Route>> {
        let root = parent.canonicalize()?;
        ensure!(
            root.parent().is_some(),
            "choose a project parent, not the filesystem root"
        );
        let mut plan = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || entry.file_name().to_string_lossy().starts_with('.')
            {
                continue;
            }
            let path = entry.path();
            let id = entry
                .file_name()
                .into_string()
                .ok()
                .context("non-UTF8 folder; use journal link instead")?;
            validate_id(&id).with_context(|| {
                format!(
                    "use journal link with an explicit project ID for {}",
                    path.display()
                )
            })?;
            ensure!(
                !self.dir.starts_with(&path) && !path.starts_with(&self.dir),
                "keep journal storage outside project folders"
            );
            plan.push(Route {
                path,
                project_id: Some(id),
            });
        }
        plan.sort_by(|a, b| a.path.cmp(&b.path));
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for item in &plan {
            ensure!(
                item.path.canonicalize()? == item.path,
                "folder changed while linking"
            );
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM routes WHERE project_id=?1 AND path!=?2)",
                    params![item.project_id, path_text(&item.path)?],
                    |row| row.get::<_, bool>(0)
                )?,
                "project ID already linked to a different directory; use journal link instead"
            );
            Self::add_route(&tx, &item.path, item.project_id.as_deref())?;
        }
        if apply {
            tx.commit()?;
        } else {
            tx.rollback()?;
        }
        Ok(plan)
    }

    fn add_route(tx: &Connection, path: &Path, project: Option<&str>) -> Result<()> {
        let existing = routes(tx)?;
        for rule in &existing {
            if rule.path == path && rule.project_id.as_deref() == project {
                return Ok(());
            }
            ensure!(
                rule.path != path,
                "folder already configured; unlink it first"
            );
            if project.is_some() {
                ensure!(
                    !path.starts_with(&rule.path)
                        && !(rule.project_id.is_some() && rule.path.starts_with(path)),
                    "overlapping project links are not allowed"
                );
            }
        }
        if project.is_none() {
            ensure!(
                existing
                    .iter()
                    .any(|rule| rule.project_id.is_some() && path.starts_with(&rule.path)),
                "only a subfolder of a linked project can be excluded"
            );
        }
        tx.execute(
            "INSERT INTO routes(path,project_id) VALUES(?1,?2)",
            params![path_text(path)?, project],
        )?;
        tx.execute("UPDATE device SET policy_revision=policy_revision+1", [])?;
        Ok(())
    }

    pub fn unlink(&mut self, directory: &Path) -> Result<()> {
        let path = if directory.try_exists()? {
            directory.canonicalize()?
        } else {
            std::path::absolute(directory)?
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute("DELETE FROM routes WHERE path=?1", [path_text(&path)?])? == 1,
            "folder not configured"
        );
        tx.execute("UPDATE device SET policy_revision=policy_revision+1", [])?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn route(&self, cwd: &Path) -> Result<String> {
        approved_route(&self.db, cwd)
    }

    pub fn prepare(
        &self,
        cwd: &Path,
        origin: Origin,
        session_id: String,
        actor: Option<String>,
        argv: &[String],
    ) -> Result<Capture> {
        let cwd = cwd
            .canonicalize()
            .context("open capture working directory")?;
        let revision = active_revision(&self.db)?;
        super::ensure_workspace(&self.db, &self.workspace_id)?;
        let project_id = self.route(&cwd)?;
        let redactor = Redactor::load(&self.redact_env)?;
        let mut turn_id = None;
        let mut kind = Kind::Command;
        let (source, source_id, source_sequence, started_at_ms, occurred_at_ms) = match origin {
            Origin::Codex {
                source_id,
                turn_id: turn,
                kind: event_kind,
            } => {
                turn_id = Some(turn);
                kind = event_kind;
                (Source::Codex, source_id, None, None, None)
            }
            Origin::Run => (
                Source::Run,
                self.db
                    .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?,
                None,
                Some(now_ms()?),
                None,
            ),
            Origin::Record {
                source_id,
                source_sequence,
                occurred_at_ms,
            } => (
                Source::Record,
                source_id,
                source_sequence,
                None,
                occurred_at_ms,
            ),
        };
        let mut header = Header {
            event_id: String::new(),
            workspace_id: self.workspace_id.clone(),
            project_id,
            device_id: self.device_id.clone(),
            session_id,
            turn_id,
            kind,
            actor,
            source,
            source_id,
            source_sequence,
            started_at_ms,
            occurred_at_ms,
            observed_at_ms: now_ms()?,
        };
        header.event_id = header.identity()?;
        header.validate()?;
        redactor.check_header(&header)?;
        if source != Source::Codex {
            validate_argv(argv)?;
        }
        let mut argv = argv.to_vec();
        let mut redacted = false;
        for arg in &mut argv {
            redacted |= redactor.redact(arg);
        }
        if source != Source::Codex {
            validate_argv(&argv)?;
        }
        Ok(Capture {
            revision,
            header,
            argv,
            redacted,
            redactor,
        })
    }

    pub fn finish(&mut self, capture: Capture, evidence: Evidence) -> Result<Receipt> {
        self.finish_observation(capture, evidence, false)
    }

    pub(super) fn finish_observation(
        &mut self,
        capture: Capture,
        mut evidence: Evidence,
        from_managed_hook: bool,
    ) -> Result<Receipt> {
        let Capture {
            revision,
            mut header,
            argv,
            redacted,
            redactor,
        } = capture;
        ensure!(
            header.workspace_id == self.workspace_id && header.device_id == self.device_id,
            "capture belongs to a different device"
        );
        if header.source == Source::Run {
            header.observed_at_ms = now_ms()?;
            header.occurred_at_ms = Some(header.observed_at_ms);
        }
        evidence.argv = argv;
        evidence.redacted = redacted;
        redactor.redact_evidence(&mut evidence);
        let mut event = Event { header, evidence };
        redactor.check_event(&event)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::ensure_workspace(&tx, &self.workspace_id)?;
        ensure!(
            active_revision(&tx)? == revision,
            "capture policy changed during the command; result not recorded"
        );
        if event.header.source == Source::Codex {
            super::codex::bind_turn(&tx, &event.header, revision)?;
        }
        let receipt = insert(&tx, &mut event, true)?;
        if receipt.inserted {
            super::remote::enqueue(&tx, &receipt.event_id)?;
            // Report only a completed local capture, never a remote/archived
            // occurrence or a replay of an already retained delivery.
            if from_managed_hook && event.header.source == Source::Codex {
                tx.execute(
                    "UPDATE activity_settings SET codex_last_event_ms=?1 WHERE singleton=1",
                    [event.header.observed_at_ms],
                )?;
            } else if event.header.source != Source::Codex {
                tx.execute(
                    "INSERT OR REPLACE INTO local_activity(project_id,observed_at_ms) VALUES(?1,?2)",
                    params![event.header.project_id, event.header.observed_at_ms],
                )?;
            }
        }
        tx.commit()?;
        Ok(receipt)
    }
}

fn exclusion_path(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Choose an absolute folder path");
    let path = path.canonicalize().context("Open the selected folder")?;
    ensure!(path.is_dir(), "Choose a directory, not a file");
    path_text(&path)?;
    Ok(path)
}

fn exclusion_review(db: &Connection, device: &str, path: PathBuf) -> Result<ExclusionReview> {
    let mut approval = None;
    for route in routes(db)? {
        if path.starts_with(&route.path) {
            let project_id = route
                .project_id
                .context("This folder is already excluded")?;
            ensure!(
                path != route.path && approval.is_none(),
                "Choose a subfolder inside one approved project"
            );
            approval = Some((route.path, project_id));
        }
    }
    let (project_folder, project_id) =
        approval.context("Choose a subfolder of a project already approved for recording")?;
    Ok(ExclusionReview {
        device_id: device.to_owned(),
        path,
        project_folder,
        project_id,
    })
}

pub(super) fn approved_route(db: &Connection, cwd: &Path) -> Result<String> {
    let mut project_id = None;
    for route in routes(db)? {
        if cwd.starts_with(&route.path) {
            ensure!(
                project_id.is_none(),
                "capture refused: excluded or ambiguous working directory"
            );
            project_id = Some(
                route
                    .project_id
                    .context("capture refused: excluded working directory")?,
            );
        }
    }
    project_id.context("working directory is not approved; run 'journal link' first")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_exclusions_pin_the_approved_parent_and_block_inflight_results() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("project");
        let hidden = root.join("private");
        let nested = hidden.join("deeper");
        std::fs::create_dir_all(&nested)?;
        let root = root.canonicalize()?;
        let hidden = hidden.canonicalize()?;
        let nested = nested.canonicalize()?;
        let mut journal = Journal::init(&temporary.path().join("journal"), "product", vec![])?;
        assert!(journal.preview_exclusion(&hidden).is_err());
        journal.link(&root, Some("first"))?;
        assert!(journal.preview_exclusion(&root).is_err());
        let old = journal.preview_exclusion(&hidden)?;
        journal.unlink(&root)?;
        journal.link(&root, Some("second"))?;
        assert!(journal.apply_exclusion(&old).is_err());
        assert_eq!(journal.route(&nested)?, "second");
        let started = journal.prepare(
            &nested,
            Origin::Run,
            "session".to_owned(),
            None,
            &["test-command".to_owned()],
        )?;
        let review = journal.preview_exclusion(&hidden)?;
        assert_eq!(review.project_folder, root);
        assert_eq!(review.project_id, "second");
        journal.apply_exclusion(&review)?;
        assert!(journal.route(&nested).is_err());
        assert!(journal.preview_exclusion(&nested).is_err());
        assert!(
            journal
                .finish(
                    started,
                    Evidence {
                        exit_code: Some(0),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert_eq!(journal.status()?.events, 0);
        assert_eq!(journal.route(&root)?, "second");
        assert!(journal.remove_exclusion(&root, &review.device_id).is_err());
        assert!(
            journal
                .remove_exclusion(&hidden, "different device")
                .is_err()
        );
        journal.remove_exclusion(&hidden, &review.device_id)?;
        assert_eq!(journal.route(&nested)?, "second");
        assert!(
            journal
                .remove_exclusion(&hidden, &review.device_id)
                .is_err()
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn changing_a_selected_folder_to_a_symlink_cannot_change_the_reviewed_scope() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temporary = tempfile::tempdir()?;
        let project = temporary.path().join("project");
        let inner = project.join("selected");
        let redirect = project.join("other");
        std::fs::create_dir_all(&inner)?;
        std::fs::create_dir(&redirect)?;
        let mut journal = Journal::init(&temporary.path().join("journal"), "product", vec![])?;
        journal.link(&project, Some("product"))?;
        let review = journal.preview_exclusion(&inner)?;
        std::fs::rename(&inner, project.join("moved"))?;
        symlink(&redirect, &inner)?;
        assert!(journal.apply_exclusion(&review).is_err());
        assert_eq!(journal.route(&redirect.canonicalize()?)?, "product");
        Ok(())
    }

    #[test]
    fn masks_overlapping_literals_at_the_retained_utf8_tail_boundary() {
        let redactor = Redactor(vec!["ABCD🔐WXYZ".into(), "🔐WXYZ-1234".into()]);
        let fill = "x".repeat(MAX_STREAM_BYTES - "-1234".len());
        let mut tail = format!("prefix ABCD🔐WXYZ-1234{fill}");
        assert!(redactor.redact_stream(&mut tail, StreamState::TailOnly));
        assert_eq!(tail.len(), MAX_STREAM_BYTES);
        assert!(tail.starts_with("*****x"));
        assert!(tail.ends_with(&fill));
    }

    #[test]
    fn masks_self_overlap_without_combining_adjacent_matches() {
        let redactor = Redactor(vec!["aba".into()]);
        let mut text = "ababa | abaaba".to_owned();
        assert!(redactor.redact(&mut text));
        assert_eq!(text, "* | **");
    }
}
