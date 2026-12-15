# Accounts, personal workspaces and administration

**Trusticanum 1.0.0-rc.5 (release candidate).** Your administrator gives you one HTTPS address. Open it in your browser and choose **Continue with** your configured identity provider. You do not need a repository, terminal, desktop client or fresh invitation for each session. If the site shows only an invitation form, ask whether that server has [accounts enabled](#enable-accounts). A [one-time invitation](shared-projects.md) is a different way to access a single project.

[Illustrated quickstart (PDF)](trusticanum-workspace-quickstart.pdf) · [Desktop workflows](desktop-workflows.md)

## First day on a team

The browser navigation separates **My workspace** and **My devices** from **Shared projects**. The **Administration** destination appears only when your server role and configuration allow it. On a narrow screen, select the current destination at the top to open navigation. **Workspace help** explains the differences.

1. **Start in My workspace.** Your first permitted sign-in creates your private notebook. Add a decision or iteration, then search it or open a previous revision. To share local evidence with a project, review it on the source device in the desktop app or CLI; a browser cannot read your local History. Sign out and come back: the notebook belongs to your account, not to that browser. Signing in does not opt you into capture or upload anything from your machine.
2. **Join a project.** If the project is missing, use **Copy account ID** and give that ID to its manager. Two people may have the same name. The manager opens the project → **Manage access → Assign a direct role → Save membership**. Check the ID and the effective role. A group can also grant access.
3. **Share something deliberately.** Open a private record → **Review & share a copy**. Pick a project you can edit, remove sensitive material, confirm the text and choose **Share this copy**. A decision starts as *proposed* there. Only the displayed fields travel, not the original's revisions, links or future changes. Keep the receipt and check the new entry from the shared project. Later changes on either side are independent.
4. **Continue on desktop.** In **Shared → Sign in on the web**, confirm that same HTTPS origin. In the browser select **My devices** or the project's **Connect my device** shortcut. Under **Connect my device**, choose the project and least access needed, enter a label, and select **Get device code**. Choose **Show code** on the receipt. Back in desktop **Shared → Connect a project**, check the same workspace address, enter the code, and choose **Review connection** before joining. The CLI equivalent is `trusticanum team join https://knowledge.example.org` with a separate hidden prompt. Do not put codes in commands, tickets or captured sessions. [Desktop walkthrough](desktop-workflows.md).
5. **Leave safely.** Signing out ends the Trusticanum browser session, not the identity provider's login, your memberships, other enrolled clients or copies people already received. On a shared machine, sign out of the provider too and close the browser profile. Save drafts before signing out. Browser sessions expire after 30 minutes idle or eight hours total. Sign in again, not with another invitation.

**Three different stores:** the account's private notebook lives on the server. A local library and History hold documents or captured activity on the source device. The [owner receiver](workspace-recovery.md) can retain an owner's synchronized activity and reviewed library snapshots. Owner pairing spans that owner's data; **never pair a coworker as an owner**. Neither SSO nor becoming an administrator takes over that data. “Private” is application-level isolation, not end-to-end encryption against the operator, host or backup custodian. The personal notebook and administration use the web interface; the desktop opens the browser and connects to one shared project per local profile.

## Who can do what?

| Scope | Role | What it permits |
| --- | --- | --- |
| Server | Member | Own a personal notebook. No automatic access to any shared records. |
| Server | Administrator | Manage accounts, inspect role assignments and credentials, create projects, appoint the first or a replacement manager when none is active, revoke access, review protection and audit activity. **Not** a content role. |
| Project | Reader | Open, search and follow versions in this project. |
| Project | Editor | Reader rights plus contributing and revising records. |
| Project | Manager | Editor rights plus assigning other members, mapping groups and issuing or revoking scoped credentials. |

Server administrators need a separate project role to read a project. A person can manage one project and only read another. A manager can look up accounts to assign people; this does not expose their other project memberships, provider groups or browser sessions. Direct and group grants **add** rights: the highest role wins. Removing a direct editor grant may still leave group-based reader access. Only a direct grant can confer manager access. No provider claim makes someone a service administrator.

### Manage a team without the server shell

- **Administration → People**: confirm the issuer and identity, grant or withdraw administrator status for another account, suspend or re-enable someone. People appear after their first permitted login. Check IDs rather than relying on a display name. You cannot edit your own server role. Keep a second verified administrator.
- **Administration → Projects → New shared project**: enter a stable ID and display name, choose the initial manager and create the project. This is a shared notebook, not a path on the server. Reuse an existing local project ID if contributors will share evidence from that project. **Inspect project access** shows the effective grants. Older invitation-only projects can be assigned a manager without automatically joining the administrator.
- **Manage access** in the project: save a direct role or map an exact provider group to Reader or Editor. Appoint a successor before removing the last manager. For a guest or [named agent](shared-projects.md#4-let-a-named-agent-participate), issue an invitation, not your personal credential. Choose the channel explicitly. One-time invitations are separate from persistent membership. A device code is not a browser invitation.
- **Administration → Credentials**: review and end browser sessions, revoke owner devices, or open a project's access page to review and revoke its scoped grants. Ending a browser session does not disable that user. A manager losing their role retires the independent project credentials they issued. A linked personal device is checked against its user's current role on every operation. Use **My devices** to revoke your own lost device.
- **Storage & backup**: compare the latest verified point against current owner events, library snapshots, notebook versions and access audit entries. The counts are aggregate, not a way to inspect someone's notes. A verification itself creates an audit entry after that point. With a destination already enrolled by the operator, choose **Run backup now** and **Verify restore point**. If the response is interrupted, refresh and check the receipt before retrying. This cannot download the backup, select a server path or overwrite a live server.
- **Audit log**: page through access changes and review prior roles after a restore. A human account ID identifies the action, `service` records credential transitions (including CLI grants and redemptions) and `operator` denotes system or recovery actions. These records are not a tamper-proof external compliance log. Export and retain verified restore points separately.

**Offboarding:** suspend the account in Trusticanum as well as disabling it at the provider. Suspension ends its sessions and account-issued credentials; direct role assignments can resume on re-enable, so remove unwanted assignments too. Review group rules, guest, legacy, owner and agent credentials separately. Revocation controls future requests, not downloaded copies. Group claims refresh on successful authentication, not by a live directory feed. An IdP suspension alone may never send the server a new claim.

Device enrollments and manager-issued credentials are bounded by 30 days. If admission requires a group, that limit is shortened to eight hours from the issuer's last verified sign-in; a device relying on a mapped group has the same shorter limit. Browser idle and absolute limits still apply. Legacy operator-issued device grants are separate and do not acquire a new expiry automatically. Revoke those explicitly.

## Enable accounts

This part is for the host operator. Use **one organization, one dedicated HTTPS origin and one trusted OpenID Connect issuer** per server. No accounts are required to run the [local app](desktop-workflows.md), the [headless receiver](workspace-recovery.md#run-the-server) or invite-only sharing. Do not turn on account mode first on the only copy of a working server. Read [Upgrade and recovery](#upgrade-and-recovery) first.

1. Register a web application with your provider. Use the exact redirect URI `https://knowledge.example.org/v3/oidc/callback`. Use an issuer URL from discovery, not the discovery document URL, login page or token endpoint. The server and user's browser must reach the provider. The hostname and port in `--web-origin` must match the browser, with no path.
2. Configure authorization code flow with S256 PKCE, a signed ID token, HTTPS discovery, token exchange and JWKS. The server checks the issuer, audience, signature, nonce, time bounds and browser transaction. It keys identity by [issuer and subject](https://openid.net/specs/openid-connect-core-1_0.html#ClaimStability), never email. It does not import provider passwords, request offline access or require a provider-specific plugin. This is a compatibility profile, not a guarantee about every vendor or tenant configuration.
3. Prefer a confidential client. Put only its secret in a regular, single-link file readable by the service account (mode `0400` or `0600`). Do not use a command-line secret. The default is HTTP Basic. Use `--oidc-secret-post` only when required; omit the secret file for a deliberately registered public client. `--oidc-ca` sets an optional private PEM CA bundle for provider traffic, not the public certificate for this server.
4. Choose **admission**. Prefer `--oidc-allowed-group trusticanum-users --oidc-groups-claim groups`. The signed **ID token** must contain the configured top-level array of exact group strings, including any prefix or leading slash. Request extra scopes with repeated `--oidc-scope` as needed. Group claims from UserInfo alone are not used. Alternatively `--oidc-allow-signup` admits everyone the issuer permits for that client. Without either, only existing users or the one explicit bootstrap subject can enter. The admission group also applies to administrators.
5. For initial setup, use the exact `sub` the provider issues **to this client** with `--oidc-bootstrap-subject`. The first random login never becomes administrator. If the provider uses pairwise IDs that are not known in advance, admit only a controlled group, let the intended person sign in, compare their account ID and verified subject in `trusticanum server accounts`, and run `trusticanum server recover-admin --user ACCOUNT_ID` locally. Treat the directory output as private. Remove the bootstrap setting once provisioned. Enable `--oidc-admin-api` explicitly for service administration. Project managers do not need this privilege.

### Linux binary

Use the [dedicated server directory](workspace-recovery.md#run-the-server) and unpack `web/site` from the same release. The example uses an existing server, a certificate for the public origin and a TLS-terminating reverse proxy on the same host. Replace the sample values. Run `server init` **only for a new server**.

```sh
export TRUSTICANUM_SERVER=/srv/trusticanum/engineering
trusticanum server serve --listen 127.0.0.1:8443 \
  --cert /etc/trusticanum/fullchain.pem --key /etc/trusticanum/key.pem \
  --web-origin https://knowledge.example.org --web-root /opt/trusticanum/web/site \
  --oidc-issuer https://login.example.org/realms/staff \
  --oidc-client-id trusticanum --oidc-secret-file /etc/trusticanum/client.secret \
  --oidc-name 'Company SSO' --oidc-groups-claim groups \
  --oidc-allowed-group trusticanum-users --oidc-admin-api \
  --oidc-bootstrap-subject 'exact-sub-for-this-client'
```

Omit only `--web-root` for the account API without hosted UI. That deployment still needs an approved same-origin browser client to start the sign-in flow. The packaged web UI is optional, not part of the CLI or agent protocol. Without OIDC, keep the existing [invitation-only server](shared-projects.md) or plain owner API.

**Proxy requirements:** use a dedicated hostname, not another app on a different port of the same host; [cookies are not port-isolated](https://www.rfc-editor.org/rfc/rfc6265#section-8.5). Verify the backend TLS certificate, preserve the public `Host` (including a non-default port), `Origin`, secure cookies, method, content type and body length, and forward via HTTP/1.1. Do not cache, rewrite origins, log cookies or authorization headers, or log callback query strings. Do not embed the workspace in another site. Restrict network reachability, apply request limits at the edge, and use your provider's MFA policy. Keep clocks synchronized. If discovery is unavailable, new logins fail closed; an IdP outage need not stop owner sync or already-authorized work. A burst of sign-ins through one proxy can be throttled; wait and retry.

### Docker Compose

Start with the engine and `dc` Bash arrays from [Docker setup](docker-headless.md). Use a new Compose project for rehearsal. Set absolute paths; the mounted directories must already exist and be readable by the service UID (65532 by default). Keep `client.secret` and, if necessary, `issuer-ca.pem` in a dedicated directory outside the checkout. The bind is read-only. For a public client set `TRUSTICANUM_OIDC_PUBLIC_CLIENT=true` and mount an empty private directory or just the CA.

```bash
export TRUSTICANUM_WEB_DIR=/opt/trusticanum/web/site
export TRUSTICANUM_WEB_ORIGIN=https://knowledge.example.org
export TRUSTICANUM_IDENTITY_DIR=/etc/trusticanum/identity
export TRUSTICANUM_OIDC_ISSUER=https://login.example.org/realms/staff
export TRUSTICANUM_OIDC_CLIENT_ID=trusticanum
export TRUSTICANUM_OIDC_NAME='Company SSO'
export TRUSTICANUM_OIDC_GROUPS_CLAIM=groups
export TRUSTICANUM_OIDC_ALLOWED_GROUP=trusticanum-users
export TRUSTICANUM_OIDC_BOOTSTRAP_SUBJECT='exact-sub-for-this-client'
export TRUSTICANUM_OIDC_ADMIN_API=true
dc+=(-f "$PWD/deploy/docker/compose.oidc.yaml" -f "$PWD/deploy/docker/compose.web.yaml")
"${dc[@]}" config --quiet
"${dc[@]}" up -d --no-build --pull never
```

Keep the same files and non-secret settings for subsequent Compose operations. Use `TRUSTICANUM_OIDC_SCOPES` for space-separated extra scopes and `TRUSTICANUM_OIDC_SECRET_POST=true` for POST authentication. The server port is still host-loopback only. The generated backend certificate covers loopback; configure the proxy to verify it with this deployment's CA. A fresh CA does not establish public trust. The browser and provider use the public origin, not the container name. Remove only the web overlay if hosting a separate same-origin client.

### Backups and operator recovery

Enroll a pre-existing, independent private destination with `trusticanum server backup --to /srv/trusticanum-backup`, then include `--backup-to /srv/trusticanum-backup --backup-interval 3600` on **serve**. The browser never supplies a filesystem path. With Compose, start the service once as above and confirm it is healthy **before** enrolling a destination. The initial start creates the server state; a one-off backup command does not. Use a bind mount consistently:

```bash
export TRUSTICANUM_BACKUP_DIR=/mnt/independent/trusticanum
dc+=(-f "$PWD/deploy/docker/compose.backup.yaml")
"${dc[@]}" run --rm --no-deps server server backup --to /srv/trusticanum-backup
"${dc[@]}" up -d --no-build --pull never
```

The mount must be writable and private to the service account (mode `0700`). Retain the identity marker, independent receipt hash and an off-site copy. Verification reconstructs the notebook ledger in a private temporary SQLite database. Size writable disk for that database, indexes and full restore points. The image defaults `TMPDIR` to the service's disk-backed data directory rather than the small `/tmp` memory mount. For storage isolation mount a separate private filesystem and set `TMPDIR` there. A scratch failure does not invalidate a previously verified receipt; it is **not** a new verification.

### Upgrade and recovery

- Before enabling accounts, stop old listeners, retain their configuration and binary, and verify a pre-upgrade point against a separately recorded SHA-256. Test on a separate server copy, never two writable receivers for the same deployment. Account mode upgrades the dedicated server state from schema 2 to 3; RC3 refuses it. An account-enabled directory requires its OIDC configuration on subsequent starts and only one HTTPS listener. For rollback, use the older executable with the **pre-upgrade point** in a fresh directory. Reconcile later receipts first.
- Once identities exist the issuer and group-claim key are pinned. A change to the client, origin, admission, requested scopes, provider CA bytes, authentication mode or administration exposure ends old account sessions and account-issued credentials. Rotating only a client secret is not a session-revocation operation. Do not assume a new provider or client will emit the same subjects. There is no automatic account linking by name or email.
- A format-4 point includes personal and shared versions, account identity bindings, prior assignment information and audit records. It excludes live sessions, credentials, codes, client secrets, provider group assertions and TLS keys. Keep provider configuration and recovery authority separately. The [restore procedure](workspace-recovery.md#restore-after-losing-the-server) requires a fresh destination. Inspect `server accounts` on the restored server and verify the intended person before `server recover-admin --user ACCOUNT_ID`. Re-enable people deliberately. In **Administration → Audit log**, use the restore history to review previous assignments, appoint managers and have them rebuild roles and group mappings. Old access does **not** silently resume. Pair or enroll fresh devices and protect the recovered server again.
- Pilot limits per receiver: one issuer, 1,000 accounts, 1,000 managed projects, 20,000 direct and group assignments combined, 16 browser sessions and 16 linked devices per person. This is not a high-availability cluster, a directory synchronization service or a public multi-tenant identity broker. Test the actual issuer, proxy and recovery path before relying on them. [Release checks](release-checks.md).
