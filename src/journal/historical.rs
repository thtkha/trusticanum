//! Explicitly import one selected local session. An import is distinct from a
//! live observation: it speaks only to what the selected file contained.
mod lineage;
mod parse;

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::assistant::{AssistantSession, known_receiver};
use super::capture::{Redactor, active_revision, approved_route, now_ms, routes};
use super::{Event, Journal, Source, digest, ensure_workspace};

const MAX_FILE: u64 = 32 * 1024 * 1024;
const MAX_LINE: usize = 8 * 1024 * 1024;
const MAX_LINES: usize = 200_000;
const MAX_EVENTS: usize = 16_000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    Claude,
}

impl Provider {
    fn source(self) -> Source {
        match self {
            Self::Codex => Source::CodexTranscript,
            Self::Claude => Source::ClaudeTranscript,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub provider: Provider,
    pub file: PathBuf,
    pub folder: PathBuf,
    pub workspace_id: String,
    pub project_id: String,
    pub session_id: String,
    pub event_count: usize,
    pub already_present: usize,
    /// Bounds of available evidence, not proof of continuous capture.
    pub first_source_ms: i64,
    pub last_source_ms: i64,
    pub skipped_lines: usize,
    pub redacted_events: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub new_complete_turns: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork: Option<lineage::Fork>,
    pub confirmation: String,
    pub publish_to: Option<Destination>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Destination {
    pub server_id: String,
    pub host: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub inserted: usize,
    pub replayed: usize,
    pub queued: usize,
    pub project_id: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork: Option<lineage::Fork>,
}

struct Plan {
    review: Review,
    source_paths: BTreeSet<PathBuf>,
    events: Vec<Event>,
    policy_revision: i64,
    lineage: Option<lineage::Plan>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl Journal {
    /// Read-only, with no tool execution, subscriptions, settings mutation,
    /// raw-content previews, or automatic sending.
    pub fn review_transcript(
        &self,
        provider: Provider,
        path: &Path,
        folder: &Path,
        publish: bool,
    ) -> Result<Review> {
        Ok(self
            .plan_transcript(provider, path, folder, publish)?
            .review)
    }

    pub fn import_transcript(
        &mut self,
        provider: Provider,
        path: &Path,
        folder: &Path,
        confirmation: &str,
        publish: bool,
    ) -> Result<Report> {
        let plan = self.plan_transcript(provider, path, folder, publish)?;
        ensure!(
            plan.review.confirmation == confirmation,
            "The reviewed transcript, approval or destination changed. Review again before importing."
        );
        let Plan {
            review,
            source_paths,
            mut events,
            policy_revision,
            lineage,
        } = plan;
        // The entire file has been read, validated and redacted. Hold a writer
        // lock only to revalidate local policy and commit the projected evidence.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_workspace(&tx, &review.workspace_id)?;
        ensure!(
            !known_receiver(&tx)?,
            "Import on an approved device, not on the workspace receiver"
        );
        ensure!(
            active_revision(&tx)? == policy_revision
                && approved_project(&tx, &review.folder)? == review.project_id,
            "Capture policy changed during import; nothing imported"
        );
        validate_paths(&tx, &review.folder, &review.project_id, &source_paths)?;
        ensure!(
            destination(&tx, publish)? == review.publish_to,
            "The publish destination changed during import"
        );
        if let Some(lineage) = &lineage {
            lineage.recheck(&tx)?;
        }
        let at = now_ms()?;
        let mut report = Report {
            inserted: 0,
            replayed: 0,
            queued: 0,
            project_id: review.project_id,
            session_id: review.session_id,
            fork: review.fork,
        };
        for event in &mut events {
            event.header.observed_at_ms = at;
            let receipt = super::insert(&tx, event, true)?;
            if receipt.inserted {
                report.inserted += 1;
            } else {
                report.replayed += 1;
            }
            if publish {
                // Explicitly re-reviewing the same file with --publish can
                // publish a previously local-only import. Existing receipts
                // and pending deliveries remain unchanged.
                report.queued += tx.execute(
                    "INSERT OR IGNORE INTO deliveries(event_id) VALUES(?1)",
                    [&receipt.event_id],
                )?;
            }
        }
        if let Some(lineage) = &lineage {
            lineage.remember(&tx)?;
        }
        tx.commit()?;
        if report.queued > 0 {
            self.resume_after_capture();
        }
        Ok(report)
    }

    fn plan_transcript(
        &self,
        provider: Provider,
        path: &Path,
        folder: &Path,
        publish: bool,
    ) -> Result<Plan> {
        let tx = self.db.unchecked_transaction()?;
        ensure_workspace(&tx, &self.workspace_id)?;
        ensure!(
            !known_receiver(&tx)?,
            "Import on an approved device, not on the workspace receiver"
        );
        let policy_revision = active_revision(&tx)?;
        let folder = absolute_folder(folder)?;
        let project_id = approved_project(&tx, &folder)?;
        let publish_to = destination(&tx, publish)?;
        let redactor = Redactor::load(&self.redact_env)?;
        let path = std::path::absolute(path)?;
        let bytes = read_file(&path)?;
        let parsed = parse::transcript(&tx, provider, &bytes, &redactor)?;
        validate_paths(&tx, &folder, &project_id, &parsed.paths)?;
        let session = AssistantSession {
            workspace: &self.workspace_id,
            device: &self.device_id,
            project: &project_id,
            session: &parsed.session,
            source: provider.source(),
        };
        let mut events = Vec::with_capacity(parsed.observations.len());
        let mut seen = BTreeSet::new();
        let mut checksum = Sha256::new();
        checksum.update(serde_json::to_vec(&(
            "trusticanum-transcript-v1",
            provider,
            &path,
            &folder,
            &self.workspace_id,
            &self.device_id,
            &project_id,
            &parsed.session,
            policy_revision,
            &publish_to,
            digest(&bytes),
        ))?);
        for observation in parsed.observations {
            let event = session.event(observation, 0, &redactor)?;
            ensure!(
                seen.insert(event.header.event_id.clone()),
                "Duplicate transcript record identity"
            );
            checksum.update(serde_json::to_vec(&event)?);
            events.push(event);
        }
        let lineage = parsed
            .lineage
            .map(|layout| lineage::Plan::prepare(&tx, &session, layout, &events))
            .transpose()?;
        let fork = lineage.as_ref().and_then(|plan| plan.fork.clone());
        let new_complete_turns = lineage
            .as_ref()
            .map(|plan| plan.new_complete_turns(&tx))
            .transpose()?
            .unwrap_or(0);
        if let Some(fork) = &fork {
            checksum.update(serde_json::to_vec(&fork)?);
            drop(events.drain(..fork.inherited_events));
        }
        let mut already_present = 0;
        let mut redacted_events = 0;
        let mut first_source_ms = i64::MAX;
        let mut last_source_ms = 0;
        for event in &mut events {
            let time = event
                .header
                .occurred_at_ms
                .context("A retained event has no source time")?;
            first_source_ms = first_source_ms.min(time);
            last_source_ms = last_source_ms.max(time);
            if let Some(old) = super::load_event(&tx, None, &event.header.event_id)? {
                event.header.observed_at_ms = old.header.observed_at_ms;
                ensure!(
                    &old == event,
                    "A retained occurrence differs from this transcript. Nothing will be replaced."
                );
                already_present += 1;
            }
            redacted_events += usize::from(event.evidence.redacted);
        }
        ensure!(
            !events.is_empty(),
            "No supported evidence in this transcript"
        );
        tx.commit()?;
        Ok(Plan {
            review: Review {
                provider,
                file: path,
                folder,
                workspace_id: self.workspace_id.clone(),
                project_id,
                session_id: parsed.session,
                event_count: events.len(),
                already_present,
                first_source_ms,
                last_source_ms,
                skipped_lines: parsed.skipped_lines,
                redacted_events,
                new_complete_turns,
                fork,
                confirmation: format!("{:x}", checksum.finalize()),
                publish_to,
            },
            source_paths: parsed.paths,
            events,
            policy_revision,
            lineage,
        })
    }
}

fn destination(db: &Connection, publish: bool) -> Result<Option<Destination>> {
    if !publish {
        return Ok(None);
    }
    db.query_row(
        "SELECT server_id,host FROM remote WHERE active=1 AND receive_only=0",
        [],
        |r| Ok(Destination { server_id: r.get(0)?, host: r.get(1)? }),
    )
    .optional()?
    .map(Some)
    .context("Publishing requires an active send-and-receive connection. Import locally without publishing.")
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags, open};
    // Do not follow a final symlink or block on a FIFO supplied as a transcript.
    let file = File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .context("Open the selected transcript file")?,
    );
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_FILE,
        "Choose one regular JSONL transcript, up to 32 MiB"
    );
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_FILE && bytes.last() == Some(&b'\n'),
        "Transcript is empty, incomplete or exceeds 32 MiB; choose a finished JSONL file"
    );
    Ok(bytes)
}

fn absolute_folder(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Choose an absolute approved folder");
    let path = path
        .canonicalize()
        .context("Open the selected approved folder")?;
    ensure!(path.is_dir(), "The approved folder is not a directory");
    Ok(path)
}

fn approved_project(db: &Connection, folder: &Path) -> Result<String> {
    let project = approved_route(db, folder)?;
    ensure!(
        routes(db)?
            .iter()
            .any(|route| route.path == folder && route.project_id.as_deref() == Some(&project)),
        "Choose the directly approved project folder, not a child or excluded path"
    );
    Ok(project)
}

fn validate_paths(
    db: &Connection,
    folder: &Path,
    project: &str,
    paths: &BTreeSet<PathBuf>,
) -> Result<()> {
    ensure!(
        !paths.is_empty(),
        "Transcript has no recorded working directory"
    );
    for path in paths {
        let cwd = absolute_folder(path)?;
        ensure!(
            cwd.starts_with(folder) && approved_route(db, &cwd)? == project,
            "Transcript uses a working directory outside the selected approval"
        );
    }
    Ok(())
}
