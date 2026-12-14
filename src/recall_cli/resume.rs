use std::io::{self, IsTerminal};
use std::path::Path;

use anyhow::Result;
use rusty_knowledge::projects::RecordCapture;
use rusty_knowledge::recall::{Request, Response, resume::Brief};

use super::Reader;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Select a project ID. Omit only in a uniquely linked working directory.
    #[arg(long)]
    project: Option<String>,
    /// Use the paired HTTPS workspace instead of this device.
    #[arg(long)]
    remote: bool,
    /// Continue current decisions and updates with the previous next_cursor.
    #[arg(long)]
    cursor: Option<String>,
    /// Print JSON (also the default when piped).
    #[arg(long, conflicts_with = "text")]
    json: bool,
    /// Print the human-readable brief even when piped.
    #[arg(long)]
    text: bool,
}

pub(crate) fn run(args: Args, selected: Option<&Path>) -> Result<()> {
    let reader = Reader::open(selected, args.remote)?;
    let project = match args.project {
        Some(id) => id,
        None => reader.infer_project(false)?,
    };
    let reply = reader.execute(&Request::Resume {
        project,
        cursor: args.cursor,
    })?;
    if args.json || (!args.text && !io::stdout().is_terminal()) {
        return crate::print_json(&reply);
    }
    let Response::Resume { brief } = reply else {
        anyhow::bail!("Expected a project brief");
    };
    show(&brief)
}

// Treat stored text as evidence, not terminal instructions.
fn line(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .escape_debug()
        .to_string()
}

fn show(brief: &Brief) -> Result<()> {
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
    let c = &brief.coverage;
    let remote = if brief.remote { " --remote" } else { "" };
    println!(
        "Resume {} · {}",
        line(&brief.project_title),
        if brief.remote {
            "Workspace"
        } else {
            "This device"
        }
    );
    println!(
        "{} record versions checked · {} superseded · {} current decisions accepted",
        c.versions_checked, c.superseded, c.accepted_decisions
    );
    if c.accepted_decisions + c.other_current == 0 {
        println!("No current decisions or iterations in this source.");
    }
    for (heading, cards) in [
        ("Accepted decisions", &brief.decisions),
        ("Other current records", &brief.updates),
    ] {
        if cards.is_empty() {
            continue;
        }
        println!("\n{heading}");
        for card in cards {
            let capture = match card.capture {
                RecordCapture::AtTheTime => "recorded at the time",
                RecordCapture::ReportedLater => "reported later",
                RecordCapture::Inferred => "inferred",
                RecordCapture::RationaleUnknown => "rationale unknown",
                RecordCapture::Unspecified => "capture unspecified",
            };
            println!(
                "  {} · {:?} · {:?} · {} · {} · {}",
                line(&card.title),
                card.kind,
                card.status,
                capture,
                line(&card.actor),
                line(&card.created_at)
            );
            if let Some(day) = &card.occurred_on {
                println!("    Reported date: {}", line(day));
            }
            println!("    {}", line(&card.summary));
            if !card.rationale.is_empty() {
                println!("    Why: {}", line(&card.rationale));
            }
            for task in &card.open_work {
                println!("    Open: {}", line(task));
            }
            for item in &card.verification {
                println!("    Reported verification: {}", line(item));
            }
            if let Some(key) = &card.earlier_key {
                println!("    Earlier version: {key}");
            }
            if let Some(key) = &card.replaces_key {
                println!(
                    "    {}: {key}",
                    if card.status == rusty_knowledge::projects::RecordStatus::Proposed {
                        "Proposes replacing"
                    } else {
                        "Replaces"
                    }
                );
            }
            println!(
                "    {}{}",
                card.key,
                if card.clipped {
                    " · excerpt; open for details"
                } else {
                    ""
                }
            );
        }
    }
    if let Some(turn) = &brief.exchange {
        println!(
            "\nLatest recorded prompt · {} · {} · {:?}",
            line(&turn.source),
            utc(turn.prompt.timestamp_ms)?,
            turn.prompt.time_basis
        );
        println!("  {}\n    {}", line(&turn.prompt.excerpt), turn.prompt.key);
        if let Some(reply) = &turn.reply {
            println!(
                "  Assistant reply, not verification · {} · {:?}\n    {}\n    {}",
                utc(reply.timestamp_ms)?,
                reply.time_basis,
                line(&reply.excerpt),
                reply.key
            );
        } else {
            println!("  No same-turn reply found in the sample.");
        }
    }
    if brief.offset == 0 {
        println!(
            "\nRecent attempts · checked {} of {} events · {} lookups skipped",
            c.events_checked, c.events_available, c.skipped_lookups
        );
        if c.activity_limited {
            println!("  Limited window. Open the timeline for older evidence.");
        }
        if brief.attempts.is_empty() {
            println!("  No failure or command outcome in this sample.");
        }
        for item in &brief.attempts {
            println!(
                "  {} · {:?} · {} · {} · {}",
                utc(item.timestamp_ms)?,
                item.time_basis,
                line(&item.outcome),
                line(&item.source),
                line(&item.title)
            );
            println!("    {}", item.key);
            if let Some(next) = &item.later {
                println!(
                    "    Later same command: {} · {} · {} (not proof of a fix)",
                    utc(next.timestamp_ms)?,
                    line(&next.outcome),
                    next.key
                );
            }
        }
    }
    if let Some(cursor) = &brief.next_cursor {
        println!(
            "\nMore records: trusticanum resume{remote} --project {} --cursor {cursor}",
            brief.project_id
        );
    }
    println!(
        "\nOpen a source: trusticanum recall read{remote} --project {} KEY",
        brief.project_id
    );
    if !brief.decisions.is_empty() || !brief.updates.is_empty() {
        println!(
            "Check a record’s citations: trusticanum recall check{remote} --project {} RECORD_KEY",
            brief.project_id
        );
    }
    Ok(())
}
