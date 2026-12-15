//! Administrator operations are local commands, not routes on the public
//! endpoint. A browser, SSH daemon and desktop are all optional.
use crate::print_json;
use anyhow::{Context, Result, ensure};
use rusty_knowledge::journal::{
    Journal, backup, https,
    team::{Channel, MemberKind, Role},
};
use serde_json::json;
use std::{net::SocketAddr, path::PathBuf, time::Duration};

#[derive(clap::Args)]
pub(super) struct Args {
    /// Dedicated private workspace state, not the client or document library.
    #[arg(long, env = "TRUSTICANUM_SERVER", global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}
#[derive(clap::Args)]
struct IdentityOptions {
    /// Enable generic OIDC at one issuer. Register WEB_ORIGIN/v3/oidc/callback.
    #[arg(long, requires_all=["oidc_client_id","web_origin"])]
    oidc_issuer: Option<String>,
    /// Authorization-code client registered with the identity provider.
    #[arg(long, requires = "oidc_issuer")]
    oidc_client_id: Option<String>,
    /// Private (0600) secret file. Omit for a public client. PKCE is always used.
    #[arg(long, requires = "oidc_issuer")]
    oidc_secret_file: Option<PathBuf>,
    /// Explicitly require client_secret_post rather than the normal HTTP Basic.
    #[arg(long, requires = "oidc_secret_file")]
    oidc_secret_post: bool,
    /// Optional PEM CA bundle for a private identity provider.
    #[arg(long, requires = "oidc_issuer")]
    oidc_ca: Option<PathBuf>,
    /// Sign-in button label, e.g. Company SSO.
    #[arg(long, requires = "oidc_issuer")]
    oidc_name: Option<String>,
    /// Extra scope, repeatable. Only claims from signed ID tokens are accepted.
    #[arg(long, requires = "oidc_issuer")]
    oidc_scope: Vec<String>,
    /// A signed ID-token array of exact group names. No implicit roles.
    #[arg(long, requires = "oidc_issuer")]
    oidc_groups_claim: Option<String>,
    /// Admit only accounts in this group (also applies to administrators).
    #[arg(
        long,
        requires = "oidc_groups_claim",
        conflicts_with = "oidc_allow_signup"
    )]
    oidc_allowed_group: Option<String>,
    /// Explicitly allow any user admitted by this issuer/client to register.
    #[arg(long, requires = "oidc_issuer")]
    oidc_allow_signup: bool,
    /// Bootstrap the first administrator only for this exact issuer subject.
    #[arg(long, requires = "oidc_issuer")]
    oidc_bootstrap_subject: Option<String>,
    /// Explicitly expose administrative API actions to server administrators.
    #[arg(long, requires = "oidc_issuer")]
    oidc_admin_api: bool,
}

impl IdentityOptions {
    fn config(
        self,
        origin: Option<&str>,
        backup_to: Option<PathBuf>,
    ) -> Result<Option<https::AccountConfig>> {
        let Some(issuer) = self.oidc_issuer else {
            return Ok(None);
        };
        Ok(Some(https::AccountConfig {
            origin: origin
                .context("Specify --web-origin for sign-in")?
                .to_owned(),
            issuer,
            client_id: self.oidc_client_id.context("Specify --oidc-client-id")?,
            secret_file: self.oidc_secret_file,
            secret_post: self.oidc_secret_post,
            ca: self.oidc_ca,
            label: self
                .oidc_name
                .unwrap_or_else(|| "Single sign-on".to_owned()),
            scopes: self.oidc_scope,
            groups_claim: self.oidc_groups_claim,
            allowed_group: self.oidc_allowed_group,
            allow_signup: self.oidc_allow_signup,
            bootstrap_subject: self.oidc_bootstrap_subject,
            admin_api: self.oidc_admin_api,
            backup_to,
        }))
    }
}

#[derive(clap::Subcommand)]
enum Action {
    /// Create a server profile. No listener or device access is enabled yet.
    Init {
        #[arg(long)]
        workspace: String,
        #[arg(long)]
        redact_env: Vec<String>,
    },
    /// Explicitly enable HTTPS on a dedicated, existing SSH receiver.
    Adopt {
        #[arg(long)]
        workspace: String,
    },
    /// Start the Rust HTTPS service in the foreground.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8443")]
        listen: SocketAddr,
        /// TLS certificate chain in PEM.
        #[arg(long)]
        cert: PathBuf,
        /// Automatically back up to independent storage already enrolled with
        /// 'server backup --to PATH'. Runs on startup and at each interval.
        #[arg(long)]
        backup_to: Option<PathBuf>,
        /// Seconds between automatic backup attempts (default: 3600).
        #[arg(long, requires = "backup_to", value_parser = clap::value_parser!(u64).range(1..=86400))]
        backup_interval: Option<u64>,
        /// Optional directory containing just the compiled team web assets.
        #[arg(long, requires = "web_origin")]
        web_root: Option<PathBuf>,
        /// Exact public HTTPS origin for browser login or the optional web reader.
        #[arg(long)]
        web_origin: Option<String>,
        #[command(flatten)]
        identity: Box<IdentityOptions>,
        /// TLS private key in PEM.
        #[arg(long)]
        key: PathBuf,
    },
    /// Issue a single-use code for ONE owner's device. Keep this output private.
    Pair {
        #[arg(long)]
        read_only: bool,
        #[arg(long,default_value_t=600,value_parser=clap::value_parser!(u64).range(1..=3600))]
        expires_in: u64,
    },
    /// One-use invitation for one member and project. Share the code privately.
    TeamInvite {
        #[arg(long)]
        project: String,
        #[arg(long)]
        member: String,
        #[arg(long, value_enum, default_value_t=MemberKind::Person)]
        kind: MemberKind,
        #[arg(long, value_enum, default_value_t=Role::Reader)]
        role: Role,
        #[arg(long, value_enum, default_value_t=Channel::Device)]
        channel: Channel,
        /// Name of this device or session, not a local path.
        #[arg(long)]
        device: String,
        #[arg(long,default_value_t=600,value_parser=clap::value_parser!(u64).range(1..=3600))]
        expires_in: u64,
    },
    /// List active project memberships without returning credentials.
    TeamMembers,
    /// Revoke a single grant or all credentials for one member in one project.
    TeamRevoke {
        #[arg(long, conflicts_with_all=["project","member"], required_unless_present="member")]
        grant: Option<String>,
        #[arg(long, requires = "member")]
        project: Option<String>,
        #[arg(long, requires = "project")]
        member: Option<String>,
    },
    /// Local operator: inspect verified identities and their server roles.
    Accounts,
    /// Recover admin access for an existing verified account ID, including after restore.
    RecoverAdmin {
        #[arg(long)]
        user: String,
    },
    /// Show the owner's devices. Team members are listed separately.
    Devices,
    /// Revoke a device. Previously downloaded copies are not erased.
    Revoke { device: String },
    /// Write or reuse a verified point on independent storage.
    Backup {
        /// Pre-existing private directory outside the running server's state.
        #[arg(long)]
        to: PathBuf,
    },
    /// Verify a restore point without opening the running server.
    Verify {
        point: PathBuf,
        /// Match a separately retained full manifest SHA-256.
        #[arg(long, value_name = "SHA256")]
        expect: Option<String>,
        /// Show backup format and verified arrival/history coverage.
        #[arg(long)]
        details: bool,
    },
    /// Restore a verified point into a fresh --dir. Devices must pair again.
    Restore {
        point: PathBuf,
        /// Require the separately retained full manifest SHA-256 before restoring.
        #[arg(long, value_name = "SHA256")]
        expect: Option<String>,
    },
    /// Show identity, counts and the last verified backup, if any.
    Status,
}

fn server_root(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(std::path::absolute(dir)?);
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
        .context("Set --dir to an absolute, private server state directory")?;
    ensure!(state.is_absolute(), "Expected an absolute state directory");
    Ok(state.join("trusticanum/server"))
}

pub(super) fn run(args: Args) -> Result<()> {
    if let Action::Verify {
        point,
        expect,
        details,
    } = args.action
    {
        let report = backup::verify_details(&point, expect.as_deref())?;
        return if details {
            print_json(&report)
        } else {
            print_json(&report.point)
        };
    }
    let dir = server_root(args.dir)?;
    if let Action::Restore { point, expect } = args.action {
        let restored = backup::restore_checked(&point, &dir, expect.as_deref())?;
        Journal::open(&dir)?.prepare_server()?;
        return print_json(&restored);
    }
    if let Action::Serve {
        listen,
        cert,
        key,
        backup_to,
        backup_interval,
        web_root,
        web_origin,
        identity,
    } = args.action
    {
        let web = web_root.as_deref().zip(web_origin.as_deref());
        let accounts = identity.config(web_origin.as_deref(), backup_to.clone())?;
        ensure!(
            web_origin.is_none() || web.is_some() || accounts.is_some(),
            "--web-origin requires --web-root or --oidc-issuer"
        );
        return https::serve_with_accounts(&dir, listen, &cert, &key, web, accounts, |journal| {
            backup_to
                .map(|destination| {
                    backup::Scheduler::start(
                        journal,
                        destination,
                        Duration::from_secs(backup_interval.unwrap_or(3600)),
                    )
                })
                .transpose()
        });
    }
    let mut server = match &args.action {
        Action::Init {
            workspace,
            redact_env,
        } => {
            ensure!(
                !dir.join("journal.sqlite").try_exists()?,
                "Server directory already initialized. Use 'server status' to inspect it."
            );
            Journal::init(&dir, workspace, redact_env.clone())?
        }
        Action::TeamMembers | Action::Devices | Action::Accounts | Action::Status => {
            Journal::open_read_only(&dir)?
        }
        _ => Journal::open(&dir)?,
    };
    if let Action::Adopt { ref workspace } = args.action {
        ensure!(
            server.workspace_id() == workspace,
            "The receiver workspace does not match"
        );
    }
    if matches!(args.action, Action::Init { .. } | Action::Adopt { .. }) {
        server.prepare_server()?;
    } else {
        server.require_server()?;
    }
    match args.action {
        Action::Accounts => print_json(&server.accounts()?),
        Action::RecoverAdmin { user } => {
            server.recover_admin(&user)?;
            print_json(&serde_json::json!({"admin":user,"sign_in_required":true}))
        }
        Action::Backup { to } => print_json(&server.backup(&to)?),
        Action::Pair {
            read_only,
            expires_in,
        } => print_json(&server.pairing_code(read_only, expires_in)?),
        Action::TeamInvite {
            project,
            member,
            kind,
            role,
            channel,
            device,
            expires_in,
        } => print_json(
            &server.team_invite(&project, &member, kind, role, channel, &device, expires_in)?,
        ),
        Action::TeamMembers => print_json(&server.team_members()?),
        Action::TeamRevoke {
            grant,
            project,
            member,
        } => {
            let count = if let Some(id) = grant {
                server.team_revoke(&id)?
            } else {
                server.team_revoke_member(
                    &project.context("Supply --project")?,
                    &member.context("Supply --member")?,
                )?
            };
            print_json(&json!({"revoked":count}))
        }
        Action::Devices => print_json(&server.devices()?),
        Action::Revoke { device } => {
            server.revoke(&device)?;
            print_json(&json!({"revoked":device}))
        }
        Action::Init { .. } | Action::Adopt { .. } | Action::Status => {
            let st = server.status()?;
            let report = server.server_protection()?;
            let covered = report.backup.as_ref();
            let team = server.team_backup_coverage()?;
            print_json(&json!({
                "workspace_id": report.workspace_id,
                "server_id": report.server_id,
                "events": report.events,
                "library_sequence": report.library_sequence,
                "unprotected_events": report.events - covered.map_or(0, |p| p.through_sequence),
                "unprotected_snapshots": report.library_sequence - covered.map_or(0, |p| p.library_sequence),
                "devices": server.devices()?.len(),
                "team_versions":team.team_versions,
                "protected_team_versions":team.protected_team_versions,
                "personal_versions":team.personal_versions,
                "protected_personal_versions":team.protected_personal_versions,
                "paused": st.paused,
                "https_enabled": server.require_https_server().is_ok(),
                "backup": report.backup,
                "last_verified_backup": server.last_verified_backup()?,
                "backup_problem": report.backup_problem,
            }))
        }
        Action::Serve { .. } | Action::Restore { .. } | Action::Verify { .. } => unreachable!(),
    }
}
