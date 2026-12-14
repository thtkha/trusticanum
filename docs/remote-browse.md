# Browse a Trusticanum workspace without recovering it first

On a new machine you can look up an old failure or hand a project to another
assistant before cloning anything. Pair with the owner's 0.9 HTTPS server.
**Browse only** lets you read online without uploading or automatically
downloading activity, installing assistant hooks, or creating anything in
a checkout.

## Headless first

1. The workspace owner issues a short-lived code with
   `trusticanum server --dir /path/to/private-server pair --read-only`.
2. On the reader, run
   `trusticanum connect https://knowledge.example.org:8443 --browse-only`.
   Enter the code when prompted and confirm the workspace. For a private
   certificate authority, supply its **public** CA certificate with
   `--ca /path/to/ca.pem`.
3. Use the project ID from the catalog to narrow the next request.

```sh
trusticanum recall projects --remote
trusticanum timeline --remote --all --limit 10  # server and reader 0.9.1+
trusticanum recall browse --remote --project PROJECT_ID
trusticanum find --remote --project PROJECT_ID 'staff kept getting logged out'
trusticanum recall read --remote --project PROJECT_ID event:EVENT_ID
```

Browse the evidence inventory without knowing a search term. Add
`--category activity`, `records`, `git` or `documents` when you only want
to see one sort of evidence. Continue an inventory with `--offset N` using
its returned `next_offset`.

Use the complete citation returned by `browse` or `find` (it can point to an
event, document section, decision or pinned Git evidence). If the project is
unknown, use `find --remote --all` and narrow the scope once you identify it.
Use `--mode keyword` for the wording or error code you already know.
Follow `next_offset` when a read's text is paginated.

For a stdio MCP session scoped to that project:

```sh
trusticanum recall mcp --remote --project PROJECT_ID
```

MCP uses the paired HTTPS workspace, not its own separate token or an
assistant-specific account. The assistant can start with `browse_evidence`
when it does not yet know the right question. Keep the project's scope unless the user has
explicitly chosen to share the wider workspace with that MCP process.

For an offline machine, explicitly save a particular project's journal:

```sh
trusticanum recall cache PROJECT_ID
trusticanum find --project PROJECT_ID 'staff kept getting logged out'
trusticanum recall read --project PROJECT_ID event:EVENT_ID
```

The cache copies **only the selected project's retained activity** with
original IDs and receipts. It can also keep that project's published display
name if it passes local privacy checks. It does not replay commands or import
folders, permissions, documents, attachments, decisions, or other projects. If interrupted, repeat the cache operation:
it verifies the selected prefix again but inserts no duplicate evidence.
Online reads place no selected content in the local journal. To read full
document versions or a library offline, use
[explicit library recovery](workspace-recovery.md#review-a-library-before-sending-it).

A previously paired device can switch to or resume browsing with
`connect URL --browse-only` without using another code. To opt in to regular
receive-only synchronization instead, connect to the same URL with
`--receive-only` and omit `--browse-only`. Use `--manual` if you want to
recover once and sync manually thereafter. The default 0.8-style pairing
workflow still recovers activity as before.

## What the server and client keep

- The paired server searches its retained journal and the **latest
  reviewed, published** document snapshot. A change to a local document or
  decision becomes visible online after publication, not during editing.
  The browse surface returns excerpts and cited text, not the snapshot
  archive or original file binaries.
- The server checks authorization on each request. It builds a private,
  rebuildable metadata view from the verified published object; the
  canonical snapshot and receipts remain unchanged. Back up canonical
  state, not this cache. The first request after a server restart or a
  publication may take longer.
- If another request is loading the browse view, retry shortly. If a
  publication changed while you were browsing, refresh the results before
  following a citation. If semantic search is unavailable, try keyword
  search. These are distinct from a denied or revoked pairing.
- Browsing requested during first pairing uses a server-enforced
  read-only grant. Switching an existing device into browse mode disables
  its ordinary sync locally; it does not change the grant the owner
  originally issued. Disconnect or revoke the grant to block future online
  requests. Already saved offline evidence is not erased.
- In this release, device grants are for **one owner's workspace**. A
  project filter narrows a query, not the underlying device grant. Do not
  issue a pairing code to someone who should not read the entire workspace.
- Browse-only is a 0.9 client setting. Use the 0.9 client for that profile;
  older clients do not understand the setting. The existing SSH workflow is
  unchanged and can still recover and search locally.
