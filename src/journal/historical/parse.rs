use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::Value;

use super::{MAX_EVENTS, MAX_LINE, MAX_LINES, Provider, lineage};
use crate::journal::assistant::{Observation, coverage};
use crate::journal::capture::Redactor;
use crate::journal::{Evidence, Kind, StreamState, digest, validate_id};

pub(super) struct Parsed {
    pub session: String,
    pub paths: BTreeSet<PathBuf>,
    pub skipped_lines: usize,
    pub observations: Vec<Observation>,
    pub lineage: Option<lineage::Layout>,
}

#[derive(Default)]
struct Parser {
    session: String,
    paths: BTreeSet<PathBuf>,
    turn: Option<String>,
    pending: BTreeMap<String, Pending>,
    calls: BTreeSet<String>,
    results: BTreeSet<String>,
    paginated_codex: bool,
}

struct Pending {
    turn: String,
    command: String,
}

pub(super) fn transcript(
    db: &Connection,
    provider: Provider,
    bytes: &[u8],
    redactor: &Redactor,
) -> Result<Parsed> {
    let mut parser = Parser::default();
    let mut lineage = matches!(provider, Provider::Codex).then(lineage::Layout::default);
    let mut observations = Vec::new();
    let mut skipped_lines = 0;
    let rows = bytes.strip_suffix(b"\n").context("Incomplete transcript")?;
    for (number, line) in rows.split(|b| *b == b'\n').enumerate() {
        ensure!(
            number < MAX_LINES && line.len() <= MAX_LINE,
            "Transcript row limit reached"
        );
        if line.iter().all(u8::is_ascii_whitespace) {
            skipped_lines += 1;
            continue;
        }
        let row: Value = serde_json::from_slice(line)
            .ok()
            .with_context(|| format!("Malformed JSONL at line {}", number + 1))?;
        ensure!(
            row.is_object(),
            "Expected an object at transcript line {}",
            number + 1
        );
        let pending = !parser.pending.is_empty();
        let mut picked = match provider {
            Provider::Codex => {
                let layout = lineage.as_mut().expect("Codex lineage initialized");
                parser.codex(&row, number, redactor, layout)
            }
            Provider::Claude => parser.claude(&row, number, redactor),
        }
        .with_context(|| format!("Unsupported or ambiguous transcript row {}", number + 1))?;
        if let Some(layout) = &mut lineage {
            layout.observe(db, &row, observations.len(), &picked, pending)?;
        }
        if picked.is_empty() {
            skipped_lines += 1;
            continue;
        }
        ensure!(
            picked.len() + observations.len() <= MAX_EVENTS,
            "Too many supported observations in one file"
        );
        let time = source_time(
            db,
            str_at(&row, "timestamp").context("Missing transcript timestamp")?,
        )?;
        for event in &mut picked {
            event.occurred_at_ms = Some(time);
        }
        observations.extend(picked);
    }
    ensure!(
        !parser.session.is_empty(),
        "Transcript has no session identity for the selected provider"
    );
    ensure!(
        !observations.is_empty(),
        "No supported evidence in this transcript"
    );
    Ok(Parsed {
        session: parser.session,
        paths: parser.paths,
        skipped_lines,
        observations,
        lineage,
    })
}

impl Parser {
    fn identify(&mut self, id: &str) -> Result<()> {
        validate_id(id)?;
        ensure!(
            self.session.is_empty() || self.session == id,
            "Expected exactly one provider session"
        );
        self.session = id.into();
        Ok(())
    }

    fn path(&mut self, value: &str) -> Result<()> {
        let path = if value.starts_with("file://") {
            url::Url::parse(value)
                .ok()
                .filter(|url| url.query().is_none() && url.fragment().is_none())
                .and_then(|url| url.to_file_path().ok())
                .context("Non-local working directory URI")?
        } else {
            PathBuf::from(value)
        };
        ensure!(
            path.is_absolute(),
            "Transcript working directory must be absolute"
        );
        self.paths.insert(path);
        Ok(())
    }

    fn start_turn(&mut self, turn: String) {
        self.pending.clear();
        self.turn = Some(turn);
    }

    fn codex(
        &mut self,
        row: &Value,
        n: usize,
        redactor: &Redactor,
        lineage: &mut lineage::Layout,
    ) -> Result<Vec<Observation>> {
        let payload = &row["payload"];
        let kind = str_at(payload, "type");
        let event = match str_at(row, "type") {
            Some("session_meta") => {
                let id = str_at(payload, "id").context("Missing Codex thread ID")?;
                redactor.check(id)?;
                if let Some(parent) = str_at(payload, "forked_from_id") {
                    redactor.check(parent)?;
                }
                if lineage.metadata(payload, id)? {
                    self.identify(id)?;
                    self.paginated_codex = str_at(payload, "history_mode") == Some("paginated");
                }
                self.path(str_at(payload, "cwd").context("Missing Codex working directory")?)?;
                None
            }
            Some("turn_context") => {
                if let Some(path) = str_at(payload, "cwd") {
                    self.path(path)?;
                }
                None
            }
            Some("event_msg") => {
                ensure!(
                    !self.session.is_empty(),
                    "Expected the Codex session header first"
                );
                match kind {
                    Some("task_started" | "turn_started") => {
                        self.start_turn(codex_turn(payload, n));
                        None
                    }
                    Some("user_message") if !self.paginated_codex => {
                        let turn = self
                            .turn
                            .clone()
                            .filter(|turn| !turn.starts_with("legacy:"))
                            .unwrap_or_else(|| format!("legacy:{n}"));
                        self.start_turn(turn.clone());
                        msg(
                            Kind::Prompt,
                            n,
                            0,
                            format!("line:{n}"),
                            turn,
                            str_at(payload, "message")
                                .filter(|s| is_chat_text(s))
                                .map(str::to_owned),
                        )
                    }
                    Some("agent_message") if !self.paginated_codex => msg(
                        Kind::Reply,
                        n,
                        0,
                        format!("line:{n}"),
                        self.fallback_turn(n),
                        str_at(payload, "message")
                            .filter(|s| is_chat_text(s))
                            .map(str::to_owned),
                    ),
                    Some("turn_aborted") => {
                        let turn = self.turn.take().unwrap_or_else(|| codex_turn(payload, n));
                        self.pending.clear();
                        Some(observation(
                            Kind::Interruption,
                            n,
                            0,
                            format!("line:{n}"),
                            turn,
                            None,
                        ))
                    }
                    Some("task_complete" | "turn_complete" | "turn_completed") => {
                        self.turn = None;
                        self.pending.clear();
                        None
                    }
                    Some("item_completed") => self.codex_item(payload, n, redactor)?,
                    _ => None,
                }
            }
            Some("response_item") if !self.paginated_codex => {
                ensure!(
                    !self.session.is_empty(),
                    "Expected the Codex session header first"
                );
                match kind {
                    Some("function_call" | "custom_tool_call") => {
                        let call = self.call(str_at(payload, "call_id"), redactor)?;
                        if kind == Some("function_call")
                            && let (Some(id), Some(args), Some(turn), Some("exec_command")) = (
                                call,
                                str_at(payload, "arguments"),
                                self.turn.clone(),
                                str_at(payload, "name"),
                            )
                        {
                            let parsed: Value = serde_json::from_str(args)
                                .ok()
                                .context("Invalid Codex command input")?;
                            if let Some(cwd) = str_at(&parsed, "workdir") {
                                self.path(cwd)?;
                            }
                            if !truthy(&parsed, "tool_target_is_remote")
                                && let Some(command) = str_at(&parsed, "cmd")
                            {
                                self.pending.insert(
                                    id,
                                    Pending {
                                        turn,
                                        command: command.into(),
                                    },
                                );
                            }
                        }
                        None
                    }
                    Some("function_call_output" | "custom_tool_call_output") => {
                        let match_ = self.result(str_at(payload, "call_id"), redactor)?;
                        ensure!(
                            match_.is_none() || kind == Some("function_call_output"),
                            "Conflicting Codex tool result type"
                        );
                        match_.map(|p| {
                            result(
                                n,
                                0,
                                format!("line:{n}"),
                                p.turn,
                                "exec_command",
                                p.command,
                                output_text(&payload["output"]),
                                false,
                            )
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        Ok(event.into_iter().collect())
    }

    fn codex_item(
        &mut self,
        payload: &Value,
        n: usize,
        redactor: &Redactor,
    ) -> Result<Option<Observation>> {
        let item = &payload["item"];
        let turn = codex_turn(payload, n);
        let id = str_at(item, "id")
            .map(|id| format!("item:{}", digest(id.as_bytes())))
            .unwrap_or_else(|| format!("line:{n}"));
        Ok(match str_at(item, "type") {
            Some("UserMessage") => {
                self.start_turn(turn.clone());
                msg(Kind::Prompt, n, 0, id, turn, text_blocks(&item["content"]))
            }
            Some("AgentMessage") => msg(Kind::Reply, n, 0, id, turn, text_blocks(&item["content"])),
            Some("CommandExecution")
                if matches!(str_at(item, "status"), Some("completed" | "failed")) =>
            {
                // PathUri is a local file URI in current rollouts. Reject a
                // cross-project command even if the session itself was local.
                self.path(str_at(item, "cwd").context("Missing Codex command working directory")?)?;
                let args = item["command"]
                    .as_array()
                    .context("Missing command arguments")?;
                // Redact the source argument, not its later escaped JSON form.
                // Quotes, backslashes and control characters can hide a match.
                let mut redacted = false;
                let mut command = Vec::with_capacity(args.len());
                for arg in args {
                    let mut arg = arg.as_str().context("Invalid command argument")?.to_owned();
                    redacted |= redactor.redact(&mut arg);
                    command.push(arg);
                }
                let mut event = result(
                    n,
                    0,
                    id,
                    turn,
                    "exec_command",
                    serde_json::to_string(&command)?,
                    str_at(item, "aggregated_output").map(str::to_owned),
                    str_at(item, "status") == Some("failed")
                        || item["exit_code"].as_i64().is_some_and(|code| code != 0),
                );
                event.evidence.redacted = redacted;
                Some(event)
            }
            _ => None,
        })
    }

    fn claude(&mut self, row: &Value, n: usize, redactor: &Redactor) -> Result<Vec<Observation>> {
        let Some(role @ ("user" | "assistant")) = str_at(row, "type") else {
            return Ok(Vec::new());
        };
        if [
            "isSidechain",
            "isMeta",
            "isCompactSummary",
            "isVisibleInTranscriptOnly",
        ]
        .iter()
        .any(|key| truthy(row, key))
        {
            return Ok(Vec::new());
        }
        self.identify(str_at(row, "sessionId").context("Missing Claude session ID")?)?;
        self.path(str_at(row, "cwd").context("Missing Claude working directory")?)?;
        let message = &row["message"];
        ensure!(
            str_at(message, "role") == Some(role),
            "Conflicting Claude message role"
        );
        let uuid = str_at(row, "uuid").context("Missing Claude message identity")?;
        validate_id(uuid)?;
        let content = &message["content"];
        let mut picked = Vec::new();
        let prefix = format!("message:{}", digest(uuid.as_bytes()));
        if let Some(text) = text_blocks(content) {
            if role == "user" {
                self.start_turn(format!("turn:{}", digest(uuid.as_bytes())));
            }
            let kind = if role == "user" {
                Kind::Prompt
            } else {
                Kind::Reply
            };
            if let Some(event) = msg(
                kind,
                n,
                0,
                prefix.clone(),
                self.fallback_turn(n),
                Some(text),
            ) {
                picked.push(event);
            }
        }
        let Some(blocks) = content.as_array() else {
            return Ok(picked);
        };
        ensure!(blocks.len() < 65_536, "Too many blocks in one message");
        for (index, block) in blocks.iter().enumerate() {
            match (role, str_at(block, "type")) {
                ("assistant", Some("tool_use")) => {
                    let input = &block["input"];
                    let call = self.call(str_at(block, "id"), redactor)?;
                    if let (Some(id), Some(command), Some(turn), Some("Bash")) = (
                        call,
                        str_at(input, "command"),
                        self.turn.as_ref(),
                        str_at(block, "name"),
                    ) && !truthy(input, "run_in_background")
                    {
                        self.pending.insert(
                            id,
                            Pending {
                                turn: turn.clone(),
                                command: command.into(),
                            },
                        );
                    }
                }
                ("user", Some("tool_result")) => {
                    if let Some(p) = self.result(str_at(block, "tool_use_id"), redactor)? {
                        picked.push(result(
                            n,
                            index + 1,
                            format!("{prefix}:{index}"),
                            p.turn,
                            "Bash",
                            p.command,
                            output_text(&block["content"]),
                            truthy(block, "is_error"),
                        ));
                    }
                }
                _ => {}
            }
        }
        Ok(picked)
    }

    fn call(&mut self, id: Option<&str>, redactor: &Redactor) -> Result<Option<String>> {
        let Some(id) = id else {
            return Ok(None);
        };
        validate_id(id).context("Invalid transcript tool identity")?;
        redactor.check(id)?;
        let id = digest(id.as_bytes());
        ensure!(
            !self.results.contains(&id) && self.calls.insert(id.clone()),
            "Ambiguous transcript tool call identity"
        );
        Ok(Some(id))
    }

    fn result(&mut self, id: Option<&str>, redactor: &Redactor) -> Result<Option<Pending>> {
        let Some(id) = id else {
            return Ok(None);
        };
        validate_id(id).context("Invalid transcript tool identity")?;
        redactor.check(id)?;
        let id = digest(id.as_bytes());
        ensure!(
            self.results.insert(id.clone()),
            "Ambiguous transcript tool result identity"
        );
        Ok(self.pending.remove(&id))
    }

    fn fallback_turn(&self, sequence: usize) -> String {
        self.turn
            .clone()
            .unwrap_or_else(|| format!("unbound:{sequence}"))
    }
}

pub(super) fn str_at<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str()
}

fn truthy(object: &Value, key: &str) -> bool {
    object.get(key).and_then(Value::as_bool) == Some(true)
}

fn is_chat_text(text: &str) -> bool {
    // Drop known synthetic user-context wrappers instead of treating them
    // as human prompts. Never traverse nested metadata or reasoning blocks.
    !text.trim().is_empty()
        && ![
            "<system-reminder>",
            "<environment_context>",
            "<local-command-",
            "<command-name>",
            "<local-command-caveat>",
        ]
        .iter()
        .any(|marker| text.contains(marker))
}

fn text_blocks(value: &Value) -> Option<String> {
    string_blocks(value, is_chat_text)
}

fn output_text(value: &Value) -> Option<String> {
    string_blocks(value, |_| true)
}

fn string_blocks(value: &Value, include: impl Fn(&str) -> bool) -> Option<String> {
    if let Some(text) = value.as_str() {
        return include(text).then(|| text.to_owned());
    }
    let parts: Vec<_> = value
        .as_array()?
        .iter()
        .filter(|block| {
            matches!(
                str_at(block, "type"),
                Some("text" | "Text" | "input_text" | "output_text")
            )
        })
        .filter_map(|block| str_at(block, "text").filter(|text| include(text)))
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn codex_turn(payload: &Value, seq: usize) -> String {
    str_at(payload, "turn_id")
        .map(|id| format!("turn:{}", digest(id.as_bytes())))
        .unwrap_or_else(|| format!("legacy:{seq}"))
}

fn observation(
    kind: Kind,
    n: usize,
    slot: usize,
    id: String,
    turn: String,
    text: Option<String>,
) -> Observation {
    Observation {
        kind,
        turn,
        id,
        sequence: Some((n * 65_536 + slot) as i64),
        occurred_at_ms: None,
        evidence: Evidence {
            text_state: text
                .as_deref()
                .map(|text| coverage(text, StreamState::SourceBounded)),
            text,
            stdout_state: StreamState::Unavailable,
            stderr_state: StreamState::Unavailable,
            ..Default::default()
        },
    }
}

fn msg(
    kind: Kind,
    n: usize,
    slot: usize,
    id: String,
    turn: String,
    text: Option<String>,
) -> Option<Observation> {
    Some(observation(kind, n, slot, id, turn, Some(text?)))
}

#[allow(clippy::too_many_arguments)]
fn result(
    n: usize,
    slot: usize,
    id: String,
    turn: String,
    tool: &str,
    command: String,
    output: Option<String>,
    failed: bool,
) -> Observation {
    let mut event = observation(Kind::Command, n, slot, id, turn, Some(command));
    event.evidence.tool = Some(tool.into());
    event.evidence.tool_reported_error = failed;
    if let Some(output) = output {
        event.evidence.stdout_state = coverage(&output, StreamState::SourceBounded);
        event.evidence.stdout = output;
        event.evidence.combined_output = true;
    }
    event
}

pub(super) fn source_time(db: &Connection, stamp: &str) -> Result<i64> {
    // SQLite already supports ISO offsets and fractional seconds. Require an
    // explicit zone and a valid Gregorian date rather than normalizing invalid
    // dates or falling back to the importing device's clock.
    let raw = stamp.as_bytes();
    let digits = |part: &[u8]| part.iter().all(u8::is_ascii_digit);
    ensure!(
        (20..40).contains(&raw.len())
            && digits(&raw[..4])
            && raw[4] == b'-'
            && digits(&raw[5..7])
            && raw[7] == b'-'
            && digits(&raw[8..10])
            && raw[10] == b'T'
            && digits(&raw[11..13])
            && raw[13] == b':'
            && digits(&raw[14..16])
            && raw[16] == b':'
            && digits(&raw[17..19])
            && &raw[11..13] < b"24".as_slice()
            && &raw[14..16] < b"60".as_slice()
            && &raw[17..19] < b"60".as_slice(),
        "Expected an ISO-8601 transcript timestamp"
    );
    let end = if raw.last() == Some(&b'Z') {
        raw.len() - 1
    } else {
        let tz = raw.len() - 6;
        ensure!(
            tz >= 19
                && matches!(raw[tz], b'+' | b'-')
                && raw[tz + 3] == b':'
                && digits(&raw[tz + 1..tz + 3])
                && digits(&raw[tz + 4..]),
            "Expected an explicit transcript timestamp zone"
        );
        tz
    };
    ensure!(
        end == 19 || end > 20 && raw[19] == b'.' && digits(&raw[20..end]),
        "Invalid transcript timestamp fraction"
    );
    // Keep source precision up to, but not beyond, milliseconds; do not
    // round a row dated 23:59:59.9998 into tomorrow.
    let millis = if end > 19 {
        raw[20..end]
            .iter()
            .take(3)
            .zip([100, 10, 1])
            .map(|(digit, weight)| i64::from(digit - b'0') * weight)
            .sum()
    } else {
        0
    };
    let whole = format!("{}{}", &stamp[..19], &stamp[end..]);
    db.query_row(
        "SELECT CASE WHEN date(substr(?1,1,10),'+0 days')=substr(?1,1,10)
              THEN unixepoch(?1)*1000 END",
        [whole],
        |r| r.get::<_, Option<i64>>(0),
    )?
    .map(|whole| whole + millis)
    .filter(|time| *time >= 0)
    .context("Invalid transcript timestamp")
}
