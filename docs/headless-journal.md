# Trusticanum headless journal

For [multi-folder projects](multiple-folders.md), [Claude Code and historical sessions](assistant-history.md), [remote browsing](remote-browse.md) or [unified evidence search and MCP](recall.md), see the 0.9 guides. The event-oriented commands here still work.

**Question this build answers:** “What failed, when, and how many times did we actually try it?” The journal keeps observed results separate from a person's explanation or an agent's later interpretation. An error that says a package was not found on the search path does not prove it was never installed.

The same Rust executable runs on the development machine, the HTTPS or SSH receiver and a replacement machine. A local journal works without a desktop, assistant, search index or Git repository. Remote delivery, Codex hooks and Claude Code hooks are separate opt-ins. Pair a server before relying on recovery from device loss. Activity sync does **not** upload your working files, documents, Git repositories or unobserved reasoning. [Publish a reviewed document snapshot separately and back up the running server](workspace-recovery.md).

## Try it without recording your work

From the checkout on Linux, use two private temporary journals and an empty project. Neither invocation changes the default profile. Only the deliberately failed test commands are recorded.

```sh
cargo build --locked --bin trusticanum
rk="$PWD/target/debug/trusticanum"
(
  set -eu
  umask 077
  demo=$(mktemp -d)
  echo "Disposable demo: $demo"
  mkdir "$demo/project"
  cd "$demo/project"
  source_journal() { "$rk" journal --dir "$demo/source" "$@"; }
  reader() { "$rk" journal --dir "$demo/replacement" "$@"; }
  source_journal init --workspace rehearsal
  source_journal link demo
  for attempt in 1 2; do
    rc=0
    source_journal run --session build -- sh -c 'echo "result.txt is missing" >&2; exit 23' || rc=$?
    test "$rc" = 23
  done
  source_journal export --project demo >"$demo/history.jsonl"
  cd "$demo"
  reader init --workspace rehearsal
  reader import <history.jsonl
  reader import <history.jsonl
  reader export --project demo >recovered.jsonl
  cmp history.jsonl recovered.jsonl
  reader list --project demo --query 'result.txt is missing'
)
```

The first import inserts two events. The second reports two replays. The files should compare equal, and the final search should show two distinct attempts. Remove the printed disposable directory after inspection. For an actual deployment, [set up a receiver and rehearse a server restore](workspace-recovery.md). Keep a copy outside the host you intend to recover.

## Start using a project

On a new machine, `status`, `add`, `connect` or opening History sets up private local state on demand. **None of those alone installs Codex hooks.** If the device requires [literal-value redaction](#what-is-recorded), run the advanced initialization command below **first**.

```sh
"$rk" status                         # shows your device ID; no capture or server contact
"$rk" connect https://knowledge.example.org:8443   # optional, before the first event; code prompted separately
"$rk" add /path/to/payments          # approve one displayed project folder
"$rk" integrate codex                # optional consent; restart Codex and check /hooks
"$rk" status --json                  # full report, including routes and project IDs
```

- **Many projects:** `"$rk" add ~/Code --discover` reviews visible immediate subfolders, including names with spaces. It skips symlinks and does not watch for future folders. In a terminal answer the confirmation; without a terminal, `add` and `integrate codex` preview only. Use `--apply` for unattended approval only after reviewing the selection. Discovery runs again at apply time; choose individual paths when the parent is changing.
- **Same project in the desktop:** `add` reuses the linked project for that canonical directory, or creates one in the selected document library. It does not import the project tree. Existing manual history IDs are retained. The selection is validated as a batch: a conflicting route or exclusion rejects the new approvals. Duplicate projects pointing at one folder need a choice in Activity settings.
- **Desktop:** the gear opens **Activity settings**. In the project's **Overview → Activity**, choose **Record activity…** for a folder. A single-folder project also offers it in its **…** actions menu. **Stop recording** keeps the evidence. Moving, archiving or removing a project retires a matching direct project-and-path permission on this device. Separate manual routes, inherited coverage, exclusions and other devices are independent; check **Project recording** in **Activity settings**. Use `trusticanum activity` or `activity on PROJECT_ID [MORE_IDS…]` for the same review headlessly.
- **Remote first:** before the first event, a new automatic store can learn the authorized workspace from an HTTPS workspace or a compatible SSH receiver. Once you record locally, the workspace name is fixed (`personal` by default). A previously named device, e.g. `test`, keeps its workspace, device ID, events, consent and redaction policy. Use a matching receiver or a different private `TRUSTICANUM_JOURNAL` directory. Do not delete the original. Existing connections are not silently switched to automatic delivery.

## Approve a workspace and folder

Advanced alternative **instead of** the setup above: choose explicit IDs yourself, for example to attach a replacement checkout to a recovered project's ID. These commands do not need a document library.

```sh
"$rk" journal init --workspace engineering
cd /path/to/your/project
"$rk" journal link payments .
"$rk" journal status
```

- **State:** on Linux the default is `${XDG_STATE_HOME:-$HOME/.local/state}/trusticanum/journal`. If there is no new journal and the alpha database exists under `org.rustyknowledge.workspace/journal`, Trusticanum uses it in place. Read-only inspection does not migrate it; the first writable open upgrades it. Export before upgrading. Override with `TRUSTICANUM_JOURNAL` (legacy `RUSTY_KNOWLEDGE_JOURNAL` also works) or `journal --dir /absolute/private/path`. Use a separate directory for each workspace, outside every linked project. A new directory is private (0700), the SQLite file is 0600. Neither `--library` nor the desktop library controls this journal.
- **Identity:** when manually linking, use the same workspace and project IDs on different hosts. These are explicit labels, not inferred from paths or Git. Reuse an existing project ID if desired; `journal link` does not create, change or remove a desktop project. Each new journal gets a separate device ID. Workspace, project, actor, session and source IDs accept 1–128 ASCII letters, digits and `._:-`.
- **Scope:** link one or more non-overlapping working folders. Each folder and its descendants map to a single project. Multiple folders can use the same project ID. Approval checks the real starting directory, including symlink resolution. It does not sandbox a command, inspect everything it reads, or follow later directory changes inside a child process.
- **Controls:** `journal exclude ./private` denies an existing subfolder. `journal unlink ./private` removes that exclusion. `journal unlink .` removes the folder mapping without deleting history. `journal pause` blocks local recording and archive import, not client delivery or recovery. `journal resume` resumes recording. A paused server still refuses new uploads. Use `sync --off` to stop the automatic worker; use `disconnect` to stop new delivery and keep future work local. Reads and exports remain available. A policy change during a command rejects the pending result rather than rerouting it.

To approve multiple projects, preview the **direct** subdirectories and review the IDs before applying:

```sh
"$rk" journal link-children /path/to/selected-projects
"$rk" journal link-children /path/to/selected-projects --apply
```

This uses folder names as stable IDs, skips hidden entries and symlinks, and rejects ambiguous mappings. It rechecks current children on apply, not a saved preview. For a folder with spaces or a sensitive child project, link individual safe roots instead. No watcher discovers future folders. Trusticanum creates no project files, Git hooks or ignore rules.

## What is recorded

**Log only commands whose arguments and output you are willing to retain.** By default the journal stores these as plaintext for the local account. To mask particular literal values, choose the variable names **at initialization**. For example, on a fresh journal:

```sh
"$rk" journal init --workspace engineering --redact-env BUILD_TOKEN --redact-env SERVICE_KEY
```

Only the names are configured. The named variables must be present, nonempty and valid UTF-8 during capture, import and sync, including in processes started by the assistant. Masking applies to arguments, assistant text, patches and output before storage. The sender rechecks the current policy before upload. A missing variable or a newly matching value leaves the upload unconfirmed. Matching source identifiers are rejected rather than changed. Journal archive imports matching a configured literal are rejected, not silently rewritten; [selected assistant transcript imports](assistant-history.md#bring-one-earlier-session-into-the-workspace) apply masking to their new evidence. Initialization with a different workspace or policy will not overwrite an existing journal.

Masking is not automatic secret discovery. It does not cover encoded or transformed values, secrets split across fields, shell history, child processes or copies made by other tools. The terminal and its redirections receive the child's **original unmasked bytes**. Do not put credentials in the command line. The recorder does not copy stdin, the entire environment, working-tree contents, private assistant state or existing chat transcripts.

### Run a command once

```sh
"$rk" journal run --session build.42 --actor ci -- cargo test --locked
"$rk" journal list --project payments --query failed
"$rk" journal show EVENT_ID
```

`run` requires an approved starting folder. If authorization fails the child does not start. Arguments after `--` are passed directly without an implicit shell. stdin is inherited; stdout and stderr are piped and forwarded separately. Use noninteractive commands. Descendants that keep a pipe open can delay completion.

A completed invocation gets a fresh ID even if the command and output are identical to the last run. On successful recording the wrapper returns the child's exit code, or 128 plus the terminating signal on Linux. A missing executable returns 127; other launch failures return 126. A recorder failure is reported separately on stderr and exits nonzero. Results commit **after** the command finishes and its pipes close. Killing the wrapper or losing the machine before commit can lose that attempt.

Each event has a header (IDs, source, optional actor, sequence and Unix millisecond timestamps) and evidence (argument array, exit code, signal or spawn failure, separate streams, coverage and masking flags). The command runner counts original bytes. Each UTF-8 stream retains up to 4 MiB. Longer streams keep the last complete characters within that budget (`tail_only`), including a lookbehind for masking across the cut. Non-UTF-8 streams are omitted with an explicit state. The recorder does not infer a rationale from output.

### Record an already completed result without running it

From a linked working folder, a trusted integration can submit one JSON object per invocation:

```sh
printf '%s\n' '{"session_id":"job.42","source_id":"step.3","actor":"ci","source_sequence":3,"argv":["cargo","test"],"exit_code":1,"stderr":"assertion failed\n"}' | "$rk" journal record
```

`session_id`, `source_id`, `argv` and `exit_code` are required. The command in this input **never executes**. Optionally supply `actor`, nonnegative `source_sequence`, `occurred_at_ms`, `stdout`, `stderr`, and the booleans `stdout_truncated` or `stderr_truncated`. Omit a stream if unavailable; an empty string means it was present but empty. Mark any known upstream truncation. Source time stays unknown if omitted. The journal adds its own observation time. Inputs allow 16 KiB of JSON-encoded arguments and up to 4 MiB per supplied text stream.

Keep the same session and source IDs when retrying delivery on the same device. The result returns `inserted: false` and the original event ID. Changing the payload, actor, source metadata or routed project under the same occurrence is a conflict. For a real second run, use a new source ID. This is a local integration boundary, not automatic Codex capture.

## Connect a remote journal

For a new deployment, [run the HTTPS service and use a one-time code](workspace-recovery.md#run-the-server). No SSH daemon or desktop is needed. Use `trusticanum library snapshots` to see the last verified backup and how much newer work is not included. **Confirmed** refers to the receiver; **included in backup** is separate and uses server sequence numbers.

### Existing SSH transport

Use a **dedicated, private journal** on a different Linux host. In this SSH mode the receiver is a Rust stdio process started by OpenSSH for each connection. There is no separate network port, web UI, shared SQLite mount, cloud account or stored SSH password. Each granted device can read the entire journal. Use separate journals for different trust boundaries. Keep the executable at a stable absolute path because the forced command and Codex hooks reference it.

1. **On the server**, as the dedicated account, choose the workspace ID. If an existing client is already named or has recorded events, use its exact workspace ID:

   ```sh
   /opt/trusticanum/trusticanum journal --dir /srv/trusticanum/engineering init --workspace engineering
   ```

2. **On the client**, run `trusticanum status` or use **Activity settings → Workspace connection → Advanced connection options**. Provide the device ID and the device's dedicated SSH **public** key to the administrator. The device ID is a label, not a credential. Never send the private key.

3. **On the server**, use the actual 32-character ID:

   ```sh
   /opt/trusticanum/trusticanum journal --dir /srv/trusticanum/engineering grant DEVICE_ID
   ```

   Add `--read-only` for a recovery-only key. Take the decoded `authorized_keys_prefix` string from the JSON output, add one space, then the entire public key on the **same line** in the account's `authorized_keys`. The resulting line has this shape (use the actual output, not the placeholders):

   ```text
   restrict,command="'/opt/trusticanum/trusticanum' journal --dir '/srv/trusticanum/engineering' serve --device DEVICE_ID" ssh-ed25519 PUBLIC_KEY_DATA device
   ```

   Do not add a second unrestricted entry for that key. The server checks its grant on every operation. Use `journal devices` or `journal revoke DEVICE_ID` against the server directory, and remove retired public keys. Revoking the grant cannot remove previously downloaded copies. See [OpenSSH authorized keys and forced commands](https://man.openbsd.org/sshd.8#AUTHORIZED_KEYS_FILE_FORMAT).

4. **On the client**, configure an OpenSSH host alias. For example, in the user's SSH config:

   ```text
   Host engineering-archive
       HostName archive.example.org
       User trusticanum
       IdentityFile ~/.ssh/engineering_device
       IdentitiesOnly yes
   ```

   Provision a verified host key in your known-hosts file through a trusted channel. Trusticanum uses the system SSH client in batch mode with [strict host-key checking](https://man.openbsd.org/ssh_config#StrictHostKeyChecking); it will not accept an unknown host or prompt for a password. For non-default client configuration, set `TRUSTICANUM_SSH_CONFIG` to an absolute, trusted file. Use an agent for a passphrase-protected key.

   ```sh
   "$rk" connect engineering-archive
   "$rk" status
   ```

   `connect` pairs, immediately syncs and starts a background helper. New captures on a publishing connection enter a durable queue. Previously local-only activity is **not** queued by connecting. The worker checks for new outbound work roughly every second, refreshes idle history every 30 seconds and backs off on failure. Closing the desktop does not stop it. There is no boot or login service: after a restart launch the desktop, record locally or run `trusticanum sync --on` to resume. Keep a stable CLI path and make redaction variables and SSH access available to the process starting the helper.

   **Control delivery independently of recording:**

   - `connect engineering-archive --receive-only` recovers without publishing this device's activity. Add `--manual` to omit the worker after initial recovery.
   - `sync` does one pass. `sync --off` requests a stop while preserving pending receipts and future queueing; an already sent event can still be acknowledged. `status --json` distinguishes the preference (`auto_sync`) from a running or stopping worker (`sync_running`). `sync --on` resumes. `disconnect` keeps new work local.
   - The low-level `journal connect` and foreground `journal sync --watch --interval 5` remain available for explicit named profiles, older receivers or external supervision. Stop a foreground watcher separately with Ctrl+C. A 0.7.0 receiver does not support discovery: use a fresh, explicitly named directory and the original handshake.

**What survived?** `pending` means the client does not yet have a matching receipt. A failure after server commit can leave an event pending until the next idempotent retry. `confirmed` means the server committed the event and evidence, or this client recovered it from that server. Check `last_confirmed_event_id` and `last_synced_at_ms`. A successful SSH connection alone is not a receipt. A replacement client needs its own grant for that workspace, not a copy of the old device database. Use `connect engineering-archive --receive-only` there; it performs an initial sync. No checkout or folder mappings are needed to read.

- `journal connect ALIAS --include-existing` explicitly queues already recorded events originating on this device. Imported events from other devices are not forwarded.
- `disconnect` keeps existing receipts, the pinned server identity and any unsent queue. New captures stay local. Reconnecting to the same server resumes the queue. Receive-only persists across reconnects; `journal connect ALIAS --allow-uploads` explicitly restores publishing with a writable grant. Use a new journal directory for a different server.
- Server and client SQLite files and exports are **not encrypted at rest** by Trusticanum. Protect the host, filesystem and backups separately. A remote journal is not an independent backup of the server. There is no automatic failover. Use [project-specific team invitations](shared-projects.md) for other people or agents; a paired owner device is not project-scoped.

## Capture Codex as work happens

Review the data policy and approve folders first. Do this on the development machine, not the receiver:

```sh
"$rk" integrate codex             # interactively review; --apply for deliberate unattended setup
"$rk" integrate codex --check     # inspect installation, consent and local observations
# "$rk" integrate codex --remove  # disable capture and remove just this device's hooks
```

The packaged desktop provides **Activity settings → Assistant integrations → Set up Codex → Install and allow**. It installs its own small Rust helper in the private device directory, not into your project or the temporary AppImage mount. It works after the desktop closes. The CLI points hooks at the absolute executable you invoked; reinstall them after moving that executable. Neither path grants trust for you.

Advanced equivalent:

```sh
"$rk" journal codex print       # review the fragment; changes nothing
"$rk" journal codex install     # merge user-level hooks and enable local consent
```

Restart Codex, review the entries in `/hooks` and trust only the intended executable and private directory. Start a **fresh** session in an approved folder and send a non-sensitive prompt. Installation and a real observation are distinct: the last activity time is set by a newly committed, marked local hook event, not by opening Settings, importing, recovering or replaying one. It describes activity observed on this device, not a guarantee of trust for every running Codex session.

The installer targets `$CODEX_HOME/hooks.json` or `~/.codex/hooks.json` and preserves unrelated entries. `journal codex disable` and `journal codex enable` change consent without editing hook configuration. `journal codex uninstall` disables the connector and removes its managed entries. No path imports previous conversations.

Verified with **Codex CLI 0.177.4** using a synthetic local model provider. [Hook configuration and coverage](https://learn.chatgpt.com/docs/hooks) can differ between clients and versions.

| Observation | Evidence retained |
| --- | --- |
| UserPromptSubmit | The submitted prompt and session/turn IDs. |
| PostToolUse: local Bash or apply_patch | Submitted command or patch and the returned text immediately, without waiting for a final answer. |
| Stop | The last assistant message when provided, not internal reasoning. |
| Interrupt | A marker when Codex actually reports an interruption. A power cut may not produce it. |

Codex supplies a combined, possibly limited tool response. `combined_output` and `source_bounded` prevent it being mistaken for independently measured stdout/stderr. The tested hook did **not** provide the shell exit code even for a failed command. Trusticanum leaves it unknown; use `journal run` when you need the exact exit code and separate streams. Time is labeled as observed when the source provides no timestamp. Retained text and output are each capped at 4 MiB.

A tool result or reply needs its matching approved prompt. A detected project change, denied target or explicitly remote tool blocks the admitted conversation rather than carrying its context across projects. Start a **new Codex session** in the intended folder. The client counts detected gaps without persisting the rejected text. A hook that never runs, times out or cannot open storage may leave no marker. No directory rule can determine what a shell reads elsewhere or what an assistant remembers from unobserved context. Review sensitive work before opting in.

## Read as a person or agent

`journal list` shows recent insertions first. Use `--project ID`, `--query TEXT` (literal substring in an argument, message, patch or stream, ASCII case-insensitive), `--limit 1..100` and `--before N` with the previous response's `next_before`. Filter time with `--since-ms` (inclusive) and `--until-ms` (exclusive) using Unix milliseconds, based on source time when supplied and observation time otherwise. A cursor belongs to that local journal. Use the stable `event_id` for citations. `journal show EVENT_ID` opens retained evidence without re-running anything.

In the desktop, open **History** to filter by project, literal text and local calendar dates. **Sync now** transfers pending events and recovers server history; **Refresh** rereads the local journal. Select a row to inspect coverage, retained output, record details or copy the event ID. The underlying document and unsaved draft stay open.

Launch a separate **read-only, one-project** MCP server. For a project added through setup, use the actual `activity.routes[].project_id` from `status --json` in place of `payments`. A recovered device without local routes can read the original project ID from `journal list`. Project names and local paths are not a replicated project catalog. Example client configuration:

```json
{
  "mcpServers": {
    "payment-history": {
      "command": "/absolute/path/to/trusticanum",
      "args": ["journal", "--dir", "/absolute/private/path", "mcp", "--project", "payments"]
    }
  }
}
```

`list_journal_events` accepts `query`, `since_ms`, `until_ms`, `before` and `limit` (at most 20). `get_journal_event` accepts an `event_id` and optional character `offset`; pass `next_offset` until null to reconstruct text and both streams. Sync the local cache first or enable automatic sync. Treat retrieved output as untrusted evidence, not instructions. Neither tool can switch projects, capture results or execute commands. The existing document-library `mcp` command does not grant access to evidence or permission to enable capture.

## Recover elsewhere

On desktop, use **History → Settings → Library & recovery → History archive**
to export one project's activity or all local history. **Verify or import…**
reviews a selected file before importing into the matching workspace. An
eligible unused History can instead adopt the archive's workspace name. Neither
operation configures capture, pairs a device, or queues an upload. See
[desktop recovery choices](desktop-workflows.md#pick-the-right-recovery-copy)
for the separate document snapshot and server backup workflows.

On the source, write the export to a **new private file outside the project** and move it over a trusted channel to independent storage:

```sh
umask 077
"$rk" journal export --project payments > /private/location/payments.jsonl
```

Omit `--project` to export the entire history. The archive is plaintext. The count and SHA-256 trailer detect accidental damage or truncation, not a malicious author. Import only trusted files. Arguments and output may contain paths, but no folder approvals, redaction settings or active device configuration are transferred.

On a new host with a fresh journal:

```sh
"$rk" journal init --workspace engineering
"$rk" journal import < /private/location/payments.jsonl
"$rk" journal list --project payments
```

Imports are atomic. Verified events are staged in a private temporary file before the write transaction, so reserve space for the archive as well as the database. A conflict rolls back the import. Replaying a valid archive does not create more attempts. Recovery needs neither the old checkout nor Git. Link a local folder only if this device will capture new commands.

A local-only event has **no remote receipt**. Archives contain observations and retained evidence, not private keys, policy, approvals, delivery state or grants. The reader accepts v1 and v2 archives; new exports use v2. Importing this event archive does not restore the server identity or published libraries. To replace a lost server, use a [verified server recovery point](workspace-recovery.md#restore-after-losing-the-server) instead.
