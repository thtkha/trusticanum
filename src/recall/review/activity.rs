//! Evidence links are deliberately narrower than chronological proximity.
//! Keep raw observations in the journal even when omitted from a work review.
use std::collections::BTreeMap;

use anyhow::Result;

use super::{Draft, Row, Window, clip, digest};
use crate::journal::{Event, Journal, Kind, Source};
use crate::recall::{lookup, sources::label};

fn describe(event: &Event) -> Result<(String, String, String)> {
    let h = &event.header;
    let e = &event.evidence;
    let title = if e.argv.is_empty() {
        e.tool
            .as_deref()
            .or_else(|| {
                e.text
                    .as_deref()?
                    .lines()
                    .find(|line| !line.trim().is_empty())
            })
            .map(|t| clip(t, 160))
            .unwrap_or(label(h.kind)?)
    } else {
        clip(&serde_json::to_string(&e.argv)?, 160)
    };
    let (kind, prefix) = match h.source {
        Source::Run | Source::Record => {
            let code = if let Some(n) = e.exit_code {
                format!("exit {n}")
            } else if let Some(n) = e.signal {
                format!("signal {n}")
            } else {
                format!(
                    "could not launch: {}",
                    e.spawn_error.as_deref().unwrap_or("unknown")
                )
            };
            if h.source == Source::Record {
                ("reported".into(), format!("Reported {code}"))
            } else {
                (
                    if e.exit_code == Some(0) {
                        "passed"
                    } else {
                        "failure"
                    }
                    .into(),
                    format!("Measured {code}"),
                )
            }
        }
        _ if e.tool_reported_error => (
            "tool_error".into(),
            "Assistant tool reported an error".into(),
        ),
        _ if h.kind == Kind::Interruption => ("interruption".into(), "Interrupted".into()),
        _ if h.kind == Kind::Reply => ("reply".into(), "Assistant reply, not verification".into()),
        _ => (label(h.kind)?, label(h.kind)?),
    };
    let snippet = [&e.stderr, &e.stdout]
        .into_iter()
        .find(|v| !v.trim().is_empty())
        .map(String::as_str)
        .or(e.text.as_deref())
        .unwrap_or_default();
    let text = if snippet.is_empty() {
        prefix
    } else {
        format!("{prefix} · {}", clip(snippet, 340))
    };
    Ok((kind, title, text))
}

fn signature(event: &Event) -> Result<String> {
    let h = &event.header;
    Ok(digest(&serde_json::to_vec(&(
        &h.project_id,
        &h.device_id,
        &h.session_id,
        &h.actor,
        &event.evidence.argv,
    ))?))
}

pub(super) fn add(draft: &mut Draft, w: Window<'_>, journal: &Journal) -> Result<()> {
    let mut turns = BTreeMap::<_, Vec<usize>>::new();
    let mut commands = BTreeMap::<_, Vec<usize>>::new();
    // A check run *after* the period is a link, never another measured
    // result inside the original week. Ignore ambiguous equal-time matches.
    let mut retries = BTreeMap::<String, (i64, Option<String>)>::new();
    journal.visit_review_window(
        w.project,
        w.since,
        w.until,
        w.known.unwrap_or(i64::MAX),
        w.known,
        |event, seen, late_by_order| {
            let h = &event.header;
            let e = &event.evidence;
            let at = h.occurred_at_ms.unwrap_or(h.observed_at_ms);
            if at >= w.until {
                if h.source == Source::Run
                    && !e.redacted
                    && !lookup::is_lookup(e)
                    && w.known
                        .is_none_or(|cut| at < cut && seen.is_some_and(|ms| ms < cut))
                {
                    let signature = signature(&event)?;
                    let entry = retries.entry(signature).or_insert((i64::MAX, None));
                    if at < entry.0 {
                        *entry = (at, Some(format!("event:{}", h.event_id)));
                    } else if at == entry.0 {
                        entry.1 = None;
                    }
                }
                return Ok(());
            }
            if seen.is_none() {
                draft.totals.unknown_arrivals += 1;
            }
            if w.known
                .is_some_and(|cutoff| seen.is_none_or(|ms| ms >= cutoff))
            {
                return Ok(());
            }
            if lookup::is_lookup(e) {
                draft.totals.skipped_lookups += 1;
                return Ok(());
            }
            let (kind, title, text) = describe(&event)?;
            let hash = digest(&serde_json::to_vec(&event)?);
            draft.totals.events += 1;
            draft.totals.failures += usize::from(kind == "failure");
            draft.totals.passed += usize::from(kind == "passed");
            let index = draft.push(
                Row {
                    project_id: h.project_id.clone(),
                    key: format!("event:{}", h.event_id),
                    kind,
                    title,
                    text,
                    at_ms: at,
                    seen_ms: seen,
                    source: label(h.source)?,
                    actor: h.actor.clone(),
                    late: late_by_order || seen.is_some_and(|ms| ms >= w.until),
                    late_by_order,
                    ..Default::default()
                },
                &hash,
            )?;
            if let Some(turn) = &h.turn_id {
                let key = digest(&serde_json::to_vec(&(
                    &h.project_id,
                    h.source,
                    &h.device_id,
                    &h.session_id,
                    turn,
                ))?);
                turns.entry(key).or_default().push(index);
            }
            if h.source == Source::Run && !e.redacted {
                let key = signature(&event)?;
                commands.entry(key).or_default().push(index);
            }
            Ok(())
        },
    )?;
    let rows = &mut draft.items;
    for group in turns.values() {
        let mut prompts = group.iter().copied().filter(|i| rows[*i].kind == "prompt");
        let Some(prompt) = prompts.next() else {
            continue;
        };
        if prompts.next().is_some() {
            continue;
        } // ambiguous reused turn
        let question = rows[prompt].key.clone();
        for &idx in group {
            if idx == prompt {
                continue;
            }
            let key = rows[idx].key.clone();
            rows[idx].link(&question, "prompt in same turn");
            rows[prompt].link(&key, "same turn");
        }
    }
    for (signature, group) in &mut commands {
        group.sort_by_key(|i| rows[*i].at_ms);
        for &idx in group.iter() {
            if rows[idx].kind != "failure" {
                continue;
            }
            let next = group.partition_point(|j| rows[*j].at_ms <= rows[idx].at_ms);
            let Some(&j) = group.get(next) else {
                if let Some((_, Some(key))) = retries.get(signature) {
                    rows[idx].link(key, "same command after the period, not proof of a fix");
                }
                continue;
            };
            if group
                .get(next + 1)
                .is_some_and(|k| rows[*k].at_ms == rows[j].at_ms)
            {
                continue;
            }
            let key = rows[j].key.clone();
            rows[idx].link(&key, "later identical command, not proof of a fix");
        }
    }
    Ok(())
}
