//! Team credentials never imply access to the owner's paired workspace.
//! Reads are online. Writes pin a reviewed destination and an idempotency key.
use std::{
    io::{self, BufRead, IsTerminal, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rusty_knowledge::{
    journal::{
        Journal, https,
        team::{self, Action, Content},
    },
    mcp,
};

use crate::{print_json, setup_cli};

#[derive(clap::Args)]
pub(super) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args)]
struct Invite {
    /// Exact HTTPS origin supplied by the administrator (not a link containing the code).
    origin: String,
    /// Read one short invitation from a pipe rather than the hidden prompt.
    #[arg(long)]
    code_stdin: bool,
    #[arg(long)]
    ca: Option<PathBuf>,
}

#[derive(clap::Args)]
struct Mutation {
    /// The exact grant_id shown by team status.
    #[arg(long)]
    grant: String,
    /// New idempotency key. Reuse unchanged only to retry this operation.
    #[arg(long)]
    operation_id: String,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Inspect an invitation without claiming it or opening a local profile.
    Inspect(Invite),
    /// Confirm a single one-project device grant. Does not change personal capture or sync.
    Join {
        #[command(flatten)]
        invite: Invite,
        /// Pin the inspected grant_id (required with --code-stdin).
        #[arg(long)]
        grant: Option<String>,
    },
    /// Recheck the team, server, member, device and role online.
    Status,
    /// Current versions in this one shared project, optionally matching a phrase.
    List {
        #[arg(long)]
        query: Option<String>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Use the snapshot from the previous page when continuing.
        #[arg(long)]
        snapshot: Option<String>,
    },
    /// Open an exact shared: citation. No personal keys or filesystem paths.
    Read {
        key: String,
        /// Also check the current head, effective status and whether this conflict is unresolved.
        #[arg(long)]
        include_current: bool,
    },
    /// List immutable revisions and pending conflicts.
    History {
        record_id: String,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Use the snapshot from the previous page when continuing.
        #[arg(long)]
        snapshot: Option<String>,
    },
    /// Preview one local item in the selected project, before any sharing.
    Preview { key: String },
    /// Publish that exact reviewed packet, never the whole project.
    Share {
        key: String,
        #[arg(long)]
        reviewed: String,
        #[command(flatten)]
        mutation: Mutation,
    },
    /// Append an iteration or decision supplied as a JSON object on stdin.
    Write {
        #[command(flatten)]
        mutation: Mutation,
        /// The exact shared: key to revise. Omit for new records.
        #[arg(long)]
        base: Option<String>,
        /// The conflicting branch to reconcile against the current --base.
        #[arg(long, requires = "base")]
        resolves: Option<String>,
    },
    /// Run one named agent's project-scoped stdio MCP. Read-only unless opted in.
    Mcp {
        #[arg(long)]
        grant: String,
        #[arg(long)]
        allow_writes: bool,
        /// Additionally allow explicit local packet previews within this project.
        #[arg(long, requires = "allow_writes")]
        allow_local_preview: bool,
    },
    /// Show local destination metadata only, without confirming access.
    Saved,
    /// Forget a local credential offline. Does NOT revoke access on the server.
    Forget {
        #[arg(long)]
        grant: String,
    },
    /// Sign out this project membership. The server keeps shared versions.
    Logout {
        #[arg(long)]
        grant: String,
    },
}

fn invitation(args: Invite, join: bool, grant: Option<String>) -> Result<()> {
    let origin = https::canonical_origin(&args.origin)?;
    let code = if args.code_stdin {
        ensure!(
            !io::stdin().is_terminal() && (!join || grant.is_some()),
            "Pipe an invitation; joining from a pipe also requires the inspected --grant ID"
        );
        let mut line = String::new();
        io::stdin().lock().take(129).read_line(&mut line)?;
        ensure!(line.len() <= 128, "Invalid team invitation");
        line
    } else {
        ensure!(
            io::stdin().is_terminal() && io::stderr().is_terminal(),
            "Use a terminal or pipe one invitation with --code-stdin"
        );
        setup_cli::pairing::prompt_code()?
    };
    let ca = args.ca.or_else(https::configured_ca);
    let offer = https::preview_team(&origin, &code, ca.as_deref())?;
    if !join {
        return print_json(&offer);
    }
    if let Some(id) = grant {
        ensure!(
            id == offer.grant.grant_id,
            "Not the reviewed grant; no membership claimed"
        );
    } else {
        eprintln!("{}\n{}", origin, serde_json::to_string_pretty(&offer)?);
        if !setup_cli::confirmed(false, "Join only this shared project on this device?")? {
            return Ok(());
        }
    }
    let mut device = Journal::open_or_setup(&Journal::default_directory()?)?;
    print_json(&device.join_team(&origin, &code, ca.as_deref(), &offer)?)
}

fn note() -> Result<Content> {
    let mut bytes = Vec::new();
    io::stdin().lock().take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "Shared record input is too large");
    let content = serde_json::from_slice(&bytes)
        .ok()
        .context("Expected a JSON decision or iteration on stdin")?;
    ensure!(
        !matches!(content, Content::Evidence { .. }),
        "Use team preview and team share for evidence"
    );
    Ok(content)
}

pub(super) fn run(args: Args, selected: Option<&Path>) -> Result<()> {
    let command = match args.command {
        Command::Inspect(invite) => return invitation(invite, false, None),
        Command::Join { invite, grant } => return invitation(invite, true, grant),
        other => other,
    };
    let dir = Journal::default_directory()?;
    if let Command::Forget { grant } = &command {
        let device = Journal::open(&dir)?;
        let saved = device
            .team_client()?
            .context("No team credential on this profile")?;
        ensure!(
            saved.destination().grant.grant_id == *grant,
            "Membership changed. Check team saved before forgetting."
        );
        device.clear_team_credential(grant)?;
        return print_json(
            &serde_json::json!({"forgotten_locally":true,"server_revoked":false,"next":"Ask the workspace administrator to revoke this grant."}),
        );
    }
    if let Command::Logout { grant } = &command {
        Journal::open(&dir)?.leave_team(grant)?;
        return print_json(&serde_json::json!({"signed_out":true}));
    }
    let journal = Journal::open_read_only(&dir).context("Join a shared project first")?;
    let client = journal
        .team_client()?
        .context("No team connected. Inspect a device invitation with team inspect.")?;
    let grant = &client.destination().grant;
    let check = |m: &Mutation| -> Result<()> {
        ensure!(
            m.grant == grant.grant_id,
            "Destination changed. Check team status before writing"
        );
        Ok(())
    };
    let packet = |key: &str| -> Result<team::Preview> {
        client.status()?;
        let root = setup_cli::project_library(selected)?;
        let result = team::preview_local(&journal, Some(&root), grant, key)?;
        client.status()?;
        Ok(result)
    };
    let action = match command {
        Command::Saved => {
            return print_json(
                &serde_json::json!({"saved":client.destination(),"access_verified":false}),
            );
        }
        Command::Status => return print_json(client.status()?),
        Command::List {
            query,
            offset,
            snapshot,
        } => Action::List {
            query,
            offset,
            snapshot,
        },
        Command::Read {
            key,
            include_current,
        } => {
            if include_current {
                Action::ReadWithContext { key }
            } else {
                Action::Read { key }
            }
        }
        Command::History {
            record_id,
            offset,
            snapshot,
        } => Action::History {
            record_id,
            offset,
            snapshot,
        },
        Command::Preview { key } => {
            let preview = packet(&key)?;
            return print_json(
                &serde_json::json!({"destination":client.destination(),"packet":preview.packet,"reviewed":preview.reviewed}),
            );
        }
        Command::Share {
            key,
            reviewed,
            mutation,
        } => {
            check(&mutation)?;
            let p = packet(&key)?;
            ensure!(
                p.reviewed == reviewed,
                "Evidence or review digest changed. Nothing shared. Preview it again."
            );
            Action::Write {
                operation_id: mutation.operation_id,
                base: None,
                resolves: None,
                content: Box::new(Content::Evidence { packet: p.packet }),
                reviewed: Some(reviewed),
            }
        }
        Command::Write {
            mutation,
            base,
            resolves,
        } => {
            check(&mutation)?;
            Action::Write {
                operation_id: mutation.operation_id,
                base,
                resolves,
                content: Box::new(note()?),
                reviewed: None,
            }
        }
        Command::Mcp {
            grant,
            allow_writes,
            allow_local_preview,
        } => {
            let library = allow_local_preview
                .then(|| setup_cli::project_library(selected))
                .transpose()?;
            return mcp::team::run(&journal, &grant, allow_writes, library);
        }
        Command::Inspect(_)
        | Command::Join { .. }
        | Command::Logout { .. }
        | Command::Forget { .. } => unreachable!(),
    };
    print_json(&client.request(grant, action)?)
}
