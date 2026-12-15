# Assistant activity and historical transcripts

Trusticanum 0.9 can observe live work from **Codex** and **Claude Code**, and can
import selected existing local sessions. A project does not need Git. Neither
integration modifies project files, requires the desktop to stay open, or uses
an additional AI service for search.

## Start with an approved project

In the AppImage, open the project and choose **Overview → Activity → Record activity…**. Review the
folder and destination before enabling it. For Codex or Claude Code, use
**History → Settings → Assistant integrations**, then **Set up Codex** or
**Set up Claude Code** and **Install and allow**. The packaged helper works
with the desktop closed. Review hook trust in the assistant itself; neither
installation nor folder approval trusts hooks for you.

On a headless client:

```sh
trusticanum add /absolute/path/to/payments
trusticanum integrate claude          # shows the settings and scope before installing
trusticanum integrate claude --check
```

Non-interactive setup only previews unless you explicitly add `--apply`.
Starting a new assistant session, registering a folder, joining a remote
workspace, and turning on recording are distinct actions. Keep the executable
at a stable path if installed from the CLI. After updating the executable,
restart Claude Code, inspect the installed Trusticanum entries through
`/hooks`, and **start a fresh main conversation** in the approved folder.
Existing rules or Claude Code organizational policy can still prevent hooks
from running. `trusticanum status` distinguishes hook definitions on disk from
activity actually seen by Trusticanum.

`trusticanum integrate claude --remove` stops Claude capture and removes only
matching hooks in the user's `settings.json` (`$CLAUDE_CONFIG_DIR` or
`$HOME/.claude`). It does not stop Codex, remove another integration's settings,
delete activity, or revoke folder approvals. Use
`trusticanum journal claude disable` to leave the hooks in place but stop
collecting, or `trusticanum journal pause` to stop new local capture and imports
from both assistants. Existing queues and remote delivery are separate.

### What's retained

| Source in the event | Evidence potentially available | Limits |
|---|---|---|
| `codex` | Submitted prompts, replies, interruptions, supported shell results and patches | See the [Codex connector workflow](headless-journal.md#capture-codex-as-work-happens). |
| `claude` | Main-session prompts, replies, interruptions, foreground Bash command text and supported results, including tool-reported failures | Hooks never open chat history or fetch missing output. An error reported by Claude is **not** a measured process exit code. |
| `codex_transcript`, `claude_transcript` | Visible selected messages and supported command results already in the selected file | Imported evidence describes what the file says, not independent proof the command ran or a complete activity history. |

Claude Code support targets an installation with the documented hook events,
including `Interrupt` (Claude Code 2.1.335 or later). Trusticanum binds events
to a fresh session started with recording authorized, and pairs foreground
Bash results with a pre-tool event in the same observed turn. Resumes, forks,
custom agents, subagents, unsupported tools, background commands, remote/cloud
hooks and unroutable tails are not recorded by this connector. If a folder
approval or pause state changes during a conversation, start a fresh session.
Use one project per conversation; trust the selected project's assistant and
tools. Routing gates where a session can be recorded, **not** what a shell
command can read. A provider can omit, truncate or summarize output before
Trusticanum sees it. Use [the explicit command runner](headless-journal.md#run-a-command-once)
when you need separately measured streams and process status.

## Bring one earlier session into the workspace

Wait until the session file is complete. Select a single local JSON Lines file:
a Codex rollout or a Claude Code session. You do not need to turn on any
assistant hooks to import it.

On desktop, go to **History → Settings → Assistant integrations → Import an
earlier session**. Pick the assistant and the approved folder, then **Choose
transcript to review…**. Select **Import on this device** after reviewing the
scope. To queue a copy on an existing writable owner connection, select the
option to also send the session before reviewing, then choose **Import and
send**. This does not publish to a shared project.

On a headless client:

```sh
# Read-only review of the selected file, project, date range and import count.
trusticanum journal import-transcript codex /path/to/rollout.jsonl --folder /absolute/path/to/payments

# Copy the confirmation from that review. The disclosed events stay local.
trusticanum journal import-transcript codex /path/to/rollout.jsonl \
  --folder /absolute/path/to/payments --apply --confirm REVIEWED_CONFIRMATION
```

Use `claude` instead of `codex` for a Claude Code session. The source must have
one session identity and its recorded working directories must still resolve
inside the selected **directly approved** folder, outside exclusions. An import
from a moved checkout cannot be silently reassigned to a different project.
Select a regular file, up to 32 MiB; the importer never crawls your provider
folders, follows a final symlink, invokes either assistant, or loads credentials
or attachments from neighboring files.

Review shows available source dates, supported event count, how many were
already retained or redacted, and skipped lines. No raw text is printed by the
preview: inspect and consent to the actual selected source first. A dry run is
read-only. Apply is atomic and refuses changes to the reviewed bytes, redacted
projection, recording policy or destination. You can import the same source
again without adding identical occurrences on the same device. The importer
never edits a previously retained event; an edited conflicting record is an
error. Native source times are preserved to millisecond precision, and import
time is a separate observation clock. Similar evidence from a live hook and an
imported transcript remains distinct because they have different provenance.

Imported sessions are **local only by default**, even while live capture syncs
to a writable workspace. To send a selected transcript, repeat the review with
`--publish` and use the new confirmation together with `--publish --apply`
against the displayed server. This can queue already imported matching
occurrences without changing them. The destination must be connected and
send-and-receive. As elsewhere, confirmed delivery and an independent backup
are separate. The low-level SSH `--include-existing` option is a separate
explicit bulk action; it can queue **all** existing history from that device,
not just the file last reviewed.

### Import a copied Codex fork without repeating shared history

Review and apply the original standalone Codex transcript on the **same
device and project** first. Then review the copied fork's JSONL as a separate
session. The importer requires a declared parent and an exact match of the
supported evidence and explicit boundaries in one or more complete turns,
starting at the beginning of that parent's retained history. A new visible
prompt in a distinct turn must start the branch. Matching command text or
output alone does not establish ancestry; running the same command again in a
new turn stays a separate occurrence.

The review shows the parent session, the shared turn and event counts, and
the last inherited citation. Only the branch's own events are imported or
queued for upload. Use the existing parent session to read or separately
publish its activity. Older local imports can be reviewed and applied again
to verify their turn boundaries without adding duplicate events.

The proof is local to the importing device. It is not a copy of the rollout,
a claim about omitted provider content, or a synchronized lineage graph.
Referenced histories (`history_base`), nested forks, subagents, ambiguous
tool-call IDs, and inherited evidence altered, redacted, or lacking complete
turn boundaries are not inferred. Importing a standalone legacy transcript
still does not require explicit turn boundaries.

### Review a transcript through MCP

On a Unix device with an existing approved folder, start a separate stdio session. Use the actual project ID from `trusticanum activity`. The host chooses **one file**, its provider, the approved directory and project. The tool cannot expand to a directory of transcripts.

```sh
trusticanum transcript-mcp --file /private/reviewed/session.jsonl \
  --folder /work/payments --assistant codex --project "$project"
```

- Call `review_transcript` with `{}`. The response has the same review metadata and `confirmation` as the CLI, including paths, project, time range and destination, **not** a transcript body. Inspect the source separately. For a copied Codex fork the launcher must additionally pin `--parent PARENT_SESSION_ID`; the proof rules above still apply.
- To authorize a local copy, start with `--allow-writes`, review again and call `import_transcript` with `{"confirmation":"<exact current hash>"}`. A stale selection needs a new review. A paired writer still defaults to a local import.
- To authorize upload, launch with `--allow-writes --publish --server "$server_id"`. Verify `publish_to`, then use the new confirmation. This queues the reviewed occurrences for the selected writable HTTPS workspace; check `trusticanum status` for delivery. It is not a backup receipt.

The confirmation binds the proposed bytes and settings. It is **not** evidence that a person read them. Only run a write-enabled launcher for a trusted agent. Keep both transcript imports and ordinary capture out of projects you have not approved.

## Evidence and privacy

- Only supported visible text and known tool output is saved. Provider
  envelope fields, reasoning/thinking blocks, configuration and credential
  files, images, nested agent transcripts and arbitrary tool bodies are not
  copied. Examples of omitted history include external tool results, unverified
  branches, some synthetic context, material the provider compacted or
  withheld, and unknown future native formats.
- Visible prose, command arguments and logs can themselves include sensitive
  text. Literal environment-variable masking configured on the journal runs
  before storage, but cannot discover arbitrary secrets or remove copies kept
  by another tool. Never import sensitive material you have not reviewed or
  approve a conversation whose contents cannot be stored in plaintext. See
  [capture and redaction rules](headless-journal.md#what-is-recorded).
- From 0.10.0-alpha.1, overlapping configured values are masked as a union,
  including across read boundaries. Codex transcript command arrays are masked
  before JSON escaping, and a Claude tool identifier containing a configured
  value is rejected before it can enter pending state. This is not a general
  secret scanner. Upgrading does **not** rewrite past events, backups or
  provider transcripts. Review previously captured data before sharing it.
- A search hit or original quote is evidence, not a claim that the assistant
  was correct, a measured process result, or a reconstructed rationale.
  If a project joined late, the earliest imported date indicates available
  evidence only; it does not prove complete coverage from that point onward.
- **Upgrade the server, reading clients, and sync helpers to 0.9 before
  syncing Claude Code or transcript events.** Existing 0.8 data keeps its
  event IDs and evidence. Older binaries do not decode the new source tags or
  tool-failure metadata. Keep a verified pre-upgrade backup and do not point
  an older reader at history containing the new event sources.

### Continue automatic sync after upgrading from 0.8

Opening 0.9 desktop on an existing, opted-in device starts a new helper. On
a headless device, running `trusticanum sync --on` with the 0.9 executable has
the same effect. The new helper retires the legacy auto-sync preference and
waits in the background for the old worker to release its transfer lock. It
does not kill another process, remove a live lock, enable a manual-only
profile, reset receipts or change trusted hooks. A slow old transfer can
delay the handoff; check pending/confirmed receipts, and use **Sync now** or
`trusticanum sync` for one current-version pass. If automatic sync is no
longer running, retry `trusticanum sync --on` from 0.9.

Existing managed Codex hooks can continue recording with their old helper,
but that helper cannot restart 0.9 automatic syncing after a reboot. To
restore this convenience, explicitly reinstall the Codex integration from
0.9 (desktop **Activity settings** or `trusticanum integrate codex`), then
restart Codex and re-review the new executable in `/hooks`. Alternatively,
start the 0.9 app or run `trusticanum sync --on` after reboot. These steps do
not grant additional folders or rewrite history.

Provider reference: [Claude Code hook events and inputs](https://code.claude.com/docs/en/hooks),
[Claude Code user configuration](https://code.claude.com/docs/en/settings),
[Claude Code on-disk conversation history](https://code.claude.com/docs/en/how-claude-code-works),
and [Codex rollout persistence policy](https://github.com/openai/codex/blob/main/codex-rs/rollout/src/policy.rs).

## Check the integration without recording personal sessions

From the source checkout:

```sh
cargo test --locked --test assistant_history --test codex_hooks
```

These tests use local fixtures to check hook consent, transcript review, exclusions, timestamps and duplicate handling. They do not prove that a particular assistant installation has trusted a hook. After an intentional setup, confirm an actual non-sensitive event in the approved project before relying on capture. [Check delivery and publication separately](recall.md#check-a-handoff-before-leaving-a-project).
