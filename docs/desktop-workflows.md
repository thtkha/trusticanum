# Use Trusticanum without opening a terminal

The Linux AppImage runs the local library and History without an account. For team work, the same desktop can open one shared project on a remote server. [Accounts and administration](accounts.md) live in the optional browser workspace. Running the server does not require the desktop or web assets.

## Find your way around

- **Documents** opens the local library. **Projects** opens linked folders and project notebooks. To give the reader more room, use **Toggle sidebar**. **Workspace help** explains the destinations and shortcuts.
- In the top bar, choose **Aa** to switch between **Console** (sans serif) and **Reading Room** (serif), or change the reading size from 15 to 21 px. Desktop remembers the choice on this device. The website keeps it only until the page reloads. Code, Markdown source, and PDF pages use their own type.
- While reading a file in **Projects**, expand **Recent evidence** below it to see up to three local entries for that project. Select a row to inspect the retained source in **Evidence**, or choose **Open project timeline** for more. The compact list leaves out prompts, command arguments, and output. It does not fetch remote history.
- Press **/** when not editing to focus file search. It searches your library or the selected project's registered files. **Ctrl+K** (**Cmd+K** on Mac keyboards) opens **Evidence** to search activity, decisions and source passages.
- **History**, **Evidence**, and **Shared** open separately from your reader. In each, use the top-left arrow, labeled with the document or view you're returning to. The document's reading position and unsaved draft stay in place; returning does not save the draft. Following a document result from Evidence can open a different source. **Esc** first goes back inside an evidence trail; in Shared it can prompt if an edit there is unsaved.
- An open Markdown file offers **Source**, **Preview** and **Side by side**. With multiple headings, **Document details → On this page** jumps to a heading in Preview or the rendered pane of Side by side. This outline doesn't appear in Source. **Toggle details** opens a docked panel on a wide window or a temporary drawer on a smaller one. Document splits can stack to fit. Save note edits before closing the app or switching libraries.

## Which workspace do you need?

| What you want to do | Where to start | What it grants |
|---|---|---|
| Work locally | **Projects**, **History**, or **Add knowledge** | No account required. Capture and upload stay off until you opt in. |
| Open your own remote history on another device | **Activity settings → Workspace connection**, with an **owner pairing code** | The owner's synchronized history and published snapshots across projects. **Browse only** and **Receive only** limit transfers, not what the device can read. |
| Work with a team | **Shared**, with a **device invitation**, or **Sign in on the web** | One shared project per device grant. No access to the owner's History or private notebooks. |
| Keep private decisions on the server | Sign in on the website and choose **My workspace** | Your account's private notebook, separate from desktop History and the document library. |

## Join a team from the desktop

1. Choose **Shared → Sign in on the web**. From an empty library, **Open an online workspace** takes you straight to the sign-in options. Choose **Open saved workspace**, or enter the team's HTTPS address, choose **Review workspace address**, and select **Open workspace in browser**. Review the destination before signing in with the organization's provider.
2. On the site, choose **My devices** or open the assigned shared project and choose **Connect my device**. In the **Connect my device** section, select the project, enter a label, and choose the least access the device needs. Choose **Get device code**, then **Show code** on the receipt. If the project is missing, give its manager the **Account ID** from **My workspace** so they can identify your account.
3. Back in desktop **Shared → Connect a project**, check the **Workspace URL**. If you opened the site from the app, it fills in that address for you; you can still change it. Paste the one-time device code into **Project invitation or device code**. Choose **Review connection**, check the workspace, project and role under **Review your connection**, then choose **Join this project**. A manager can also give you a device invitation directly. A browser invitation cannot be used here.
4. Search records or paste an exact `shared:` citation. Editors can add decisions and iterations, or use **Share evidence** to review one local source from the same project before publishing it.

Shared needs an online connection and holds one active project grant per desktop profile. Signing in on the website does not enroll the desktop or upload local files. Browser sign-out does not revoke a linked device; use **My devices** to revoke it. [Shared records and exact citations](shared-projects.md#5-desktop-and-optional-web-client).

## Record, find, and recover your own work

### Start with one project

1. In **Projects → New project**, choose an existing folder. In **Overview → Records**, choose **New decision** or **New iteration**. Use **Files → Register files** to register documents in place. Git and capture are optional.
2. In **Overview → Activity**, choose **Record activity…** for the folder. For a project linked to one folder, the same action is in its **…** menu. Review the path and destination, then choose **Allow recording**. To block future capture in a subfolder, use **History → Settings → Project recording → Excluded folders → Exclude a subfolder…**. This does not erase existing evidence or cancel queued uploads.
3. In **Activity settings → Assistant integrations**, choose **Set up Codex** or **Set up Claude Code**, then **Install and allow**. Restart the assistant, review Trusticanum in its `/hooks` screen, and start a fresh session in the approved folder. To review a saved transcript instead, use **Import an earlier session** in the same section. [Assistant setup and retained evidence](assistant-history.md).

**Pause capture** stops new capture and imports, not delivery. **Sync automatically** controls delivery, not recording. **Unlink this device** stops sync without deleting local history or revoking the server grant.

### Find the actual evidence

**History** filters local activity by project, text, or dates. **Evidence** has **Search**, **Timeline**, **Resume**, and **Review** views. On an owner connection, select **Workspace** to search online. Selecting it does not send the text you typed locally; submit the search when ready. **Keep activity offline → Save activity** caches only the selected project's activity, not its documents. [What online browsing can see](remote-browse.md#what-the-server-and-client-keep).

### Pick the right recovery copy

| To preserve or recover | In **History → Settings → Library & recovery** | What it does not do |
|---|---|---|
| Activity on this device | **Export archive…** saves one project or all History. **Verify or import…** adds missing events to matching History, or lets eligible unused History adopt the archive's workspace. | Does not include documents, enroll the device, or upload imported events. |
| Project records and documents | **Preview what will be copied → Save reviewed snapshot to a file…**. To recover, **Choose and verify a snapshot… → Restore to a new library**. | Does not include the journal, server accounts, or Git checkout. References alone do not retain file bytes. Restore leaves the current library untouched. |
| A published library on your owner server | On a writable owner connection, review and **Publish reviewed snapshot**. Check backup coverage, or **Restore to a new library** beside a retained snapshot. | Publication is not two-way editing. A receipt is not a separate backup. |

Keep local copies outside work folders and on independent storage. History archives contain plaintext evidence; library snapshots may contain full originals. A matching checksum checks integrity, not who made the copy. See [library snapshots and server recovery](workspace-recovery.md).

## What still needs the operator or CLI?

| Work | UI available | Still outside the desktop |
|---|---|---|
| Team accounts, roles, access, and audit | **Administration** in the OIDC-enabled web workspace manages accounts, creates shared projects, reviews credentials and audits changes. Project managers use **Manage access** for members, group mappings, and project invitations. | Deploy the server and site, configure the IdP, bootstrap or recover the server administrator, and issue legacy owner pairing codes. The desktop does not embed the admin panel or the personal notebook. Invite-only servers still use operator-issued invitations. |
| Protect or replace a server | With a destination already configured, web admins can use **Storage & backup → Run backup now** and recheck the retained point with **Verify restore point**. | Configure and enroll independent backup storage. Verify a separate offline copy and restore a failed server into fresh state as the operator. [Server restore procedure](workspace-recovery.md#restore-after-losing-the-server). |
| Record or remove evidence outside an assistant session | Desktop approves and excludes folders, pauses capture, imports complete transcripts and verified archives, and lets you archive projects. | Measured command execution (`journal run`), ingestion of an already-completed result (`journal record`), and reviewed local-only purge (`journal delete-local`) are CLI workflows. [Headless journal](headless-journal.md). |
| Let an agent work without a human interface | A manager can issue a named project agent grant and copy a credential-free MCP configuration using **Set up MCP** in the web workspace. | Enroll the separate agent profile and run its project-scoped MCP launcher in the host agent. MCP is not a service-administration channel. [Named agent setup](shared-projects.md#4-let-a-named-agent-participate). |
