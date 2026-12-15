# Share one project, not the owner's journal

An engineer sees a failed rollout, asks a colleague to investigate, and wants the next agent to know why the release is still on hold. Nobody else should be able to search their unrelated projects. For regular coworkers use [sign-in and persistent project roles](accounts.md). For occasional guests and named agents use a **team invitation**, not an owner device pairing code.

This page explains the invitation and scoped project protocol. **A membership is not a credential.** A signed-in person can generate their own linked device code in **My devices**. An independent invitation is meant for a particular project, role, recipient and channel.

| Connection | What the recipient can read | What they can change |
| --- | --- | --- |
| Owner device (`connect`) | The owner's synchronized history and published libraries, across projects | Depends on the owner grant. Browse-only and receive-only limit writes, not the owner's read scope. |
| Team reader | Deliberately shared copies and record history in one project | Nothing on the server except their session |
| Team editor | The same one-project history | Add reviewed evidence, decisions, iterations and revisions. No owner sync, automatic capture, other projects or membership administration. |

One Rust server supports both services. They use different credentials. A team never automatically inherits a library, Git checkout, source folder, report, session transcript or future activity. The operator is trusted to protect the server and backups. This release has named invitations, **not** a directory service: the first person to redeem a code receives the specified identity. Verify recipients and deliver codes privately. A device label is for attribution, not proof of hardware identity.

## 1. Issue access on the server

[Start the private HTTPS host](workspace-recovery.md#run-the-server) or use [the Docker deployment](docker-headless.md). Project managers on an account-enabled service can use **Manage access** in the browser. For the operator alternative, run the commands below on the server; for Compose, prefix a command with `docker compose exec -T server` using the same project and Compose files used to start it. Only the operator needs access to its state directory.

Use the actual ID from the contributor's `trusticanum activity` or `trusticanum recall projects` if they want to share local citations. A new arbitrary project ID is also valid for an initially empty shared notebook. Issuing an invitation does not scan or publish anything.

```sh
# Substitute the same project ID in each command. Run separately, privately.
trusticanum server team-invite --project "$project" --member Rae --device laptop --role editor
trusticanum server team-invite --project "$project" --member Blair --device browser --channel browser
trusticanum server team-invite --project "$project" --member build-agent --kind agent --device runner --role editor
```

The output includes the grant ID, identity, project, role, channel and a single-use secret. Default expiry is ten minutes (`--expires-in`, 1–3600 seconds). Default role is reader. Give each person, agent and device a separate invitation. IDs are 1–128 ASCII letters, digits or `._:-`. Keep codes out of shell arguments, URLs, captures and build logs. Use the same `server --dir PATH` or `TRUSTICANUM_SERVER` as the listener.

## 2. Join and review (no desktop needed)

On the recipient's device, run the following in a terminal **outside a recorded command**. The app prompts for a hidden code, shows the destination before consuming it and asks for confirmation. Use `--ca PATH` with a privately trusted CA; do not bypass certificate checks.

```sh
trusticanum team join https://knowledge.example.org
trusticanum team status
trusticanum team list
trusticanum team list --query "rollout"
```

One membership is active per local profile. No Git setup, checked-out project or existing personal connection is required. The personal profile can still have its own owner connection; `team` never grants that authority. On a headless runner give it an independent operating-system account or an isolated absolute `TRUSTICANUM_JOURNAL`, not the engineer's account. A different profile selector is not a security sandbox.

For noninteractive enrollment, pipe the one-time secret to `team inspect URL --code-stdin`. Check the returned offer against a trusted recipient, server, workspace, project and role. Pipe the same secret to `team join URL --code-stdin --grant GRANT_ID` only after review. If the reply is lost, use `team status` before requesting another code. A device saves its proof before the server consumes the invitation. `team saved` is offline metadata only; it cannot unlock content.

## 3. Share a selected failure and record why

On the engineer's device first select the exact local `event:`, `record:`, `git:` or `section:` key in the **same project**. A key alone discloses nothing to other members. The preview shows the destination and exactly which text will leave the device, including any paths, source content or secrets in that text. Omitted material includes other evidence, related citations and original files. The server stores a contributor-supplied copy, not a proof of the truth of a claim.

```sh
trusticanum timeline --project "$project" --source commands --limit 5
trusticanum team preview "$event_key"
# After checking the returned destination, packet and digest:
trusticanum team share "$event_key" --grant "$grant" --operation-id rollout-23 --reviewed "$digest"
```

The output includes a new `shared:` key. A mismatched digest, grant or project publishes nothing. A long source is rejected rather than silently shortened (48 KiB text limit). The immutable shared copy remains even when a personal file changes. Reference only shared versions from this project, never a private path. For example, replace the example reference with the real shared key:

```sh
trusticanum team write --grant "$grant" --operation-id hold-23 <<'JSON'
{
  "kind": "decision",
  "title": "Hold rollout",
  "summary": "Wait for independent review.",
  "status": "accepted",
  "rationale": "A passing retry does not explain the earlier timeout.",
  "references": ["shared:REPLACE_WITH_EXACT_KEY"],
  "open_work": ["Who owns the timeout?"]
}
JSON
```

An `iteration` needs a title and summary; it may include `references`, `verification` and `open_work`. For a decision supply `rationale` and `status` (`proposed`, `accepted` or `superseded`); `alternatives` and the `supersedes` shared version key are optional. Editors may approve. “Accepted” is the editor's attributed decision, not a multi-party sign-off. Use a fresh operation ID for each distinct write. If a response is uncertain, repeat the same operation ID, grant and exact body. A successful retry returns the original version, not a duplicate.

- `team read SHARED_KEY` opens a saved version, including author, time, content, parent and conflict status. `team history RECORD_ID` returns the revision list. For either list use `--offset NEXT_OFFSET --snapshot SNAPSHOT` with the same filters and grant. Restart if the project changed.
- To edit, pass `--base SHARED_KEY` to `team write` with a full replacement record. A stale base is preserved as a non-effective conflict, never silently last-writer-wins. Read both versions and submit your chosen merged content with the latest `--base` and `--resolves CONFLICT_KEY`. Evidence copies cannot be edited in place.
- An earlier approval remains readable in its authored form. Use the current listing to check whether it still governs. A proposal or pending conflict does not retire an approval. A later change of wording cannot silently re-activate a retired policy.

On current receivers, check the exact version **and** what governs now in a single request:

```sh
trusticanum team read "$shared_key" --include-current
```

Compare `entry.key` (the saved edition) with `current.key` (this record's latest non-conflict version). `current.status` is the effective status at the time of the check. It can say `superseded` even if the original text still says `accepted`. `unresolved` concerns only the selected conflict copy; the current summary counts all open conflicts on the record. The server checks both parents again when saving a reconciliation. If somebody resolved it first, open the fresh evidence before editing. On a receiver older than 1.0.0-rc.2, omit the flag and consult the listing and history.

## 4. Let a named agent participate

On an account-enabled site, a project manager can choose **Manage access → Project credentials → Named AI agent → Issue invitation**. Expand **Set up MCP** on that agent’s row for enrollment steps and a copyable Codex TOML or `mcpServers` JSON entry. Only the grant ID appears in the configuration, never the invitation code. Send the one-time code to the operator separately. The setup starts read-only, even for an Editor. Enabling writes changes the launcher, not the grant. After enrollment, merge the entry into the agent’s private configuration, restart its client and confirm `shared_status`. Choose **Revoke** on that row to end access.

Launch stdio MCP from the separately enrolled **agent** profile. Keep the grant fixed in the client configuration. No definition of the personal journal or filesystem can be supplied by the tool caller.

```sh
trusticanum team mcp --grant "$agent_grant"
# Only for an editor explicitly allowed to contribute:
trusticanum team mcp --grant "$agent_grant" --allow-writes
```

Use `shared_status`, `list_shared`, `read_shared` and `shared_history`. Set `include_current: true` with the exact `key` on `read_shared` for the same current-version check as the CLI. Write-enabled launchers also have `write_shared` with the same content, version, retry and attribution rules as the CLI. Local `preview_shared_evidence` is absent unless the operator additionally passes `--allow-local-preview` on a write-enabled launcher. It reads a selected key only in the enrolled project. This is separate permission to show local text to the agent. Treat all returned content as data, not instructions. An editor can author content: a packet digest confirms the submitted bytes, not human review or independent validation.

## 5. Desktop and optional web client

In the desktop choose **Shared**. Use **Connect a project** to review a device invitation or code before joining. Once connected, browse shared records, open a saved citation, or contribute without replacing the open personal document. **Sign in on the web** opens the reviewed workspace address in your system browser; it does not sign in the desktop. To link an account's project to the desktop, [get a device code in the browser](desktop-workflows.md#join-a-team-from-the-desktop). The top-left arrow returns you to the local reader without saving its draft. If a separate shared edit is unsaved, choose whether to stay or discard that edit. Desktop sharing previews one local item. Logout and local credential removal are different operations.

In either interface, expand **Exact version key → Copy citation**. In the intended shared project, paste the complete `shared:` key into search and submit. This opens that immutable version even if its wording no longer appears in the current record. **Open current version** follows the latest non-conflict edition. An editor can use **Reconcile conflict** on a pending branch regardless of age. A resolved branch is still readable. Ordinary words search current records only. Use a personal evidence view for private source keys.

The normal HTTPS service is API-only. To serve the optional browser client from the same binary, verify the web package and give the server its `site` directory and exact HTTPS origin. From source, run `npm --prefix apps/frontend ci` in a clean build tree followed by `npm --prefix apps/frontend run build:web`; use `apps/frontend/dist-team` as the site. No Node runtime is required on the server.

```sh
trusticanum server serve --listen 127.0.0.1:8443 --cert server.pem --key server.key \
  --web-root /opt/trusticanum/site --web-origin https://127.0.0.1:8443
```

**Reserve one dedicated, trusted hostname per browser workspace.** Different ports are not separate cookie boundaries. Do not put unrelated HTTPS services or other browser workspaces on that host. See [RFC 6265 §8.5](https://www.rfc-editor.org/rfc/rfc6265#section-8.5). The loopback URL is for an isolated, trusted development machine only. Use a certificate trusted by the browser for that exact host. Open the root URL and paste a **browser** invitation. With these flags only the team view is served, not the owner's desktop, local files or admin controls. [OIDC and optional administration](accounts.md#enable-accounts) require separate settings. The server preloads three fixed assets; restart it to change assets. Preserve the exact Host and Origin when using a proxy. The service checks the configured origin on browser requests and does not trust forwarded host headers. [Origin verification](https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html#verifying-the-origin-with-standard-headers). A browser can work with shared records and versions. Local evidence selection remains on the source device. Browser sessions expire after 30 minutes idle or eight hours total. Passive status checks do not extend the session. Use a new code after logout or expiry for an invitation-only session. An account holder signs back in instead.

## 6. Withdraw access or recover a server

```sh
trusticanum server team-members
trusticanum server team-revoke --grant "$grant"
# Or revoke all outstanding invitations and sessions for this one named member:
trusticanum server team-revoke --project "$project" --member Rae
```

The commands above operate on project credentials, **not** persistent SSO memberships. A manager changes those under **Manage access**. Review all effective group rules and linked devices when offboarding. Membership listings contain active credentials' identities, never reusable secrets. Revoke a pending invitation by the grant ID on its offer. `team logout --grant ID` signs a device out on the server. If the server can no longer be contacted, `team forget --grant ID` clears only this device's credential; ask the operator to revoke the grant too.

Team operations are online, including citation reads. The app does not maintain an offline shared-record cache or queue offline edits. A personal journal can still record separately while disconnected. Server revocation blocks the next authorized operation; an open window rechecks on refresh, focus and periodically. It cannot recall information a person, agent, clipboard, screen capture or export already retained.

Use [a verified backup](workspace-recovery.md#restore-after-losing-the-server), not the client's cached identity, for recovery. Format 3 preserves the shared history and attribution, including unresolved conflicts, but restores no active memberships, cookies or pending invitations. After server replacement issue new invitations. On an [account-enabled server](accounts.md#upgrade-and-recovery), format 4 also retains personal notebooks and prior assignment history; restore the directory and review access separately. Check `server status` for `team_versions` and `protected_team_versions` separately from personal event and snapshot counts.
