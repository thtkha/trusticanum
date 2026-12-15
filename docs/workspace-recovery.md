# Trusticanum · One owner, several devices

The same Rust executable serves a workspace, pairs a laptop, captures events, and answers MCP queries. There is no required folder in the checkout, no Git requirement, and no desktop or SSH requirement. The desktop uses the same Rust operations. This page covers **owner pairing**: every paired device can read all retained events and published libraries. Receive-only prevents publishing, not reading. Give other people and agents a [one-project team invitation](shared-projects.md) instead. The same server keeps explicitly shared records separate from the owner's history.

**Upgrading from 0.8?** Verify a server backup, then upgrade the server, reading clients, and automatic sync workers before introducing new assistant or transcript sources. See [the upgrade instructions](assistant-history.md#continue-automatic-sync-after-upgrading-from-08). The 0.8 recovery workflow remains available.

There are three separate transfers:

| Evidence | What moves | When |
| --- | --- | --- |
| Observed activity | Supported prompts, replies, patches, failures, command results, interruptions and their recorded limits | With two-way sync, new eligible events sync after pairing. Offline events queue locally. |
| Document library | Documents, versions, extracted text, notes, citations, annotations, projects, decisions, iterations and selected originals | Publish an explicit immutable snapshot. Local edits after publication are not protected by that snapshot. |
| Server recovery point | An event prefix and all committed library snapshots through the shown sequence | A manual backup or the running server's backup interval. A receipt is not a backup. |

## If you already have a workspace

Ask the owner for its HTTPS URL and a one-time code. On a new laptop, connect **before** the first recording. A new automatic device can adopt the reviewed workspace; a previously named or used device cannot silently change identity. Use a matching server or a separate, unused private `TRUSTICANUM_JOURNAL` location. Do not remove the old profile.

```sh
trusticanum status
trusticanum connect https://knowledge.example.org:8443
# Enter the code at the hidden prompt. Review the name, server and access.
trusticanum add /absolute/path/to/payments       # preview the existing folder and confirm
trusticanum integrate codex                      # optional, separate device consent
trusticanum status
```

Restart Codex, review the entries in `/hooks` and start a fresh session in the chosen folder. For plain shell evidence, run `trusticanum journal run -- cargo test` in an approved folder. Pairing is not permission to read a checkout or install hooks. Prior local-only history stays local. Review the [capture contract and limits](headless-journal.md#what-is-recorded). Do not rely on reconstructing unrecorded conversations.

- **Look up evidence without a full download:** on a new device use `connect URL --browse-only`, then `find --remote --all 'customer symptom'`. This does not start synchronization. [Optional offline activity](remote-browse.md) is a per-project copy, not a document recovery or backup.
- **Existing projects:** `trusticanum activity` lists them. For a [multi-folder project](multiple-folders.md), use `projects on PROJECT_ID --folder PATH` or `projects off PROJECT_ID --folder PATH`. Use `activity on PROJECT_ID [MORE_IDS…]` to approve single-folder projects. Noninteractive changes need `--apply`.
- **Replacement laptop:** use `connect URL --receive-only` or have the owner issue a read-only code. This recovers events without turning on capture. Use `journal list` and `journal show EVENT_ID` or [project-scoped MCP](headless-journal.md#read-as-a-person-or-agent) without the old checkout. To recover documents, follow the separate steps below.
- **Private CA:** use `--ca /path/to/owner-ca.pem` on initial pairing, or set `TRUSTICANUM_CA_FILE` before launching the desktop. Use the public CA certificate, never the server private key. The endpoint must match its certificate. No insecure mode, redirects, path prefixes, query strings, or credentials in URLs. A paired profile retains the selected CA.
- **Automation:** supply the code on stdin with `connect URL --workspace Engineering --code-stdin`. A name mismatch aborts. Do not put codes into argv, shell history, screenshots, issue trackers or the project itself. Use `--manual` to do one initial recovery without a background client.
- **Offline:** `sync` runs one pass. `sync --off` stops the automatic worker; `sync --on` starts it. An opted-in worker can outlive the window, but no system startup service is installed. `journal pause` stops capture, not delivery. `disconnect` stops subsequent delivery, not recording. Reconnect with the saved URL; use `--pair` and a fresh code if the prior grant was revoked.

On desktop, open **History → Settings → Workspace connection**. Enter the URL and code, choose **Sync both ways**, **Receive only** or **Browse only**, then review and confirm the connection. To approve recording for a working folder, open the project's **Overview → Activity**. [Codex and Claude Code](assistant-history.md) are separate, opt-in integrations. SSH remains under **Advanced connection options**.

## Run the server

Run as a dedicated non-root user on a machine you control. The examples use a private network address and a DNS name that resolves to it. Substitute the host's address, a matching PEM chain and key, and a private state directory. Default listen address is loopback only. No public admin routes are required.

```sh
export TRUSTICANUM_SERVER=/srv/trusticanum/engineering
trusticanum server init --workspace Engineering
trusticanum server serve --listen 10.20.0.5:8443 \
  --cert /etc/trusticanum/fullchain.pem --key /etc/trusticanum/key.pem
```

The server runs in the foreground. In a separate shell on that host, use the same `TRUSTICANUM_SERVER` or supply `server --dir /srv/trusticanum/engineering` on each command:

```sh
trusticanum server status
trusticanum server pair                    # one writable device, 600 seconds
trusticanum server pair --read-only --expires-in 300
trusticanum server devices
trusticanum server revoke DEVICE_ID
```

Issue one code per device, share it privately and check the approvals. Expiry is 1–3600 seconds. A preview is not a grant. The code is consumed on confirmation; it is not the ongoing credential. Revocation blocks subsequent authorized operations, not data that has already been retrieved. If an enrollment response is interrupted, retry the same code from that device before expiry or check the grants, revoke the unfinished enrollment and issue a new code.

Existing dedicated [SSH receivers](headless-journal.md#connect-a-remote-journal) can keep using their old grants. To enable HTTPS on the **same server data**, first verify the workspace name, stop writes while upgrading and keep a separate export. Run `server --dir PATH adopt --workspace EXACT_NAME`, then serve and pair using HTTPS. This is not a way to turn a capture client into a server. HTTPS supports library transfer and backup reports; the older SSH protocol remains for event synchronization.

## Review a library before sending it

Pairing does not upload documents. Preview and export operate on the selected library, including an existing 0.6.9 library. They neither upgrade the source nor set up a scratch folder in your project. `--library` is explicit; without it, an existing local `.knowledge` takes priority over the desktop selection. Verify the path in `status --json` first.

```sh
lib=/absolute/path/to/my-library
trusticanum --library "$lib" library preview
trusticanum library snapshots
```

The preview shows every version, its status and identifiers. The local `linked_paths` map distinguishes similarly named registered files; it is not a filesystem grant and is not included in the exported manifest. Source text, free-form references or metadata may still mention paths. **Reference only does not mean private**: extracted text, annotations, titles and records still transfer. No subset of projects is silently filtered. Check the entire selected library.

| Preview label | What survives losing the source |
| --- | --- |
| Original preserved | The exact hash-checked version, not a newer file at the same path. |
| Reference only | Metadata and recorded sections/annotations, not the file. Presence can be checked without opening the unapproved file. Its historical bytes are not verified until selected. |
| Original unavailable | Missing, changed, inaccessible or otherwise unavailable bytes. Retained text and marks remain readable where available. |
| Metadata only | No original attachment was recorded. |

Managed originals are included when available. Choose linked files by **document ID**, not a filesystem wildcard. `--original` is repeatable and checks all available versions. `--git-excerpts` preserves pinned lines or commit evidence, not a full repository. Unavailable excerpts are reported. Working directories, repository access, sessions, old sync credentials and capture permissions are never restored from a library. Maximum 100 MiB per original, 512 MiB per snapshot; large datasets and whole repositories need a separate backup.

**If a linked path changed:** the preview describes this one publication. It cannot recover old bytes by following the new file. [Check for the exact earlier version](recall.md#verify-an-earlier-original). To recover bytes, use the returned `snapshot_sha256` with the download procedure below, restore into a **new** directory and compare the file SHA-256. Do not republish the older library over your current one.

```sh
# Use exactly the same selection for review and publish. Omit optional flags
# on both lines for a metadata + managed-originals snapshot.
trusticanum --library "$lib" library preview --original DOCUMENT_ID --git-excerpts
trusticanum --library "$lib" library publish --server SERVER_ID \
  --reviewed CONTENT_SHA256 --original DOCUMENT_ID --git-excerpts
```

Use `protection.server_id` from `library snapshots` and `content_sha256` from the final preview. If the remote list is not empty, add `--base LATEST_SNAPSHOT_SHA256` using its first entry. The client recomputes the exact bytes; changed inputs or a changed latest snapshot require a new review. A retry of the latest snapshot does not duplicate it. An earlier identical snapshot remains available by its original digest. Publication is not a merge or continuous document sync.

For an independent file export, no network or device setup is required:

```sh
trusticanum --library "$lib" library export --to /private/engineering.tc --original DOCUMENT_ID --git-excerpts
trusticanum library verify /private/engineering.tc
trusticanum library restore /private/engineering.tc --to /private/inspected-copy
```

Or on a paired machine:

```sh
trusticanum library snapshots
trusticanum library recover SNAPSHOT_SHA256 --to /private/recovered-library
trusticanum --library /private/recovered-library list
trusticanum --library /private/recovered-library search 'pointer target'
trusticanum --library /private/recovered-library mcp    # read-only stdio for an agent
```

Choose a **new destination with an existing parent**. Validate the returned hash, versions, decision and a historical citation before changing your working copy. A restored library starts with rebuilt local keyword search. Embeddings are derived, never transferred.

In **Activity settings → Library & recovery**, check snapshots, review the local inventory, choose originals, review again and publish. For recovery click **Restore to a new library**. Inspect the result, finish pending operations, save any drafts and then choose **Open this library**. The original remains in the list and the switcher works offline. An explicit `TRUSTICANUM_LIBRARY` launch override still takes priority at the next startup.

## Authorize a library transfer through MCP

On Linux this is a separate **owner** stdio launcher for an entire library. A team credential is not an owner grant. Use it only with an agent authorized to see all of the selected library's portable metadata. It does not expose the private local linked-path map. Publishing or exporting includes extracted text, even when original files are omitted.

```sh
# Read local disclosure metadata. No write tools.
trusticanum --library "$lib" library mcp

# Inspect one archive; no local library or server selected.
trusticanum library mcp --without-local-preview --inspect-file /private/engineering.tc

# An online listing only: no active-library access, downloads or receipt updates.
trusticanum library mcp --without-local-preview --server "$server_id"
```

Each tool below appears only when the launcher has the corresponding selection. Tools cannot choose a new directory, file, project, origin or disclosure policy. `--original DOCUMENT_ID` (repeatable) and `--git-excerpts` select the same material as `library preview`. Keep them on the launcher; a review of one selection is not approval for another.

| Selection | Tool | First call |
| --- | --- | --- |
| Local library | `preview_library_transfer` | `{}` |
| `--inspect-file FILE` | `verify_library_transfer` | `{}` |
| `--server ID` | `list_library_snapshots` | `{"server":"<ID>"}` |

For preview or verification use `review.content_sha256` as `reviewed`. Follow `next_offset` with `offset` and that same hash. For an oversized row, concatenate `detail_chunk.record_json` in order. While `next_byte_offset` is non-null, keep the same row `offset` and pass `next_byte_offset` as `detail_offset` along with `reviewed`. Parse the complete row before moving to `next_offset`. Listing a server uses `server`, `offset` and the first page's `head` instead. Restart if the source changes.

Writes need **both** `--allow-writes` and the specific capability below. All destinations must be new, outside the selected library and owner profile, with existing parents. These tools do not change the active library or choose new credentials.

| Additional launcher option | Tool | Required arguments |
| --- | --- | --- |
| `--export-to NEW_FILE` with local library | `export_reviewed_library` | `reviewed` |
| `--restore-to NEW_DIR` with `--inspect-file` | `restore_reviewed_library` | `reviewed` |
| `--allow-publish` with local library and `--server` | `publish_reviewed_library` | `server`, `reviewed` and `base` (latest SHA-256; explicit JSON `null` only for the first publication) |
| `--recover-to NEW_DIR` with `--server` | `recover_library_snapshot` | `server` and exact `snapshot` SHA-256 from the listing |

For example, to allow a copy of one server publication without exposing the current local library:

```sh
trusticanum library mcp --without-local-preview --server "$server_id" \
  --allow-writes --recover-to /private/inspection-copy
```

Check the recovered edition and the receipt before switching in the desktop. An identical publish retry returns the existing head, not a second snapshot. On an uncertain result, check the pinned server before attempting another publication. Confirmation hashes detect changes, not human sign-off.

## Protect the server

The owner supplies a separate private, durable directory. For offsite protection, mount storage backed by a different physical failure domain. Check the mount and permissions independently **before the first enrollment**. A sibling directory on the same laptop is not offsite. The service uses private regular files, Linux directory handles, file locks, fsync and atomic no-replace renames; validate those operations on your actual mount. No object-store credentials, sync scripts or external backup subscription are built in.

```sh
export TRUSTICANUM_SERVER=/srv/trusticanum/engineering
volume=/mnt/offsite/trusticanum-engineering    # existing 0700 directory on verified storage
trusticanum server backup --to "$volume"      # explicit first enrollment + verified point
trusticanum server verify "$volume/POINT_ID" --details
# Restart the foreground listener with backup enabled:
trusticanum server serve --listen 10.20.0.5:8443 \
  --cert /etc/trusticanum/fullchain.pem --key /etc/trusticanum/key.pem \
  --backup-to "$volume" --backup-interval 3600
```

**Upgrading:** back up with the current binary before changing versions. If enabling [accounts](accounts.md), stop prior listeners and rehearse a restore of this point first. Account state uses schema 3 and format-4 backups, both requiring the new binary. Since 0.11, new format-3 points also preserve the complete shared version history and contributors' non-secret attribution. No grants, cookies or pending invitations are restored. Verify and restore those points with 0.11 or later. Compare `team_versions` with `protected_team_versions` in the operator's `server status`; owner clients' event counts do not measure shared content. An older binary cannot account for new shared writes; do not run it against the upgraded state.

For a local operator, `server verify POINT --details` reports the verified `point`, `format_version`, `known_arrivals` and `unknown_arrivals`, plus `includes_team_history` and `team_versions`. An older format reports `team_versions: null`, not a misleading zero. This does not open a running workspace. Omitting `--details` returns the original receipt shape. Format 4 also reports `personal_versions` and `account_audit_events`. Personal notebook versions are separate from shared `team_versions`; check `personal_versions` against `protected_personal_versions` in server status. None of these counts is added to owner-device receipts. Verification uses a private temporary SQLite database: allow disk space for all notebook versions and indexes under `TMPDIR`.

The 0.10 format-2 points preserve the server's first-receipt times in a separate checksummed stream; use a 0.10+ verifier and restorer. Format-1 points still restore. Earlier events without a recorded arrival stay unknown, even if an old sender retries. See [dated reviews](recall.md#review-a-period-as-it-was-known) for how that affects a historical cutoff.

Automatic backup starts only after a successful listener bind, runs at startup and then after each interval (1–86400 seconds, default 3600). A private destination marker prevents silently writing to an empty mountpoint when the volume is missing. Do not remove the marker. Healthy unchanged points are reused. New points are complete, immutable directories; there is no automatic pruning. Budget for repeated full copies and verify earlier points before applying any independent retention policy. The service never backs up private keys, pairing secrets or grants. Preserve TLS and operator configuration separately.

### How to read protection

1. **Saved on this device:** pending or local only. A laptop loss can lose this event. Local-only events are not automatically backfilled.
2. **Confirmed by workspace:** the server acknowledged that exact event. If the server is lost before its next backup, the event is not in that restore point.
3. **Included in backup:** the event's server receipt falls within the last reported verified point. A snapshot has its own sequence. A backed-up reference still isn't a backed-up original.

On the server, `server status` reports `unprotected_events` and `unprotected_snapshots`. On a paired client, `library snapshots` compares the current inventory with the last point: see `protection.events` versus `protection.backup.events` and the respective `library_sequence` values. Only published snapshots count; these numbers cannot tell you whether the laptop has newer local edits.

A failed attempt is shown separately. A previously verified copy may still cover an older prefix; a point found to be damaged on re-check no longer supplies positive coverage. Use `backup` for current coverage, not the historical `last_verified_backup` receipt. Client reports are cached observations, not live proof of a disk's health. Verify recovery media and rehearse a restore periodically. Checksums show consistency, not authenticity or physical independence. Treat source data, server state, credentials, snapshots and backups as sensitive: ordinary files are **not encrypted at rest by the application**.

### Restore after losing the server

Keep the original point directory name (its manifest SHA-256). Verify that the ID matches an independently retained receipt. Do not let two copies of the same workspace accept writes. On a clean host with its own TLS setup:

```sh
point=/mnt/offsite/trusticanum-engineering/POINT_ID
receipt=FULL_64_CHARACTER_LOWERCASE_SHA256_FROM_THE_SEPARATE_RECEIPT
trusticanum server verify "$point" --expect "$receipt" --details
export TRUSTICANUM_SERVER=/srv/trusticanum/recovered    # must not already exist
trusticanum server restore "$point" --expect "$receipt"
trusticanum server status
trusticanum server pair --read-only
```

Use the **separate** receipt, not a value derived from whichever directory was copied. The optional `--expect` guard rejects a different otherwise valid point before creating the destination. It does not replace checking the payloads or authenticate the source of the receipt.

**For an account-enabled point:** follow [account recovery](accounts.md#upgrade-and-recovery) with the original issuer. Account identities and notebook ownership survive; enabled accounts, memberships, group rules, sessions and device credentials do not. Review the prior assignments in the audit log and grant access again.

Start the HTTPS listener, then pair a fresh client. Restore preserves the workspace and server identity, redaction variable names and event sequence, **not** the prior grants, keys, pairing codes, backup configuration or coverage claims. Supply any required redaction values in the new service environment. Re-enroll a separate backup destination. If a surviving client has receipts newer than the point, the server may be behind; preserve that client and export its local history before reconciliation. Do not reset its cursor or delete the only remaining copy to force a connection. Recover documents separately via `library recover`.

## Unlink, archive or delete?

- **Unlink this device** / `disconnect`: stop sync. Keep the pinned destination, credential, existing local evidence, pending queue and all server copies. Recording, if approved, stays local. The owner can separately revoke the grant.
- **Archive project** / `activity archive PROJECT_ID`: retain links, documents, decisions and activity. Retire this device's matching direct recording approval, not independent/manual or parent permissions. `activity restore PROJECT_ID` returns the project without granting new consent. An archived project is not a redaction rule.
- **Delete local history:** `journal delete-local` is a read-only preview. Complete pending sync, disconnect and pause capture first. Review the device, local-only losses and the confirmation hash before using `journal delete-local --apply --confirm HASH`. This removes all local activity, **not** a particular project, documents, a server archive, exported files or backups. Confirmed history can download again. Start a fresh Codex session after resuming. There is no remote purge or secure-wipe claim.

See [the handoff check](recall.md#check-a-handoff-before-leaving-a-project) and [the recovery tests](recall.md#reproduce-the-handoff) to verify what a replacement device can actually open.
