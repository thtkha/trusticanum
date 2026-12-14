export type Channel = "device" | "browser";
export type RecordStatus = "proposed" | "accepted" | "superseded";

export interface Grant {
  workspace_id: string;
  server_id: string;
  project_id: string;
  grant_id: string;
  member: string;
  kind: "person" | "agent";
  role: "reader" | "editor";
  channel: Channel;
  device: string;
}

export interface Offer {
  grant: Grant;
  expires_at_ms: number;
}

export interface Packet {
  project_id: string;
  key: string;
  title: string;
  source: string;
  text: string;
}

export interface EvidencePreview {
  packet: Packet;
  reviewed: string;
}

interface RecordFields {
  title: string;
  summary: string;
  references: string[];
  open_work: string[];
  verification: string[];
}

export type Decision = RecordFields & {
  kind: "decision";
  rationale: string;
  status: RecordStatus;
  supersedes: string | null;
  alternatives: string[];
};

export type Iteration = RecordFields & { kind: "iteration" };
export type TeamRecord = Decision | Iteration;
export type Content = TeamRecord | { kind: "evidence"; packet: Packet };

export interface Entry {
  project_id: string;
  record_id: string;
  key: string;
  created_at_ms: number;
  author: Grant;
  base: string | null;
  conflict: boolean;
  resolves: string | null;
  content: Content;
}

export interface Summary {
  record_id: string;
  key: string;
  title: string;
  kind: Content["kind"];
  member: string;
  created_at_ms: number;
  conflict: boolean;
  unresolved: number;
  status: RecordStatus | null;
}

export type WriteAction = {
  action: "write";
  operation_id: string;
  base: string | null;
  resolves: string | null;
  content: Content;
  reviewed: string | null;
};

export type TeamAction =
  | { action: "status" }
  | { action: "list"; query: string | null; offset: number; snapshot?: string }
  | { action: "read" | "read_with_context"; key: string }
  | { action: "history"; record_id: string; offset: number; snapshot?: string }
  | WriteAction;

export type TeamReply =
  | { action: "status"; grant: Grant }
  | { action: "list" | "history"; grant: Grant; items: Summary[]; next_offset: number | null; snapshot: string }
  | { action: "read"; grant: Grant; entry: Entry }
  | { action: "read_with_context"; grant: Grant; entry: Entry; current: Summary; unresolved: boolean }
  | { action: "written"; grant: Grant; entry: Entry; replayed: boolean };

export interface TeamClient {
  channel: Channel;
  session(): Promise<Grant | null>;
  preview(code: string, origin: string): Promise<Offer>;
  claim(code: string, origin: string, expected: Offer): Promise<Grant>;
  request(grant: Grant, action: TeamAction): Promise<TeamReply>;
  logout(grant: Grant): Promise<void>;
  prepareEvidence?(grant: Grant, key: string): Promise<EvidencePreview>;
  /** Device metadata only. A saved grant is not authority to browse or write. */
  saved?(): Promise<Grant | null>;
  forget?(grant: Grant): Promise<void>;
}

export class TeamAccessError extends Error {
  constructor() {
    super("This session can no longer open the project. Ask the workspace owner for a new invitation.");
    this.name = "TeamAccessError";
  }
}

export class TeamRejectedError extends Error {
  constructor() {
    super("The workspace rejected this operation. Check the content, permissions and record version.");
    this.name = "TeamRejectedError";
  }
}

export const sharedKey = /^shared:[0-9a-f]{64}$/;
export const sourceKey = /^(?:(?:event|section):[0-9a-f]{64}|(?:record|git):[0-9a-f]{32}|original:[0-9a-f]{64}:[0-9a-f]{64}:[0-9a-f]{64})$/;

const id = /^[a-zA-Z0-9._:-]{1,128}$/;
const uuid = /^[0-9a-f]{32}$/;
const date = (n: number) => Number.isSafeInteger(n) && n >= 0 && n <= 8_640_000_000_000_000;

export function teamCode(value: string) {
  return value.trim().replace(/-/g, "").toLowerCase();
}

/** Catch fixture/transport mismatch before rendering a differently scoped reply. */
export function validGrant(g: Grant, channel?: Channel): boolean {
  return Boolean(g && typeof g.workspace_id === "string" && id.test(g.workspace_id) &&
    uuid.test(g.server_id) && typeof g.project_id === "string" && id.test(g.project_id) &&
    uuid.test(g.grant_id) && typeof g.member === "string" && g.member.length > 0 &&
    (g.kind === "person" || g.kind === "agent") && (g.role === "reader" || g.role === "editor") &&
    (g.channel === "device" || g.channel === "browser") && (!channel || g.channel === channel) &&
    typeof g.device === "string" && g.device.length > 0);
}

export function sameGrant(a: Grant, b: Grant): boolean {
  return validGrant(a) && validGrant(b) && a.workspace_id === b.workspace_id && a.server_id === b.server_id &&
    a.project_id === b.project_id && a.grant_id === b.grant_id && a.member === b.member && a.kind === b.kind &&
    a.role === b.role && a.channel === b.channel && a.device === b.device;
}

export function validOffer(o: Offer, channel: Channel) {
  return Boolean(o && validGrant(o.grant, channel) && date(o.expires_at_ms));
}

export function matchesTeamReply(reply: TeamReply, grant: Grant, action: TeamAction): boolean {
  if (!reply || !sameGrant(reply.grant, grant) || reply.action !== (action.action === "write" ? "written" : action.action)) {
    return false;
  }
  if (reply.action === "read" || reply.action === "read_with_context" || reply.action === "written") {
    const e = reply.entry;
    if (reply.action === "read_with_context") {
      const current = reply.current;
      if (!current || !e || current.record_id !== e.record_id || current.kind !== e.content?.kind ||
        !sharedKey.test(current.key) || current.conflict !== false || !date(current.created_at_ms) ||
        (e.conflict && current.key === e.key) || typeof reply.unresolved !== "boolean" ||
        (reply.unresolved && !e.conflict)) return false;
    }
    return Boolean(e && e.project_id === grant.project_id && sharedKey.test(e.key) && uuid.test(e.record_id) &&
      date(e.created_at_ms) && validGrant(e.author) && e.author.project_id === grant.project_id &&
      e.author.workspace_id === grant.workspace_id && e.author.server_id === grant.server_id &&
      ((action.action !== "read" && action.action !== "read_with_context") || action.key === e.key) &&
      (action.action !== "write" || (e.base === action.base && e.resolves === action.resolves &&
        e.author.grant_id === grant.grant_id)));
  }
  if (reply.action === "list" || reply.action === "history") {
    if (action.action !== "list" && action.action !== "history") return false;
    const keys = new Set<string>();
    return typeof reply.snapshot === "string" && /^[0-9a-f]{64}$/.test(reply.snapshot) &&
      (action.offset === 0 || reply.snapshot === action.snapshot) &&
      Array.isArray(reply.items) && reply.items.length <= 20 &&
      (reply.next_offset === null || (reply.items.length > 0 && reply.next_offset === action.offset + reply.items.length)) &&
      reply.items.every(row => {
        if (!sharedKey.test(row.key) || keys.has(row.key) || !uuid.test(row.record_id) ||
          !date(row.created_at_ms) || (action.action === "history" && action.record_id !== row.record_id)) return false;
        keys.add(row.key);
        return true;
      });
  }
  return true;
}

/** Web uses only a server-managed, httpOnly cookie. Never persist an invite or pass one in a URL. */
async function post<T>(action: "session" | "preview" | "claim" | "request" | "logout", payload: unknown, code?: string) {
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  if (code) headers.Authorization = "Invite " + code;
  const response = await fetch("/v2/web/" + action, {
    method: "POST",
    headers,
    body: JSON.stringify(payload),
    credentials: "same-origin",
    mode: "same-origin",
    redirect: "error",
    cache: "no-store",
  });
  if (!response.ok) {
    if (response.status === 401 || response.status === 403) {
      if (action !== "preview" && action !== "claim") throw new TeamAccessError();
      throw new Error("This invitation could not be verified. Check the code, expiry and workspace.");
    }
    if (response.status === 422) throw new TeamRejectedError();
    throw new Error("The shared workspace did not complete that request. Try again.");
  }
  if (response.status === 204) return undefined as T;
  return await response.json() as T;
}

export const browserTeamClient: TeamClient = {
  channel: "browser",
  async session() {
    try {
      return await post<Grant>("session", {});
    } catch (error) {
      if (error instanceof TeamAccessError) return null;
      throw error;
    }
  },
  preview: (code) => post<Offer>("preview", {}, code),
  claim: (code, _origin, expected) => post<Grant>("claim", expected, code),
  request: (grant, action) => post<TeamReply>("request", { grant, action }),
  logout: (grant) => post<void>("logout", grant),
};
