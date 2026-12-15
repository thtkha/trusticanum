import { matchesTeamReply, sameGrant, TeamAccessError, TeamRejectedError, validGrant, validOffer } from "./team-client";
import type { Channel, Grant, Offer, TeamAction, TeamClient, TeamReply } from "./team-client";

export type ProjectRole = "reader" | "editor" | "manager";
type DataRole = Exclude<ProjectRole, "manager">;
export interface Person {
  id: string;
  name: string;
  admin: boolean;
  disabled: boolean;
  admitted?: boolean;
  groups: string[];
  more_groups?: number;
  last_login_ms: number;
}

export interface Device {
  grant: Grant;
  state: "pending" | "active";
  expires_at_ms: number | null;
  last_seen_ms: number | null;
  issued_by: string | null;
}

export interface ProjectAccess {
  direct: { user_id: string; role: ProjectRole }[];
  groups: { group: string; role: DataRole }[];
  effective: { user_id: string; role: ProjectRole; sources: string[] }[];
  devices: Device[];
}

export interface AccountProject {
  id: string;
  name: string;
  role: ProjectRole | null;
  grant: Grant | null;
  sources: string[];
  access: ProjectAccess | null;
  device_count?: number | null;
}

export interface AuditEvent { at_ms: number; actor: string; action: string; target: string }

export interface CoveredPrefix { total: number; covered: number | null }

export interface BackupCoverage {
  owner_events: CoveredPrefix;
  library_snapshots: CoveredPrefix;
  notebook_versions: CoveredPrefix;
  audit_entries: CoveredPrefix;
}

export interface Administration {
  issuer: string;
  groups_claim: string | null;
  database_bytes: number;
  backup: { configured: boolean; last_run_ms: number | null; status: string;
    point_id?: string | null; verified_at_ms?: number | null; verifiable?: boolean; coverage?: BackupCoverage };
  audit: AuditEvent[];
  owners: { device_id: string; write: boolean }[];
  sessions: { id: string; user_id: string; created_ms: number; last_seen_ms: number; current: boolean }[];
}

export interface Dashboard {
  session_id: string;
  version: number;
  workspace_id: string;
  server_id: string;
  me: Person;
  personal: Grant;
  projects: AccountProject[];
  people: Person[];
  devices: Device[];
  admin: Administration | null;
  groups_enabled: boolean;
}

export interface SessionInfo {
  enabled: boolean;
  login_label: string;
  session: Dashboard | null;
}

export type ControlOperation =
  | { command: "create_project"; project: string; name: string; manager: string }
  | { command: "appoint_manager"; project: string; user_id: string }
  | { command: "set_user"; user_id: string; admin: boolean; disabled: boolean }
  | { command: "set_member"; project: string; user_id: string; role: ProjectRole | null }
  | { command: "set_group"; project: string; group: string; role: DataRole | null }
  | { command: "invite"; project: string; member: string; kind: "person" | "agent"; role: DataRole;
      channel: Channel; device: string; lifetime_secs: number }
  | { command: "connect"; project: string; device: string; role: DataRole }
  | { command: "revoke"; project: string; grant_id: string }
  | { command: "revoke_owner"; device_id: string }
  | { command: "revoke_session"; id: string }
  | { command: "backup" }
  | { command: "verify_backup"; point_id: string };

export interface Invitation { offer: Offer; code: string }
interface ControlReply {
  session: Dashboard;
  invitation?: Invitation;
}

export class AccountDenied extends TeamAccessError {
  constructor() {
    super();
    this.name = "AccountDenied";
    this.message = "This account no longer has access here. Check your sign-in and project role.";
  }
}

export class AccountChanged extends Error {
  constructor() {
    super("Access settings changed. Review the refreshed settings before trying again.");
    this.name = "AccountChanged";
  }
}

const rejected: Record<string, string> = {
  invalid_input: "Check the names and required fields before retrying.",
  last_manager: "This would leave the project without a manager. Appoint another active manager first.",
  not_found: "That account, project, or credential is no longer available.",
  already_exists: "This identifier is already in use.",
  backup_unavailable: "The operator has not configured a backup destination.",
  verification_unavailable: "Verification could not finish. Ask the operator to check the server’s temporary storage. The previous receipt was not invalidated.",
  backup_failed: "The server could not complete or verify the backup. Refresh the storage status before retrying.",
  limit_reached: "The workspace reached a limit. Contact your administrator.",
  manager_required: "This operation requires a project manager.",
  invalid_role: "This role cannot be assigned here.",
};

const unavailable = "Could not verify the workspace response. Try again.";
const id = /^[a-zA-Z0-9._:-]{1,128}$/;
const uuid = /^[0-9a-f]{32}$/;
const receiptId = (value: unknown) => typeof value === "string" && /^[0-9a-f]{64}$/.test(value);
export const projectIdentifier = (value: string) => id.test(value) && !value.toLowerCase().startsWith("private:");
const timestamp = (n: unknown) => typeof n === "number" && Number.isSafeInteger(n) && n >= 0 && n <= 8_640_000_000_000_000;
const count = (n: unknown) => typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
const text = (value: unknown) => typeof value === "string" && value.length > 0;
const strings = (value: unknown) => Array.isArray(value) && value.every(text);
const role = (value: unknown): value is ProjectRole => value === "reader" || value === "editor" || value === "manager";
const dataRole = (value: unknown): value is DataRole => value === "reader" || value === "editor";
const person = (p: Person) => Boolean(p && text(p.id) && uuid.test(p.id) && text(p.name) &&
  typeof p.admin === "boolean" && typeof p.disabled === "boolean" &&
  (p.admitted === undefined || typeof p.admitted === "boolean") &&
  (p.more_groups === undefined || count(p.more_groups)) && strings(p.groups) && timestamp(p.last_login_ms));
export const eligiblePerson = (p: Person) => !p.disabled && p.admitted !== false;
export const canInspect = (dashboard: Dashboard, p: AccountProject) => dashboard.admin !== null || p.role === "manager";
const optionalDate = (n: number | null) => n === null || timestamp(n);
const auditEvent = (e: AuditEvent) => Boolean(e && timestamp(e.at_ms) &&
  text(e.actor) && text(e.action) && typeof e.target === "string");
const device = (d: Device) => Boolean(d && validGrant(d.grant) &&
  (d.state === "active" || d.state === "pending") && optionalDate(d.expires_at_ms) &&
  optionalDate(d.last_seen_ms) && (d.issued_by === null || text(d.issued_by)));
const projectAccess = (a: ProjectAccess) => Boolean(a &&
  Array.isArray(a.direct) && a.direct.every(r => r && text(r.user_id) && role(r.role)) &&
  Array.isArray(a.groups) && a.groups.every(g => g && text(g.group) && dataRole(g.role)) &&
  Array.isArray(a.effective) && a.effective.every(r => r && text(r.user_id) && role(r.role) && strings(r.sources)) &&
  Array.isArray(a.devices) && a.devices.every(device));
const coveredPrefix = (prefix: CoveredPrefix, hasPoint: boolean) => Boolean(prefix &&
  Number.isSafeInteger(prefix.total) && prefix.total >= 0 &&
  (prefix.covered === null || (hasPoint && Number.isSafeInteger(prefix.covered) &&
    prefix.covered >= 0 && prefix.covered <= prefix.total)));
const backupCoverage = (coverage: BackupCoverage, hasPoint: boolean) => Boolean(coverage &&
  coveredPrefix(coverage.owner_events, hasPoint) &&
  coveredPrefix(coverage.library_snapshots, hasPoint) &&
  coveredPrefix(coverage.notebook_versions, hasPoint) &&
  coveredPrefix(coverage.audit_entries, hasPoint));
const adminData = (a: Administration) => Boolean(a &&
  text(a.issuer) && (a.groups_claim === null || text(a.groups_claim)) &&
  Number.isSafeInteger(a.database_bytes) && a.database_bytes >= 0 && a.backup &&
  typeof a.backup.configured === "boolean" && optionalDate(a.backup.last_run_ms) && text(a.backup.status) &&
  (a.backup.point_id == null || receiptId(a.backup.point_id)) &&
  (a.backup.verified_at_ms === undefined || optionalDate(a.backup.verified_at_ms)) &&
  (a.backup.verifiable === undefined || typeof a.backup.verifiable === "boolean") &&
  (!a.backup.verifiable || (a.backup.configured && receiptId(a.backup.point_id))) &&
  (a.backup.coverage === undefined || backupCoverage(a.backup.coverage, receiptId(a.backup.point_id))) &&
  Array.isArray(a.audit) && a.audit.every(auditEvent) &&
  Array.isArray(a.owners) && a.owners.every(o => o && text(o.device_id) && typeof o.write === "boolean") &&
  Array.isArray(a.sessions) && a.sessions.every(s => s && text(s.id) && text(s.user_id) &&
    timestamp(s.created_ms) && timestamp(s.last_seen_ms) && typeof s.current === "boolean"));

function dashboard(data: Dashboard, project?: string): Dashboard {
  if (!data || !text(data.session_id) || !text(data.workspace_id) || !id.test(data.workspace_id) ||
      !text(data.server_id) || !uuid.test(data.server_id) || !Number.isSafeInteger(data.version) || data.version < 0 ||
      !person(data.me) || !eligiblePerson(data.me) || !Array.isArray(data.projects) || !Array.isArray(data.people) ||
      !data.people.every(person) || typeof data.groups_enabled !== "boolean" ||
      (data.admin !== null && (!data.me.admin || !adminData(data.admin)))) throw new Error(unavailable);
  const browserGrant = (g: Grant) => validGrant(g, "browser") && g.kind === "person" &&
    g.server_id === data.server_id && g.workspace_id === data.workspace_id;
  if (!browserGrant(data.personal) || data.personal.role !== "editor") throw new Error(unavailable);
  const ids = new Set([data.personal.project_id]);
  for (const p of data.projects) {
    if (!p || !text(p.id) || !id.test(p.id) || !text(p.name) || ids.has(p.id) || !strings(p.sources) ||
        (p.role === null ? p.grant !== null :
          !role(p.role) || !p.grant || !browserGrant(p.grant) || p.grant.project_id !== p.id ||
            p.grant.role !== (p.role === "reader" ? "reader" : "editor")) ||
        (p.device_count != null && (!count(p.device_count) || !canInspect(data, p))) ||
        (p.access !== null && (p.id !== project || !canInspect(data, p) || !projectAccess(p.access) || p.access.devices.some(d =>
          d.grant.server_id !== data.server_id || d.grant.workspace_id !== data.workspace_id || d.grant.project_id !== p.id)))) {
      throw new Error(unavailable);
    }
    ids.add(p.id);
  }
  const devices = data.devices === undefined ? [] : data.devices;
  if (!Array.isArray(devices) || !devices.every(d => device(d) && d.grant.kind === "person" &&
      d.grant.channel === "device" && d.grant.server_id === data.server_id && d.grant.workspace_id === data.workspace_id &&
      d.grant.project_id !== data.personal.project_id)) throw new Error(unavailable);
  return { ...data, devices };
}

async function post(path: string, payload: unknown, signal?: AbortSignal): Promise<Response> {
  return fetch("/v3/" + path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
    credentials: "same-origin",
    mode: "same-origin",
    redirect: "error",
    cache: "no-store",
    signal,
  });
}

export async function checkAccount({ signal, allowLegacy = false, project }: {
  signal?: AbortSignal; allowLegacy?: boolean; project?: string;
} = {}): Promise<SessionInfo> {
  const response = await post("session", project ? { project } : {}, signal);
  // RC3 and earlier deny unknown POST routes. Never silently fall back for
  // transport, TLS, or malformed-response errors, or once an account server
  // has been identified in this tab.
  if (allowLegacy && !project && (response.status === 403 || response.status === 404)) {
    return { enabled: false, login_label: "", session: null };
  }
  if (!response.ok) throw new Error(unavailable);
  const status = await response.json() as SessionInfo;
  if (!status || typeof status.enabled !== "boolean" || typeof status.login_label !== "string" ||
      (!status.enabled && status.session !== null) || (status.enabled && !status.login_label.trim())) throw new Error(unavailable);
  return { ...status, session: status.session === null ? null : dashboard(status.session, project) };
}

export async function accountLogin(): Promise<string> {
  const response = await post("oidc/start", {});
  if (!response.ok) throw new Error("Could not start sign-in. Contact the operator if this continues.");
  const result = await response.json() as { url?: string };
  let url: URL | undefined;
  try { if (typeof result?.url === "string") url = new URL(result.url); } catch { /* Fail closed. */ }
  if (!url || url.protocol !== "https:" || url.username || url.password || url.hash) {
    throw new Error("The workspace did not return a valid sign-in address.");
  }
  return url.href;
}

export async function accountLogout(sessionId: string): Promise<void> {
  const response = await post("logout", { session_id: sessionId });
  if (response.status === 401 || response.status === 403) throw new AccountDenied();
  if (!response.ok || (await response.json() as { ok?: boolean }).ok !== true) throw new Error(unavailable);
}

export async function controlAccount(session: Dashboard, operation: ControlOperation, project?: string): Promise<ControlReply> {
  const response = await post("account", { session_id: session.session_id, version: session.version, operation, ...(project ? { project } : {}) });
  if (response.status === 401 || response.status === 403) throw new AccountDenied();
  if (response.status === 409) throw new AccountChanged();
  if (response.status === 422) {
    const body = await response.json().catch(() => undefined) as { error?: unknown } | undefined;
    const code = body?.error;
    throw new Error(typeof code === "string" && Object.hasOwn(rejected, code) ?
      rejected[code] : "The workspace rejected this operation. Review the inputs and permissions.");
  }
  if (!response.ok) throw new Error("The workspace did not confirm the change. Review the current settings before retrying.");
  const result = await response.json() as ControlReply;
  const fresh = dashboard(result?.session, project);
  if (fresh.session_id !== session.session_id || fresh.server_id !== session.server_id || fresh.me.id !== session.me.id ||
      fresh.version < session.version) throw new Error(unavailable);
  if (operation.command === "invite" || operation.command === "connect") {
    const i = result.invitation;
    const channel = operation.command === "invite" ? operation.channel : "device";
    const kind = operation.command === "invite" ? operation.kind : "person";
    if (!i || !text(i.code) || !/^[0-9a-f]{48}$/.test(i.code) || !validOffer(i.offer, channel) ||
        i.offer.grant.project_id !== operation.project || i.offer.grant.server_id !== fresh.server_id ||
        i.offer.grant.workspace_id !== fresh.workspace_id || i.offer.grant.role !== operation.role ||
        i.offer.grant.kind !== kind || i.offer.grant.device !== operation.device ||
        (operation.command === "invite" && i.offer.grant.member !== operation.member)) {
      throw new Error("The invitation could not be verified. Check the credential list before issuing another code.");
    }
  } else if (result.invitation !== undefined && result.invitation !== null) throw new Error(unavailable);
  return { session: fresh, ...(result.invitation ? { invitation: result.invitation } : {}) };
}

export interface AuditPage { events: AuditEvent[]; next_before: number | null }

export async function accountAudit(sessionId: string, before: number | null, recoveryOnly: boolean, signal?: AbortSignal): Promise<AuditPage> {
  const response = await post("audit", { session_id: sessionId, before, recovery_only: recoveryOnly }, signal);
  if (response.status === 401 || response.status === 403) throw new AccountDenied();
  if (!response.ok) throw new Error("Could not load the audit log. Try again.");
  const page = await response.json() as AuditPage;
  if (!page || !Array.isArray(page.events) || page.events.length > 100 || !page.events.every(auditEvent) ||
      (page.next_before !== null && (!count(page.next_before) || page.events.length === 0 ||
        (before !== null && page.next_before >= before)))) throw new Error(unavailable);
  return page;
}

export async function notebookRequest(sessionId: string, grant: Grant, action: TeamAction): Promise<TeamReply> {
  const response = await post("request", { session_id: sessionId, grant, action });
  if (response.status === 401 || response.status === 403) throw new AccountDenied();
  if (response.status === 422) throw new TeamRejectedError();
  if (!response.ok) throw new Error(unavailable);
  const reply = await response.json() as TeamReply;
  if (!matchesTeamReply(reply, grant, action)) throw new Error(unavailable);
  return reply;
}

export function boundNotebook(sessionId: string, grant: Grant): TeamClient {
  const invitation = () => Promise.reject(new Error("Invitations are separate from account access."));
  return {
    channel: "browser",
    async session() { throw new Error("Check account access through the workspace."); },
    preview: invitation,
    claim: invitation,
    request: (selected, action) => sameGrant(grant, selected) ? notebookRequest(sessionId, grant, action) :
      Promise.reject(new AccountDenied()),
    logout: async () => { throw new Error("Use the account menu to sign out."); },
  };
}
