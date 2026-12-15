# Can another machine take over?

This is the verification procedure for a **Linux release candidate**, not a claim that the field trial has passed. A server receipt, a portable library, a backup on a different failure domain and a successful handoff each demonstrate something different.

## Choose a deployment

| Need | Install | What may still be missing |
| --- | --- | --- |
| Headless writer or agent | `trusticanum` on the working machine. [Approve existing project folders and select capture sources](assistant-history.md). | The device queues offline work; the server cannot recover anything it has not received. |
| Owner's remote workspace | The same executable on an [HTTPS host](workspace-recovery.md#run-the-server) or [Docker](docker-headless.md). Pair distinct devices. | Confirmed activity does not by itself include decisions, document versions or original files. Review and publish the library separately. |
| A reader with no checkout | Pair a new device in [browse-only mode](remote-browse.md), or open the AppImage with that profile. | An owner reader can see owner history. It is not a restricted team invitation. |
| A regular team | [Configure accounts](accounts.md) with the real provider and optionally the packaged web client. | Membership does not automatically transfer raw local activity. Administration requires an explicit server switch and a separate role. |
| A colleague or named agent | [Invite them to one shared project](shared-projects.md); optionally serve the three web assets on the same HTTPS server. | Only deliberately shared copies are visible. This is not a browser for private owner history, a document sync service, or offline shared editing. |

A newly adopted project does not need Git or a new working directory. Earlier files, commits, selected assistant history and explicitly recorded reasoning can help reconstruct a past decision. Distinguish those sources from evidence captured at the time. No capture system can establish a reason that was never recorded.

## Before changing a working installation

1. Save the prior executable or image, its configuration, and a **verified** backup with a separately retained receipt ID. Export a reviewed copy of any device-only library. Record device-local pending counts, unsubmitted drafts, capture gaps and intentionally local-only imports. Do not initialize a new workspace over an old one.
2. Upgrade a **copy**, not the only copy. Use a distinct profile and library. For older desktop data, compare document and project IDs, original SHA-256 values, annotation page and rectangles, the exact Markdown citation target and the effective decision after following the earlier approval. Rebuild derived search in the test copy and open a known passage.
3. For an existing service, rehearse a restart of a copy in isolation before changing the deployed server. Keep one authoritative writable receiver. Newer clients do not add server capabilities to an older receiver. Test old and new readers separately. An absent legacy arrival timestamp remains unknown; do not use the author's date as proof of availability.
4. Preserve a pre-upgrade point for rollback. Use the matching older binary to restore **that point** into an empty location. Do not point an older binary at the upgraded live store, and do not silently abandon newer receipts.

## Review the exact release inputs

- Check both `Cargo.lock` files and `apps/frontend/package-lock.json` against current advisories; record database revisions, locked versions, and the Linux feature trees. Include build tools, the image base and AppImage libraries. A lockfile inventory is not a list of the system libraries a running process loads. Do not equate an offline or failed scanner with a pass.
- The RC5 identity client uses `rsa 0.9.10` through `openidconnect 4.1.0`. [RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html) concerns private-key operations. The receiver verifies provider signatures with **public** keys. Test fixtures can sign; the production client does not sign or decrypt with this crate. Recheck both reverse dependency trees, private-key usage and upstream releases before accepting this exception. Do not extend it to private-key signing, client assertions or decryption.
- Keep the desktop PDF renderer and both Rust parsers current. Test import, indexing, the actual packaged reader, exact old-version citations and stored annotations after updates. Validate the same binaries through the owner API, team client and browser, not just development builds.
- Keep the release checksums independently. Local checksums detect changed bytes, not who assembled the release. Verify distribution licensing and package provenance before public release.

## Account-enabled service checks

Use a fresh issuer client and disposable data, then repeat against the intended provider and proxy before cutover. Keep real secrets and callback URLs out of the evidence.

1. With two separate users sharing a display name, verify private notebooks and account IDs stay distinct. Sign out and sign back in without an invitation. Check a third administrator cannot open unassigned records. A shared browser must not show the previous person's data after an account switch.
2. Appoint a manager and add a reader. Review and share a redacted copy. Only its approved fields should open for the reader. Remove a direct role while a group still grants access; confirm the explanation matches the effective role. Remove the last route and retry an open tab, a linked device and an agent. Check suspension independently of provider offboarding.
3. Interrupt access checks, simulate a concurrent role change and an unavailable provider. The app must conceal unverified content, reject stale operations and keep existing owner synchronization available. Try a second listener and a restart without the provisioned account configuration; neither may bypass the policy.
4. Save the verified point's receipt separately. Restore it off-host, compare private and shared history, and inspect earlier assignments. Old browser sessions, enrollment codes, memberships and device grants must not resume. Recover one verified administrator and re-enable only a chosen member. Preserve the pre-upgrade rollback point.

## One week of real work

Record the build hashes, UTC start, end and participating devices outside the machine under test. Use two independently enrolled machines. Leave the GUI closed for part of the trial. Include a period offline, a failed command without a commit, a pause and a private project that must not appear in shared results. Do not backdate the clock, count imported timestamps as elapsed time or use synthetic repositories in place of this week.

From an approved folder, check delivery and the current project. Use a genuine non-sensitive test command in place of the example:

```sh
trusticanum status --json
trusticanum journal run -- cargo test
trusticanum sync
trusticanum handoff --project "$project" --json
```

Check **confirmed**, **pending**, capture gaps, missing or different record versions and the backup range separately. Publish only [the exact reviewed library](workspace-recovery.md#review-a-library-before-sending-it). A changed linked file is not the previous edition: refresh it deliberately and inspect [retained originals](recall.md#verify-an-earlier-original) before relying on them. Keep copies of intentionally excluded sources elsewhere.

Compare two [reviews](recall.md#review-a-period-as-it-was-known) with the same UTC bounds. Set `start` and `end` to dates in `YYYY-MM-DD` form. The end is exclusive.

```sh
trusticanum review --remote --project "$project" --since "$start" --until "$end" --save /private/as-known.json
trusticanum review --remote --project "$project" --since "$start" --until "$end" --include-late --save /private/corrected.json
```

Keep the first file. A later receipt or correction must not rewrite a fixed cutoff. Check the [clock and legacy receipt rules](recall.md#review-a-period-as-it-was-known). A restored legacy event with no receipt time is not evidence that it was visible before the cutoff. Record the version of the receiver and the number of unverified times. Open the sources for every conclusion. An assistant saying a test passed is not an observed successful command. Two similar attempts do not establish causality. Questions with no source stay unanswered.

## Loss, restore and release decision

1. Record a protected comparison set while the source is available: the exact event keys and full retained text hashes, immutable record versions and citations, published snapshot sequence and hashes of selected originals. Keep each project's visibility scope. Include every page, not just the first search result. Keep the material private.
2. Disconnect the original working machine. On a clean reader with no project folder, give a new agent only the symptom. Start the timer at sign-in. Within five minutes it should locate the original failure, explain why the approach changed, identify who accepted it **if recorded**, and state the remaining work. Require exact citation keys; include a deliberately unanswered question. Repeat with a human reader.
3. [Restore an independently held point](workspace-recovery.md#restore-after-losing-the-server) on another isolated server. Compare the ID with the separate receipt. Check event and library sequences, known and unknown arrivals and shared-history coverage. Verify no credentials were inherited; issue new grants. Reopen each original by hash, rebuild search and repeat the timed handoff. A same-host test is useful but does not demonstrate physical offsite safety.
4. Separately exercise 100 repositories and a non-Git control, two writers, retries and changing decisions. Compare all scoped timelines, full evidence, current and dated answers before and after the restore. Check another project, a restricted reader, withdrawn access, stale revisions and replayed operations. Test the same knowledge operations through the desktop, MCP and, for shared records, the optional browser.
5. Pass an old `shared:` key from a named agent to a human. Confirm the saved text, current version and effective status through CLI, MCP, browser and desktop. Resolve a stale edit older than ten history pages, recheck both parents, and try the same key outside the grant. For an owner device, compare explicit offline retention through the desktop and [scoped cache launcher](recall.md). Check that neither the ordinary reader nor team MCP can request it.
6. Keep the candidate label if any confirmed history is missing within the verified point, a retry duplicates an occurrence, a restricted scope discloses data, an answer lacks accessible evidence, or a required trial is incomplete. Report the exact gap. A passing build alone is not release acceptance.

## Human and agent action checks

These are test cases, not a claim that a trial passed. Use **disposable data** for edits and removals. Open the same saved identity from a second process. Then reverse the direction: change it through MCP and reopen the new version in the client. Record failures, refusals and untested actions separately.

| Human action | Corresponding MCP tools | What to compare |
| --- | --- | --- |
| [Workspace](../README.md#connect-an-mcp-client): attach an existing file or register one from a project tree | `list_project_directory`, `read_project_file`, `register_project_file`, `set_project_document`, `refresh_registered_file`, `relink_registered_file` | Same file and project, old and new version IDs. An unsupported text preview is read-only. Source stays in place. |
| Work on a note and remove just one citation | `get_note`, `save_note`, `list_note_citations`, `remove_citation` | Exact UTF-8 bytes, duplicate occurrences, previous version and stale-edit refusal. |
| Annotate an older PDF, erase one mark and cite a page | `read_pdf`, `create_pdf_highlight`, `create_pdf_drawing`, `erase_pdf_marks`, `send_highlight_to_note`, `cite_page`, `resolve_pdf_citation` | Edition, page, mark ID, normalized coordinates, preserved adjacent marks and exact note target. |
| Record a change of plan and link a Git revision if one exists | `record_decision`, `record_iteration`, `get_project_context`, `get_project_record`, `pin_git_evidence`, `open_git_evidence` | Recorded author, proposal versus acceptance, both versions, effective status, original rationale. Repeat without Git. |
| [Investigate a symptom](recall.md) and reopen the original failed command | `find_evidence`, `read_evidence`, `evidence_timeline`, `resume_project`, `review_work`, `check_citations` | Full source and exact keys across all pages, measured versus reported results, same cutoffs, unknowns and late corrections. |
| Check a handoff, find an original or explicitly keep activity offline | `check_handoff`, `locate_originals`, `cache_project_activity` | Separate pending events from unpublished records. Cancel retains nothing. Scoped offline save and repeat must transfer no other project or document. |
| [Review an assistant transcript](assistant-history.md#review-a-transcript-through-mcp) | `review_transcript`, `import_transcript` | One approved input, same destination and digest, no surprise network transfer. |
| [Publish or recover a library](workspace-recovery.md) | `preview_library_transfer`, `export_reviewed_library`, `verify_library_transfer`, `publish_reviewed_library`, `list_library_snapshots`, `recover_library_snapshot`, `restore_reviewed_library` | Reviewed hash, receipt, earlier versions, no silent replacement or switch of a working library. |
| [Share one item, revise and reconcile](shared-projects.md) | `preview_shared_evidence`, `write_shared`, `list_shared`, `read_shared`, `shared_history` | Exact content and parents through CLI, desktop and browser. A reader cannot edit. Revoke one grant without affecting another. |

**Scope is part of the test.** These are separate launchers, not permissions to add to one agent. A caller cannot approve its own capture, enroll as the owner, issue grants or upgrade a server. Choosing an OS folder, accepting a disclosure or switching profiles belongs to the operator. Recorded decisions are attributed statements. A writable library session cannot turn an agent's assertion into a measured command: that evidence comes from explicit execution or consented capture.
