# Trusticanum

A headless engineering journal and document workspace for developers and agents. Keep the failed test, the correction and the reason a decision changed, even when no commit was made. Recover confirmed history from another computer without having the old checkout or asking the assistant to write a summary.

[Illustrated guide to the RC.3 core workflow (PDF, 4 pages)](docs/trusticanum-features.pdf) · Follow a failed rollout from the first command to a handoff on another machine.

**Using the app?** [Illustrated workspace quickstart (PDF, 7 pages)](docs/trusticanum-workspace-quickstart.pdf) · [Desktop walkthrough](docs/desktop-workflows.md) · [Sign in, use a private notebook and share a reviewed copy](docs/accounts.md#first-day-on-a-team) · [Manage people, projects, devices and backups](docs/accounts.md#manage-a-team-without-the-server-shell).

## Start headless · 1.0.0-rc.5

**Release candidate, not stable.** Upgrade a copy before moving live data. [How to verify an upgrade, a new machine and a restore](docs/release-checks.md) · [Human and agent action checks](docs/release-checks.md#human-and-agent-action-checks).

Use the Linux `trusticanum` executable, or build it with Rust, a C/C++ toolchain, CMake, Clang and libclang. No desktop, Node, WebKit or separate model installation is required.

```sh
cargo build --locked --release --bin trusticanum
export PATH="$PWD/target/release:$PATH"
trusticanum --version
```

To see what gets recorded without touching your work, [try a command in a disposable journal](docs/headless-journal.md#try-it-without-recording-your-work).

**For your own work**, start with `trusticanum status`. It sets up private local storage and shows the device ID and next step. There is no journal to name, folder to create, or Git repository to initialize. This does **not** enable recording, install assistant hooks or contact a server. If you need [literal-value redaction](docs/headless-journal.md#what-is-recorded), configure it **before** first setup.

For remote recovery, [connect to a self-hosted HTTPS workspace](docs/workspace-recovery.md) **before the first recording**. You need its URL and a one-time code, not SSH or a hosted account. [Existing SSH aliases](docs/headless-journal.md#connect-a-remote-journal) still work. Replace the URL and folder below with yours, or skip the connect line to work locally.

```sh
trusticanum status
trusticanum connect https://knowledge.example.org  # review workspace and access; code prompted separately
trusticanum add /path/to/payments           # review & approve this existing folder
trusticanum integrate codex                 # optional; separate consent
trusticanum integrate claude                # optional; independent consent
trusticanum status                          # or status --json for automation
```

After installing, **restart the selected assistant, review the Trusticanum entries in `/hooks` and start a fresh session** in that project. Send a non-sensitive prompt. Status distinguishes “waiting for first activity” from an actual local observation. Installation alone cannot grant the assistant’s trust. Recorded text, including supported tool output, is plaintext. Nothing is written to the project. Non-interactive `add` and `integrate` preview only unless you pass `--apply`. See [assistant setup, transcript import and upgrades from 0.8](docs/assistant-history.md).

Without an assistant, run `trusticanum journal run -- cargo test` from an approved folder. Review evidence with `trusticanum journal list` and `trusticanum journal show EVENT_ID`, or use the [project-scoped read-only MCP launcher](docs/headless-journal.md#read-as-a-person-or-agent).

`connect` starts automatic delivery and retry for **new activity**, not pre-existing history or documents. `journal pause` stops recording, not delivery; `sync --off` stops automatic transfers, not recording. No login service is installed. `trusticanum status` distinguishes pending records, workspace receipts and the last verified backup. A receipt alone is not a backup.

**Bring a document library online:** run `trusticanum library preview` locally, then `trusticanum library snapshots` to inspect the connected workspace. Publishing requires an explicit reviewed digest and server ID. [Choose which originals and Git excerpts to preserve, configure independent backups and recover onto a replacement machine](docs/workspace-recovery.md). This is a point-in-time copy, not two-way editing.

**Run your own host-only server:** [Deploy the headless release with Docker Compose](docs/docker-headless.md). The HTTPS API listens at `https://127.0.0.1:18443` and uses a persistent volume. No GUI, SSH, source tree mount or public port is required. A local volume is not an offsite backup.

## Share one project with a person or agent

**Do not pair a teammate as an owner device.** Owner devices can read across the owner's workspace. For a regular teammate, use a [persistent project role](docs/accounts.md#who-can-do-what) on an account-enabled server. For a guest or agent, issue a [one-project invitation](docs/shared-projects.md). A reader sees only the copies and records shared with that project. An editor can contribute without gaining access to anyone's personal journal.

**With single sign-on**, open the workspace URL. Start in **My workspace**, then use **Review & share a copy** to publish selected text to a project. A session can expire without ending your membership. In **My devices**, get a code for one desktop or CLI project. **Administration** is available only to designated administrators when the operator explicitly enables it. [Configure a generic OIDC provider and the optional web console](docs/accounts.md#enable-accounts). No sign-in is required for local work.

**With a device invitation**, start with `trusticanum team join URL`, then `team status` and `team list`. A named agent uses `team mcp --grant ID`; writes require both an editor grant and `--allow-writes`. The desktop's **Shared** view uses the same service. An [optional web client](docs/shared-projects.md#5-desktop-and-optional-web-client) gives a colleague access without installing the desktop. The server stays API-only unless explicitly configured.

Copy the exact `shared:` citation from an open version. Another member can paste it into Shared search, or an agent can use `read_shared` with `include_current: true`, to distinguish the saved explanation from the decision in effect now. A citation never grants access.

## Pick up a project on another machine

On a paired reader, find a project by name, then use its ID. No checkout or library restore is required.

```sh
trusticanum recall projects --remote
trusticanum resume --remote --project "$project" --text
trusticanum review --remote --project "$project" --text
trusticanum recall check "$record_key" --remote --project "$project"
trusticanum recall read "$key" --remote --project "$project"
```

[Resume work](docs/recall.md#resume-one-project) separates accepted decisions from proposals, recorded follow-ups, the latest sampled conversation and recent command outcomes. A later successful run does **not** close a failed investigation. Check a decision's saved citations to see what the reader can actually reopen. Availability is not proof of the claim.

Use `trusticanum resume` inside a uniquely linked project for this device only. On desktop choose **Ctrl+K → Resume → Workspace** or **This device**, select one project, then open a record and choose **Check citations**. An agent uses `resume_project`, `check_citations` and `read_evidence` on the [read-only MCP launcher](docs/recall.md#give-an-agent-a-starting-point).

[Review a period](docs/recall.md#review-a-period-as-it-was-known) from the CLI, **Ctrl+K → Review** or MCP (`review_work`). Compare what a reader could verify on Friday with Monday's corrections. A late upload, an unknown arrival time and a later successful retry are different facts. Save a full private report with `--save NEW_FILE`.

## Did an older file survive?

Editing a linked file in place can leave an earlier version unavailable in the latest publication. It may still exist in a previous one. In **Evidence → Workspace**, select the project and document, then **Original versions → Check earlier publications**. Or [check from a headless client or MCP reader](docs/recall.md#verify-an-earlier-original). The server checks its stored bytes and returns a checksum and an `original:` citation, not a file or a backup guarantee. To verify a cited original again, open its key in the same project on a paired HTTPS client.

## Check what another device can see

Run `trusticanum handoff` inside a linked project on a paired HTTPS client, or open the project on desktop and choose **Overview → Handoff → Check handoff**. The tab appears when the desktop has a paired HTTPS connection. A confirmed command does not mean your decision was published. Even equal record counts can hide a correction. The check compares current decisions and iterations with the reviewed workspace publication, reports pending activity and backup ranges separately, and changes nothing. Open both versions side by side to see what differs.

An agent on the author's machine can use `check_handoff` only with the explicit `recall mcp --project PROJECT_ID --allow-handoff` launcher. [How to check a handoff, interpret differences, and verify from a separate reader](docs/recall.md#check-a-handoff-before-leaving-a-project).

## Find evidence across projects

From an approved project, try `trusticanum find 'Why did users suddenly get logged out?'`. On a replacement device you can ask without cloning a repository, restoring files or downloading the whole history:

```sh
trusticanum connect https://knowledge.example.org:8443 --browse-only
trusticanum find --remote --all 'Why did users suddenly get logged out?'
trusticanum recall read --remote --all "$key"    # complete key from a search result
trusticanum recall projects --remote
trusticanum timeline --remote --all --limit 20
trusticanum timeline --remote --project "$project" --source records --oldest-first
trusticanum recall cache "$project"               # optional: save only its activity offline
```

Use [Timeline](docs/recall.md#walk-through-a-week) to answer **what happened, in what order?** Every repeat is a separate occurrence. Filter by dates, literal text, source, device or session. Omit `--remote` to stay local. The read-only MCP tool is `evidence_timeline`; on desktop, open **Ctrl+K → Timeline**.

Read an original failure, decision version, iteration, document section or Git reference rather than relying on a generated answer. The agent equivalent is `trusticanum recall mcp --remote --project "$project"`. Access is read-only and project-limited unless the launcher permits expansion. [Evidence, coverage and tool contracts](docs/recall.md) · [One project, several repositories](docs/multiple-folders.md) · [Online and offline reading](docs/remote-browse.md)

**Upgrading from 0.8?** Preserve a verified backup and upgrade the server, helpers and readers before sending new Claude or transcript event types. Old hooks are not silently rewritten. [Upgrade procedure](docs/assistant-history.md#continue-automatic-sync-after-upgrading-from-08).

## Start the desktop workspace

Install the [Tauri 2 system prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform, plus Rust and a recent Node.js (22.13 or newer).

On an up-to-date Arch Linux system, install `webkit2gtk-4.1` with `sudo pacman -S --needed webkit2gtk-4.1`. This package supplies both libraries Cargo checks. Verify that `pkg-config --modversion webkit2gtk-4.1 javascriptcoregtk-4.1` prints two versions before building.

From the project directory, build the shared frontend and launch the app.

```sh
npm --prefix apps/frontend ci
npm --prefix apps/frontend run build
cargo run --manifest-path apps/desktop/Cargo.toml --locked
```

The app opens its document workspace on first launch and stores the library index and settings in app data. On Linux the default is `${XDG_DATA_HOME:-$HOME/.local/share}/org.rustyknowledge.workspace/library`. Set `TRUSTICANUM_LIBRARY=/absolute/path` when launching to open a specific existing library. The storage identifier is unchanged so existing workspaces reopen in place. The former `RUSTY_KNOWLEDGE_LIBRARY` variable remains a fallback.

Use **Documents**, **Projects**, **Evidence**, **History**, and **Shared** in the workspace navigation. **Workspace help** lists shortcuts. Press **/** outside an editor to focus the library or project file search; press **Ctrl+K** (or **Cmd+K**) to open **Evidence** for activity, decisions and source passages on this device or a paired HTTPS workspace. **History** opens the local timeline. From **Evidence**, **History**, or **Shared**, the top-left arrow returns to the open document or project view without saving or discarding a local draft.

Use the gear for **Activity settings**, or open **Settings** from **History**. To approve recording for a project, choose **Overview → Activity → Record activity…** and review the folder and destination. Linking a folder does not enable recording. Under **Assistant integrations**, set up Codex or Claude Code with the helper bundled in the AppImage; a development build without the helper shows the CLI alternative. Each assistant still controls hook trust. Importing an earlier session is a separate, reviewed action.

Use **Workspace connection** to enter a URL and one-time code, or open advanced options for SSH. **Browse only** reads online with no automatic transfer. After pairing, if the local library has no documents, choose **Browse workspace** to open the server catalog without restoring a library. **Receive only** recovers activity without publishing. **Library & recovery** shows which snapshots the most recent backup covers. Restore to a new library, inspect it and choose **Open this library**; you can return to the original. Unlinking stops delivery. Archiving moves a project out of the active list and retires its direct recording permission. Neither deletes history.

In **Documents**, select a collection to expand its files directly in the sidebar. **Unfiled** shows documents that belong to no collection and expands independently. The folder button toggles grouping by directory. Use the plus button to create a collection, and **Add to collection** in a document's Details to file it.

1. In **Add knowledge**, choose **Register files** or **Register paths** to add existing PDFs, Markdown, plain text, or HTML in place. The **Browse directories** button groups registered documents by parent path. In **Document details**, use **Refresh file** if the file changed or **Relink file** if it moved.
2. Open a PDF and a Markdown note, then use **Toggle split view** to see them together. When the reading area is narrow, the panes stack.
3. Use the **Source**, **Preview**, or **Side by side** icons in the Markdown reader. Edit paragraphs, headings, and list text directly in Preview for the current version of a workspace note. In Side by side, edit Markdown in the source pane and see the draft in the preview pane. With more than one heading, **On this page** in **Document details** jumps to a heading in the rendered view. Select **Save** (Ctrl+S or Cmd+S) to create a new searchable version. Linked originals and earlier versions open read-only.
4. Search the library and select a result to open its source in the reader.

Markdown preview renders inline `$…$` and display `$$…$$` equations offline. The desktop uses the Rust [math-core](https://github.com/tmke8/math-core) library to convert supported LaTeX math to MathML. Unrecognized or incomplete formulas stay visible as source.

Use the PDF toolbar’s layout icons for vertical scrolling, horizontal scrolling, or two-page spreads. The Fit icon cycles through fitting the width and height. Use the plus and minus buttons, Ctrl+plus/minus, or Ctrl+scroll to zoom. Ctrl+scroll keeps the spot under the pointer in view.

Use the annotation toolbar to highlight text, draw freehand or with a line, arrow, rectangle, or ellipse, or place a page note. The color swatch opens five presets and a custom color wheel. Select the eraser and click or drag over saved marks to remove them. Use the pointer icon or press Escape to return to regular text selection.

Open **Highlights** or **Drawings and notes** in Details to jump to a saved mark. The pencil icon beside a highlight edits its optional note. Annotations belong to the PDF version and page in the library. Plain-text and HTML files open as readable text in the workspace.

With a PDF and an editable Markdown note open side by side, use **Cite page** in the PDF toolbar or **Send to note** next to a saved highlight in Details. Sending a highlight adds its quote, optional comment, and citation to the note draft. Click a citation in the rendered note to reopen the captured PDF version and page. **Remove citation** clears that occurrence from the draft. Save to refresh the paper's **Backlinks** in Details. Earlier versions preserve the citations they originally contained.

Use **Toggle sidebar** in the top bar to give the reader more room. At smaller widths, **Toggle details** opens a dismissible drawer instead of keeping a panel beside the document. Drag the thin dividers to resize the sidebar, the docked details panel, or the document split. You can also focus a divider and use the arrow keys. The app restores open library tabs, PDF pages, pane widths, and split layout. Save note edits before closing the app.

Click the sun or moon icon to switch between light and dark. The app remembers your choice across launches.

DOI lookup uses Crossref. The desktop app can download individual open-access PDFs from the [documented PLOS publisher endpoint](https://api.plos.org/text-and-data-mining.html) for supported journals. Other records and unavailable downloads appear as metadata-only. Imported PDFs, notes, and keyword search are available offline.

## Record and recover project decisions

Open **Projects** in the workspace navigation. Use **New project** to choose a working directory first, then confirm the project details. Select a project name in the sidebar to open it. In **Overview**, use **Records** for decisions and iterations, **Files** for registered documents and linked working folders, **Activity** for recording and history, or **Handoff** on a paired HTTPS connection.

Open a project to browse its linked folder in the sidebar. Indexable files are highlighted in the tree. Open one to read it, use its right-click **Add to collection** menu, or drag it onto a collection in the sidebar. These actions register the file in place when needed. Other UTF-8 files open in a read-only text preview with offline syntax coloring for recognized languages. Binary and other non-UTF-8 files show a notice. In **Files**, use **Register files** or expand **Add by path or from your library → Attach registered file** to include documents elsewhere. Search in a selected project covers its registered files. **Overview** stays beside the document tabs while a project is open. **Documents** opens the whole library.

Switch between **Documents** and **Projects** to return to the tabs, reader positions, search, and drafts you left in each view. Drag the horizontal lines between **Projects**, **Working folder**, and **Collections** to give a section more space. You can also focus a divider and press Up or Down. The app remembers the section sizes.

Open the project's **…** actions menu or right-click its name and choose **Archive project…** to keep its decisions and history. **Archived projects** offers **History** and **Restore**; restoring a project does not re-enable recording. **Remove project** is different: it deletes that library's project records, not its working folder, documents or independent activity timeline. Removing a document clears its workspace copies, versions and annotations, not the original registered file. Neither action edits previously published snapshots.

In **Records**, choose **New decision** or **New iteration** as you work. Say whether the rationale was recorded at the time, reported later, inferred from evidence, or is unknown. Add the date of the change when available. An edit creates a new record version. An accepted decision can supersede an earlier one.

With Git installed, a project that opens at a Git working tree root can use that repository for evidence immediately. For a project whose working directory has no repository, choose **Files → Git repositories → Link Git repository** to use an existing local working tree elsewhere. In a decision or iteration form, use **Pin Git evidence** to attach a commit, with an optional file and line range. **Open pinned Git evidence** reads the commit from its original repository. Issue and PR URLs can go in ordinary references. Projects support documents and other evidence independently of Git.

Use **Find context** with a code path or a question about a behavior. Add a recorded revision when you need historical context. The same records and versioned evidence are available from MCP. Choose **Refresh projects** to load records written by another client.

Once the bundled model is ready, a project question that misses keyword search can match the rationale in up to 32 decisions within the selected project and revision. Code references, IDs, and revision queries retain exact lookup.

## Build an AppImage locally

On Linux, use the same Tauri prerequisites as above, plus the C++ toolchain, CMake, Clang, and libclang needed for offline inference. The first build may download locked dependencies and Tauri's bundling tools.

From the checkout root, build the native helper before bundling so capture and sync can keep running after the AppImage unmounts. Build the companion separately for terminal and MCP use.

```sh
(
  set -eu
  host=$(rustc -vV | sed -n 's/^host: //p')
  test -n "$host"
  export CARGO_TARGET_DIR="$PWD/target/appimage-build"
  npm --prefix apps/frontend ci --include=dev
  npm --prefix apps/frontend run build
  cargo build --locked --release --target "$host" --no-default-features --bin trusticanum-activity
  export TRUSTICANUM_ACTIVITY_HELPER="$CARGO_TARGET_DIR/$host/release/trusticanum-activity"
  (
    cd apps/desktop
    APPIMAGE_EXTRACT_AND_RUN=1 ../frontend/node_modules/.bin/tauri build \
      --config tauri.appimage.conf.json --bundles appimage --target "$host" \
      --features inference --ci --no-sign -- --locked
  )
  cargo build --locked --release --target "$host" --bin trusticanum
  cd "$CARGO_TARGET_DIR/$host/release"
  sha256sum trusticanum bundle/appimage/*.AppImage > SHA256SUMS
  sha256sum --check SHA256SUMS
)
```

The checks print the AppImage path relative to `target/appimage-build/<host>/release/`. From that directory, run `./bundle/appimage/<filename>.AppImage`, replacing `<filename>` with the actual name. Set `APPIMAGE_EXTRACT_AND_RUN=1` if FUSE mounting is unavailable. The companion executable is `./trusticanum` in the release directory.

On first launch the AppImage creates its library under the app's local data directory. To reuse a CLI library, set `TRUSTICANUM_LIBRARY` to that path when launching.

This build targets the native Linux architecture. To distribute to older Linux versions, build and test on the oldest supported base system. [Tauri AppImage guidance](https://v2.tauri.app/distribute/appimage/#limitations)

## Use the document library CLI

```sh
cargo build --locked
target/debug/trusticanum init
target/debug/trusticanum import ./runbook.md
target/debug/trusticanum import ./paper.pdf
target/debug/trusticanum search 'checkpoint journal'
```

Set `--library /absolute/path` or `TRUSTICANUM_LIBRARY` to choose a library. Otherwise the CLI honors an existing `.knowledge/library.sqlite` in the current directory and falls back to the desktop's selected or default user library. `add` does not create `.knowledge` in a project. These settings do not control the command journal. Markdown, plain text, HTML files, and PDFs with extractable text are supported. Add `--linked` to `import` to leave the original in place. Reimport a changed source at the same path to create a new version. Linked originals can change independently of the library, so retain a copy when you need the exact original for a historical citation.

Use `list`, `inspect`, `sections`, `tag`, `collect`, and `collections` to browse and organize the library. `section DOCUMENT_ID SECTION_ID` retrieves the cited passage. `import-paper IDENTIFIER` resolves an arXiv identifier or a DOI registered with Crossref. Supply `--attachment ./paper.pdf` to include a local PDF. Metadata-only records appear in `list` and `inspect`.

The library stores canonical metadata in `library.sqlite` and managed files in `originals/`. `rebuild` regenerates `derived/`. For a portable copy use `library export --to FILE` and `library verify FILE`. [Choose linked originals explicitly](docs/workspace-recovery.md#review-a-library-before-sending-it). A reference or retained text is not the original file.

## Offline semantic search

The AppImage, its CLI companion and the standalone headless release include the same [35.1 MiB English embedding model](models/BGE-small-NOTICE.md). No download, account, model selection or enable step is needed. A writable client verifies and materializes the model from the executable in the library’s `models/` directory on first searchable content. It also prepares the model for workspaces containing only project decisions. Initial use therefore needs about 35 MiB of free space per library, plus the index.

Import a file, save a note or record a decision. Keyword search works while the background worker catches up. The desktop search icon reports progress, and hybrid search reports any fallback. Existing libraries catch up on opening in the desktop or a write-authorized MCP session. A strictly read-only MCP session never installs or builds anything. Journal capture, recovery and literal History filtering are independent of this model. Unified `find` also supports hybrid ranking without a document library: it uses the bundled weights directly and reports partial semantic coverage. [How evidence ranking differs from document indexing](docs/recall.md#what-was-searched).

```sh
trusticanum status
trusticanum vsearch 'how to resume after a failed import'
trusticanum query 'how to resume after a failed import'
```

`index` waits for indexing; use it for a headless catch-up or repair. `rebuild` recreates derived data. To use a different local GGUF for document queries, pass `--model /absolute/path/to/model.gguf` to both `index` and the querying process, or use `TRUSTICANUM_MODEL` (legacy `RUSTY_KNOWLEDGE_MODEL` also works). A deliberate development build using `--no-default-features` excludes inference and the model.

## Connect an MCP client

Use [`recall mcp`](docs/recall.md#give-an-agent-a-starting-point) for unified local or remote evidence, including original tool output. Use the separate **library** launcher below for authoring notes, decisions, iterations and citations.

Use the `trusticanum` companion built alongside the AppImage, or build it with `cargo build --locked --release --bin trusticanum`. Select a library with `--library` and start the `mcp` subcommand. Alternatively, `trusticanum mcp --workspace` explicitly shares the desktop library when no library override is set. Plain `mcp` does not silently expose it if no local library exists. The default grants read-only access. This example uses the `mcpServers` configuration format.

```json
{
  "mcpServers": {
    "trusticanum": {
      "command": "/absolute/path/to/trusticanum",
      "args": ["--library", "/absolute/path/to/library", "mcp"]
    }
  }
}
```

Add `--allow-writes --actor "Agent name"` after `mcp` to enable write operations and attribute project records. Add `--import-root /absolute/path/to/allowed-directory` to authorize file registration, relinking, refresh, imports, and Git linking or pinning within that directory. MCP Git pinning requires the working tree and its Git data inside that scope. Use `--init` with write access to initialize a new library.

`register_file` adds a file in place, and `list_documents`, `search`, and `get_section` let agents use registered material. `link_git_repository`, `pin_git_evidence`, and `open_git_evidence` attach and reopen pinned history. `list_note_citations` returns the exact occurrences for `remove_citation`, which creates a new version of the note.

Use `list_projects` to discover linked working directories, `list_project_documents` for a project's registered files, and `search_project` for cited keyword passages within a project. Writers can use `set_project_document` to attach existing records from elsewhere. Supply `working_directory` to `create_project` or call `set_project_directory` with the directory inside the configured `--import-root`.

`get_project_context` selects up to 5 ranked records by default (maximum 20). If their bodies exceed the 64 KiB structured response budget, it keeps shorter records that still fit and sets `truncated` to true. Each entry in `omitted_records` gives the original one-based rank, `record_id`, `version_id`, and `context_status`. Pass both IDs and the same `project_id` to `get_project_record` to open that exact version. Use `context_status` for the query, since a decision accepted in that snapshot may have been superseded later. The separate `missing` flag describes a gap in recorded rationale.

For a reversible change, a writable MCP session can call `set_project_archived` with `project_id`, `archived` and the reviewed `expected_folder` from `list_projects`. Archiving retires the matching direct recording approval on this device. Restoring a project does not re-enable recording. The separate `remove_project` and `remove_document` operations remove workspace records but preserve working directories and registered source files on disk.

After [recovering a library](docs/workspace-recovery.md#review-a-library-before-sending-it), point MCP at that copy to read the same document versions, decisions and citations. To inspect synchronized activity, use the separate read-only `trusticanum journal mcp --project PROJECT_ID` launcher. A normal authoring or recall session cannot publish, import a transcript, or change operator settings. Two separate owner-controlled launchers cover [one selected transcript](docs/assistant-history.md#review-a-transcript-through-mcp) and [reviewed library transfer](docs/workspace-recovery.md#authorize-a-library-transfer-through-mcp). Pairing, granting access, trusting hooks, approving folders for capture and administering the server or its backups are operator actions, not authority an agent can give itself.

With `--import-root` configured, `list_project_directory` browses the linked project folder one level at a time, including unregistered entries. `read_project_file` reads the same first 512 KiB of UTF-8 text as the desktop. Pass `next_cursor` back as `cursor` until absent or null; `source_truncated` on a paged result means the file extends beyond the preview. If the folder or preview changes, start again. With writes enabled, `register_project_file` can register a supported entry in place and add it to an existing collection. The project folder and requested paths must be within the configured directory.

`list_git_repositories` includes the project's working directory when it is a Git working tree. It returns its JSON array in MCP text content. Clients reading the raw protocol can parse that array from the text response.

MCP shares the library's semantic model and index with the desktop. `semantic_search_status` reports readiness and indexing progress. Writable sessions schedule indexing automatically. Use `search` for keywords, `vsearch` for semantic results or `query` for hybrid results with a keyword fallback.

The server exposes documents and versions, search and previews, original PDF chunks, backlinks, and versioned notes and annotations. Writable sessions can import documents and papers, organize the library, save cited notes, edit PDF marks, and capture project decisions and iterations.

The workspace-session tools use the `desktop` session by default. Choose a separate name with `--session` for an independent session. In the app, use **Restore session** to apply state saved by MCP. Use the same library path on both surfaces.

## Verify

Run the headless checks with Rustfmt and Clippy installed:

```sh
cargo fmt --all -- --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The explicit recovery and transfer tests need OpenSSL and permission to bind a private loopback listener. Run them in a disposable test environment:

```sh
cargo test --locked --test recovery --test library_transfer_mcp -- --ignored
```

To check the desktop, install the system prerequisites and build the frontend first:

```sh
npm --prefix apps/frontend ci --include=dev
npm --prefix apps/frontend run build
npm --prefix apps/frontend run build:web
cargo fmt --manifest-path apps/desktop/Cargo.toml -- --check
cargo test --manifest-path apps/desktop/Cargo.toml --locked
cargo clippy --manifest-path apps/desktop/Cargo.toml --locked --all-targets -- -D warnings
```
