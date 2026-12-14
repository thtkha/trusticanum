use std::{
    io::{self, IsTerminal},
    path::Path,
};

use anyhow::Result;
use rusty_knowledge::handoff::{self, Coverage, DifferenceState, Report};

use crate::{print_json, recall_cli::handoff_target};

#[derive(clap::Args)]
pub(super) struct Args {
    /// Local project ID. Inside a linked folder, infer the single project.
    #[arg(long)]
    project: Option<String>,
    /// Show another page of differences. Use next_offset from the last check.
    #[arg(long, default_value_t = 0)]
    offset: usize,
    /// Print JSON (also the default when piped).
    #[arg(long)]
    json: bool,
}

pub(super) fn run(args: Args, selected: Option<&Path>) -> Result<()> {
    let (journal, library, project) = handoff_target(selected, args.project)?;
    let server = journal.connected_server()?;
    let report = handoff::check(&journal, &library, &project, &server, args.offset)?;
    if args.json || !io::stdout().is_terminal() {
        return print_json(&report);
    }
    summarize(&report)
}

fn summarize(report: &Report) -> Result<()> {
    let clock = rusqlite::Connection::open_in_memory()?;
    let utc = |ms: i64| -> Result<String> {
        Ok(clock
            .query_row(
                "SELECT strftime('%Y-%m-%d %H:%M:%f UTC', ?1/1000.0, 'unixepoch')",
                [ms],
                |r| r.get::<_, Option<String>>(0),
            )?
            .unwrap_or_else(|| format!("{ms} ms since Unix epoch")))
    };
    println!(
        "Handoff: {:?} ({}) → {:?}",
        report.project_title, report.project_id, report.workspace_id
    );
    println!("Checked {}", utc(report.checked_at_ms)?);
    if let Some(at) = report.published_at_ms {
        println!("Latest workspace library publication: {}", utc(at)?);
    } else {
        println!("No library publication in the workspace.");
    }
    if !report.workspace_project {
        println!("The project is not yet visible in the workspace catalog.");
    }
    let activity = &report.activity;
    println!(
        "Activity: {} local-only, {} pending, {} confirmed on this device; {} events in the workspace.",
        activity.local_only, activity.pending, activity.confirmed, activity.workspace_events
    );
    let records = &report.records;
    println!(
        "Current decisions and iterations: {} local, {} published, {} matching.",
        records.local, records.workspace, records.matching
    );
    if records.local != records.matching || records.workspace != records.matching {
        println!(
            "  Differences: {} local-only, {} local ahead, {} workspace-only, {} workspace ahead, {} diverged.",
            records.local_only,
            records.local_ahead,
            records.workspace_only,
            records.workspace_ahead,
            records.diverged
        );
    }
    for row in &records.differences {
        let state = match row.state {
            DifferenceState::LocalOnly => "only on this device",
            DifferenceState::LocalAhead => "newer local version",
            DifferenceState::WorkspaceOnly => "only in workspace",
            DifferenceState::WorkspaceAhead => "newer workspace version",
            DifferenceState::Diverged => "different version histories",
        };
        println!("  {:?} {:?} — {state}", row.kind, row.title);
        println!(
            "    Local: {} · Workspace: {}",
            row.local_key.as_deref().unwrap_or("—"),
            row.workspace_key.as_deref().unwrap_or("—")
        );
    }
    if let Some(offset) = records.next_offset {
        println!(
            "  More differences: repeat with --project={} --offset {offset}.",
            report.project_id
        );
    }
    println!(
        "Reported backup coverage: latest publication {}; confirmed activity {}.",
        coverage(report.backup.publication),
        coverage(report.backup.activity),
    );
    if report.backup.last_attempt_failed {
        println!("  Latest backup attempt failed; check with the workspace administrator.");
    }
    if activity.receipts_ahead {
        println!("  Local receipts are ahead of the workspace. Check recovery before syncing.");
    } else if activity.pending > 0 && !report.receive_only {
        println!("  Check 'trusticanum status' or run 'trusticanum sync' for pending activity.");
    }
    if activity.local_only > 0 {
        println!(
            "  Local-only activity is not queued. Review it separately; sync does not send it."
        );
    }
    if report.receive_only {
        println!("  This connection is receive-only; it cannot send local changes.");
    } else if records.workspace_only > 0 || records.workspace_ahead > 0 || records.diverged > 0 {
        println!(
            "  Compare and reconcile both libraries before publishing to avoid hiding newer work."
        );
    } else if !activity.receipts_ahead && (records.local_only > 0 || records.local_ahead > 0) {
        println!(
            "  Review 'trusticanum library preview' and 'trusticanum library snapshots'. Sync does not publish decisions. Publishing the whole library can hide unrelated work."
        );
    }
    println!(
        "Only current record versions were compared, not citations, originals or another device's access."
    );
    println!(
        "Nothing was synced, published or restored. Backup ranges do not verify contents or offsite storage."
    );
    Ok(())
}

fn coverage(state: Coverage) -> &'static str {
    match state {
        Coverage::Unpublished => "not published",
        Coverage::NoReceipts => "no local confirmation receipts",
        Coverage::None => "no verified point reported",
        Coverage::Behind => "verified point is behind",
        Coverage::Covered => "within reported sequence range",
    }
}
