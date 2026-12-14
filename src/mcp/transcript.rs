//! An operator-selected source, not a general filesystem reader or an
//! implicit upload capability on an existing MCP launcher.
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::CallToolResult,
    schemars, tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::Deserialize;

use crate::journal::{
    Journal, Status,
    historical::{Destination, Provider, Report, Review},
    https, validate_id,
};

pub struct Options {
    pub file: PathBuf,
    pub folder: PathBuf,
    pub provider: Provider,
    pub project: String,
    pub parent: Option<String>,
    pub allow_writes: bool,
    pub publish_to: Option<String>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PathKind {
    File,
    Folder,
}

struct PinnedPath {
    path: PathBuf,
    kind: PathKind,
    handle: fs::File,
}

impl PinnedPath {
    fn new(path: &Path, kind: PathKind) -> Result<Self> {
        use rustix::fs::{Mode, OFlags, open};
        let choose = "Choose a regular transcript file and an approved directory, not symlinks";
        let before = fs::symlink_metadata(path).context(choose)?;
        ensure!(kind.matches(&before), choose);
        let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        if kind == PathKind::Folder {
            flags |= OFlags::DIRECTORY;
        }
        let handle = fs::File::from(open(path, flags, Mode::empty()).context(choose)?);
        // Keep the selected object alive even if its pathname is unlinked.
        let pinned = handle.metadata()?;
        ensure!(
            pinned.dev() == before.dev() && pinned.ino() == before.ino(),
            choose
        );
        let pin = Self {
            path: path.canonicalize()?,
            kind,
            handle,
        };
        pin.check()?;
        Ok(pin)
    }

    fn check(&self) -> Result<()> {
        let changed =
            "The selected transcript or folder was replaced. Relaunch to select it again.";
        let meta = fs::symlink_metadata(&self.path).context(changed)?;
        let pinned = self.handle.metadata().context(changed)?;
        ensure!(
            meta.dev() == pinned.dev()
                && meta.ino() == pinned.ino()
                && self.kind.matches(&meta)
                && self.path.canonicalize().context(changed)? == self.path,
            changed
        );
        Ok(())
    }
}

impl PathKind {
    fn matches(self, meta: &fs::Metadata) -> bool {
        match self {
            Self::File => meta.is_file(),
            Self::Folder => meta.is_dir(),
        }
    }
}

struct Scope {
    directory: PathBuf,
    workspace: String,
    device: String,
    file: PinnedPath,
    folder: PinnedPath,
    provider: Provider,
    project: String,
    parent: Option<String>,
    destination: Option<Destination>,
    allow_writes: bool,
    operation: Mutex<()>,
}

fn check_route(status: &Status, folder: &Path, project: &str) -> Result<()> {
    ensure!(
        status
            .routes
            .iter()
            .any(|route| { route.path == folder && route.project_id.as_deref() == Some(project) }),
        "The selected folder is not directly approved for this project"
    );
    Ok(())
}

fn destination(status: &Status, server: &str) -> Result<Destination> {
    let sync = &status.sync;
    ensure!(
        sync.delivery == "connected"
            && !sync.receive_only
            && !sync.browse_only
            && sync.server_id.as_deref() == Some(server),
        "The selected writable HTTPS workspace does not match the paired destination"
    );
    let origin = sync
        .remote_host
        .as_deref()
        .context("Connect to the selected HTTPS workspace first")?;
    ensure!(
        https::canonical_origin(origin)? == origin,
        "Expected the paired HTTPS workspace origin"
    );
    Ok(Destination {
        server_id: server.to_owned(),
        host: origin.to_owned(),
    })
}

impl Scope {
    fn paths(&self) -> Result<()> {
        self.file.check()?;
        self.folder.check()
    }

    fn check_device(&self, journal: &Journal) -> Result<()> {
        ensure!(
            journal.workspace_id() == self.workspace && journal.device_id() == self.device,
            "The configured journal changed. Relaunch to select it again."
        );
        Ok(())
    }

    fn review(&self) -> Result<Review> {
        self.paths()?;
        let journal = Journal::open_read_only(&self.directory)?;
        self.check_device(&journal)?;
        let review = journal.review_transcript(
            self.provider,
            &self.file.path,
            &self.folder.path,
            self.destination.is_some(),
        )?;
        self.paths()?;
        ensure!(
            review.workspace_id == self.workspace
                && review.project_id == self.project
                && review.file == self.file.path
                && review.folder == self.folder.path
                && review.publish_to == self.destination,
            "The project approval or publish destination changed. Relaunch to select it again."
        );
        ensure!(
            review
                .fork
                .as_ref()
                .map(|fork| fork.parent_session_id.as_str())
                == self.parent.as_deref(),
            "A Codex fork requires its verified parent session pinned with --parent; an ordinary import must not specify a parent."
        );
        Ok(review)
    }

    fn import(&self, confirmation: &str) -> Result<Report> {
        ensure!(self.allow_writes, "Transcript imports are disabled");
        ensure!(
            confirmation.len() == 64
                && confirmation
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Use the exact confirmation from review_transcript"
        );
        let review = self.review()?;
        ensure!(
            review.confirmation == confirmation,
            "The transcript or capture policy changed. Review again before importing."
        );
        let mut journal = Journal::open(&self.directory)?;
        self.check_device(&journal)?;
        self.paths()?;
        // The backend again checks the exact reviewed content, folder, project,
        // device, approved ancestry and destination before committing. A race
        // after the read-only review cannot silently change what is imported.
        journal.import_transcript(
            self.provider,
            &self.file.path,
            &self.folder.path,
            confirmation,
            self.destination.is_some(),
        )
    }
}

#[derive(Clone)]
struct TranscriptServer {
    scope: Arc<Scope>,
    tools: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReviewParams {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportParams {
    /// Exact confirmation from the matching review. Applies the startup-pinned scope only.
    confirmation: String,
}

#[tool_handler(
    router = self.tools,
    name = "trusticanum-transcript",
    instructions = "Review the one configured transcript, not the live conversation. Check the source, project and optional publish destination before approving an import. Import records retained evidence, not a claim that the assistant's account is accurate or that anything executed."
)]
impl ServerHandler for TranscriptServer {}

#[tool_router]
impl TranscriptServer {
    #[tool(
        description = "Review the fixed source: approved project, source times, event counts, omissions, redactions, verified fork ancestry and optional destination. No transcript text is returned and nothing is imported.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn review_transcript(&self, Parameters(_): Parameters<ReviewParams>) -> CallToolResult {
        let scope = Arc::clone(&self.scope);
        super::run_blocking(move || {
            let _guard = scope
                .operation
                .try_lock()
                .ok()
                .context("Transcript operation in progress")?;
            scope.review()
        })
        .await
    }

    #[tool(
        description = "Import the reviewed transcript with its unchanged confirmation. Only an explicitly launched publishing session queues delivery to the displayed server. Retrying the identical import does not duplicate evidence.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn import_transcript(
        &self,
        Parameters(params): Parameters<ImportParams>,
    ) -> CallToolResult {
        let scope = Arc::clone(&self.scope);
        super::run_blocking(move || {
            let _guard = scope
                .operation
                .try_lock()
                .ok()
                .context("Transcript operation in progress")?;
            scope.import(&params.confirmation)
        })
        .await
    }
}

pub fn run(directory: &Path, options: Options) -> Result<()> {
    ensure!(
        options.folder.is_absolute(),
        "Choose an absolute approved folder"
    );
    validate_id(&options.project)?;
    if let Some(parent) = &options.parent {
        ensure!(
            matches!(options.provider, Provider::Codex),
            "--parent only applies to Codex forks"
        );
        validate_id(parent)?;
    }
    ensure!(
        options.publish_to.is_none() || options.allow_writes,
        "Publishing requires --allow-writes"
    );
    let file = PinnedPath::new(&options.file, PathKind::File)?;
    let folder = PinnedPath::new(&options.folder, PathKind::Folder)?;
    let journal = Journal::open_read_only(directory)?;
    let status = journal.status()?;
    check_route(&status, &folder.path, &options.project)?;
    let destination = options
        .publish_to
        .as_deref()
        .map(|server| destination(&status, server))
        .transpose()?;
    let scope = Arc::new(Scope {
        directory: journal.directory().to_owned(),
        workspace: journal.workspace_id().to_owned(),
        device: journal.device_id().to_owned(),
        file,
        folder,
        provider: options.provider,
        project: options.project,
        parent: options.parent,
        destination,
        allow_writes: options.allow_writes,
        operation: Mutex::new(()),
    });
    let mut tools = TranscriptServer::tool_router();
    if !options.allow_writes {
        tools.disable_route("import_transcript");
    }
    let server = TranscriptServer { scope, tools };
    drop(journal);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            let service = server.serve(stdio()).await?;
            service.waiting().await?;
            Ok(())
        })
}
