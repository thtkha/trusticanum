use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rusty_knowledge::recall::{Request, Response, review::Report};

use super::{Reader, Scope, utc_date};

const WEEK: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(flatten)]
    scope: Scope,
    /// Starting UTC date, inclusive. Defaults to seven days before the end.
    #[arg(long,value_parser=utc_date,conflicts_with="since_ms")]
    since: Option<i64>,
    /// End UTC date, exclusive. Defaults to now.
    #[arg(long,value_parser=utc_date,conflicts_with="until_ms")]
    until: Option<i64>,
    /// Start in Unix milliseconds (inclusive).
    #[arg(long)]
    since_ms: Option<i64>,
    /// End in Unix milliseconds (exclusive).
    #[arg(long)]
    until_ms: Option<i64>,
    /// Limit knowledge to before this UTC date (exclusive). Defaults to the specified period end.
    #[arg(long,value_parser=utc_date,conflicts_with_all=["as_of_ms","include_late"])]
    as_of: Option<i64>,
    /// Exclusive knowledge boundary in Unix milliseconds, at or after the period end.
    #[arg(long, conflicts_with = "include_late")]
    as_of_ms: Option<i64>,
    /// Use everything known now for this period. Label late additions and unknown arrivals.
    #[arg(long)]
    include_late: bool,
    /// Continue with next_cursor and the same bounds, source and project.
    #[arg(long, conflicts_with = "save")]
    cursor: Option<String>,
    /// Save a full, private JSON report to a NEW file. A copy cannot be revoked remotely.
    #[arg(long, value_name = "NEW_FILE")]
    save: Option<PathBuf>,
    /// Print JSON even in a terminal.
    #[arg(long, conflicts_with = "text")]
    json: bool,
    /// Print the readable review even when piped.
    #[arg(long)]
    text: bool,
}

fn load(reader: &Reader, request: &Request) -> Result<Report> {
    let Response::Review { report } = reader.execute(request)? else {
        anyhow::bail!("Expected a work review");
    };
    Ok(*report)
}

pub(crate) fn run(args: Args, selected: Option<&Path>) -> Result<()> {
    let reader = Reader::open(selected, args.scope.remote)?;
    let explicit_end = args.until.or(args.until_ms);
    let known = args.as_of.or(args.as_of_ms);
    ensure!(
        args.cursor.is_none() || explicit_end.is_some(),
        "Repeat --until-ms from the previous page when continuing"
    );
    let end = match explicit_end.or(known) {
        Some(ms) => ms,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?,
    };
    let since = args
        .since
        .or(args.since_ms)
        .unwrap_or_else(|| end.saturating_sub(WEEK).max(0));
    let mut request = Request::Review {
        project: reader.project(args.scope)?,
        since_ms: since,
        until_ms: end,
        known_before_ms: if args.include_late {
            None
        } else {
            known.or(explicit_end)
        },
        cursor: args.cursor,
    };
    let mut report = load(&reader, &request)?;
    if let Some(path) = args.save {
        while let Some(next) = report.next_cursor.take() {
            if let Request::Review { cursor, .. } = &mut request {
                *cursor = Some(next);
            }
            let mut page = load(&reader, &request)?;
            ensure!(
                page.report_id == report.report_id
                    && page.totals == report.totals
                    && page.total_items == report.total_items
                    && page.offset == report.items.len(),
                "Evidence changed during export; start a fresh review"
            );
            report.items.append(&mut page.items);
            report.next_cursor = page.next_cursor;
        }
        ensure!(
            report.items.len() == report.total_items,
            "Incomplete report; no copy saved"
        );
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut stage = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut stage, &report)?;
        writeln!(stage)?;
        stage.as_file().sync_all()?;
        stage
            .persist_noclobber(&path)
            .context("Choose a new report file; existing files are not replaced")?;
        eprintln!("Saved a private, non-revocable report copy. No history was recorded.");
    }
    if args.json || (!args.text && !io::stdout().is_terminal()) {
        return crate::print_json(&Response::Review {
            report: Box::new(report),
        });
    }
    show(&report)
}

fn show(r: &Report) -> Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    let utc = |ms: i64| -> Result<String> {
        Ok(db
            .query_row(
                "SELECT strftime('%Y-%m-%d %H:%M:%f UTC',?1/1000.0,'unixepoch')",
                [ms],
                |row| row.get::<_, Option<String>>(0),
            )?
            .unwrap_or_else(|| format!("{ms} ms")))
    };
    let safe = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .escape_debug()
            .to_string()
    };
    let t = &r.totals;
    let known = r.known_before_ms.map(utc).transpose()?;
    println!(
        "Work review · {} · {}\n{} to {} (exclusive)",
        if r.remote { "Workspace" } else { "This device" },
        r.project_id.as_deref().unwrap_or("All projects"),
        utc(r.since_ms)?,
        utc(r.until_ms)?
    );
    println!(
        "Knowledge: {}",
        known
            .as_ref()
            .map(|s| format!("before {s}"))
            .unwrap_or("including later evidence".into())
    );
    println!(
        "{} projects · {} active decisions · {} changed records · {} open follow-ups",
        t.projects, t.decisions, t.changes, t.follow_ups
    );
    println!(
        "{} events · {} measured failures · {} measured passes · {} late items",
        t.events, t.failures, t.passed, t.late
    );
    if t.unknown_arrivals > 0 {
        println!(
            "{} events with unknown arrival times ({}).",
            t.unknown_arrivals,
            if known.is_some() {
                "excluded from this cutoff"
            } else {
                "timing unverified"
            }
        );
    }
    if !r.remote {
        println!("Local records use their saved dates, not server publication times.");
    }
    if t.compared_publications {
        println!(
            "{} documents present in both publications · {} changed · {} without both sources",
            t.documents_compared, t.documents_changed, t.document_gaps
        );
    } else if r.remote {
        println!("No pair of library publications to compare.");
    }
    if t.skipped_lookups > 0 {
        println!(
            "{} successful knowledge lookups omitted.",
            t.skipped_lookups
        );
    }
    if r.total_items == 0 {
        println!(
            "No evidence in this scope and period. Missing evidence is not proof that no work occurred."
        );
    }
    for row in &r.items {
        let state = if row.active {
            " · active"
        } else if row.status.as_deref() == Some("accepted") && row.kind == "decision" {
            " · no longer active"
        } else {
            ""
        };
        let late = if row.late { " · later evidence" } else { "" };
        println!(
            "\n{} · {}{}{}{} · {}",
            row.project_id,
            safe(&row.kind),
            row.status
                .as_deref()
                .map(|s| format!(" · {}", safe(s)))
                .unwrap_or_default(),
            state,
            late,
            safe(&row.title)
        );
        println!(
            "  {} · {} · {}",
            utc(row.at_ms)?,
            safe(&row.source),
            safe(row.actor.as_deref().unwrap_or("unspecified"))
        );
        if let Some(seen) = row.seen_ms {
            if row.late_by_order {
                println!(
                    "  Receipt clock: {} (clock moved back; received after the range in sequence)",
                    utc(seen)?
                );
            } else {
                println!("  First seen here: {}", utc(seen)?);
            }
        }
        println!("  {}\n  {}", safe(&row.text), row.key);
        for task in &row.open_work {
            println!("  Open: {}", safe(task));
        }
        for verification in &row.verification {
            println!("  Reported verification: {}", safe(verification));
        }
        if let Some(k) = &row.previous_key {
            println!("  Earlier version: {k}");
        }
        if let Some(k) = &row.replaces_key {
            println!("  Replacement target: {k}");
        }
        for l in &row.links {
            println!("  {}: {}", safe(&l.relation), l.key);
        }
    }
    println!(
        "\nReview {} · {} of {} entries",
        r.report_id,
        r.offset + r.items.len(),
        r.total_items
    );
    if let Some(cursor) = &r.next_cursor {
        let scope = r
            .project_id
            .as_deref()
            .map(|id| format!("--project {id}"))
            .unwrap_or("--all".into());
        let cut = r
            .known_before_ms
            .map(|n| format!("--as-of-ms {n}"))
            .unwrap_or("--include-late".into());
        println!(
            "Continue: trusticanum review {scope}{} --since-ms {} --until-ms {} {cut} --cursor {cursor}",
            if r.remote { " --remote" } else { "" },
            r.since_ms,
            r.until_ms
        );
    }
    Ok(())
}
