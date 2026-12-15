import { invoke } from "@tauri-apps/api/core";

export interface EvidenceProject {
  id: string;
  title: string;
  events: number;
  imported_events: number;
  earliest_event_ms: number | null;
  latest_event_ms: number | null;
  documents: number;
  records: number;
}
export interface Hit {
  key: string;
  project_id: string | null;
  kind: string;
  title: string;
  source: string;
  location: string;
  timestamp_ms: number | null;
  excerpt: string;
  occurrences: number;
  matched_by?: string;
  document_id?: string;
  version_id?: string;
  page?: number;
  line_start?: number;
}
export interface Original extends Hit {
  offset: number;
  next_offset: number | null;
  text: string;
  related: { key: string; relation: string; title: string }[];
}
export interface CitationItem {
  position: number;
  key: string | null;
  status: "opened" | "unavailable_here" | "needs_workspace" | "not_pinned" | "not_a_citation";
  kind: string | null;
  title: string | null;
  more_text: boolean;
}
export interface CitationReport {
  action: "citations";
  project_id: string;
  record_key: string;
  remote: boolean;
  opened: number;
  unavailable: number;
  unchecked: number;
  items: CitationItem[];
}
export interface OriginalProof {
  key: string;
  snapshot_sha256: string;
  created_at_ms: number;
  bytes: number;
}
export interface OriginalVersion {
  version_id: string;
  current: boolean;
  content_sha256: string | null;
  status: "original_preserved" | "original_unavailable" | "reference_only" | "metadata_only";
  proof: OriginalProof | null;
}
export interface OriginalVersions {
  action: "originals";
  project_id: string;
  document_id: string;
  head_sha256: string;
  versions: OriginalVersion[];
  next_offset: number | null;
  checked_snapshots: number;
  next_cursor: string | null;
}
export type Mode = "keyword" | "semantic" | "hybrid";
export type Category = "activity" | "documents" | "records" | "git" | "";
export type TimelineSource = "codex" | "claude" | "commands" | "imports" | "records";
export type TimelineFilters = {
  since_ms: number | null;
  until_ms: number | null;
  source: TimelineSource | null;
  device_id: string | null;
  session_id: string | null;
  query: string | null;
  oldest_first: boolean;
};
export interface TimelineEntry extends Hit {
  project_id: string;
  project_title: string;
  timestamp_ms: number;
  time_basis: "occurred" | "observed" | "recorded";
  device_id?: string | null;
  session_id?: string | null;
  actor?: string | null;
  observed_at_ms?: number | null;
  occurred_on?: string | null;
}
export type TimelinePage = { action: "timeline"; items: TimelineEntry[]; next_cursor: string | null };
export interface ResumeRecord {
  key: string;
  title: string;
  summary: string;
  kind: "decision" | "iteration";
  status: "accepted" | "proposed";
  actor: string;
  created_at: string;
  occurred_on?: string | null;
  capture: "unspecified" | "at_the_time" | "reported_later" | "inferred" | "rationale_unknown";
  rationale: string;
  open_work: string[];
  verification: string[];
  earlier_key: string | null;
  replaces_key: string | null;
  clipped: boolean;
}
interface ResumeOccurrence {
  key: string;
  timestamp_ms: number;
  time_basis: "occurred" | "observed";
}
interface ResumeMessage extends ResumeOccurrence { excerpt: string }
export interface ResumeAttempt extends ResumeOccurrence {
  title: string;
  kind: string;
  source: string;
  outcome: string;
  failed: boolean;
  later: (ResumeOccurrence & { outcome: string }) | null;
}
export interface ResumePage {
  action: "resume";
  project_id: string;
  project_title: string;
  decisions: ResumeRecord[];
  updates: ResumeRecord[];
  attempts: ResumeAttempt[];
  exchange: { source: string; prompt: ResumeMessage; reply: ResumeMessage | null } | null;
  coverage: {
    accepted_decisions: number;
    other_current: number;
    superseded: number;
    versions_checked: number;
    events_checked: number;
    events_available: number;
    activity_limited: boolean;
    skipped_lookups: number;
  };
  offset: number;
  next_cursor: string | null;
}
export interface ReviewRange {
  since_ms: number;
  until_ms: number;
  known_before_ms: number | null;
}
export interface ReviewItem {
  project_id: string;
  key: string;
  kind: "decision" | "iteration" | "failure" | "passed" | "reported" | "interruption" |
    "tool_error" | "prompt" | "reply" | "patch" | "tool" | "command" | "document";
  title: string;
  text: string;
  at_ms: number;
  seen_ms: number | null;
  late_by_order?: boolean;
  source: string;
  actor: string | null;
  status: "accepted" | "proposed" | "superseded" | null;
  active: boolean;
  late: boolean;
  previous_key: string | null;
  replaces_key: string | null;
  links: { key: string; relation: string }[];
  open_work: string[];
  verification: string[];
}
export interface ReviewPage extends ReviewRange {
  action: "review";
  project_id: string | null;
  remote: boolean;
  report_id: string;
  totals: {
    projects: number;
    events: number;
    failures: number;
    passed: number;
    decisions: number;
    changes: number;
    follow_ups: number;
    late: number;
    unknown_arrivals: number;
    compared_publications: boolean;
    documents_compared: number;
    documents_changed: number;
    document_gaps: number;
    skipped_lookups: number;
  };
  items: ReviewItem[];
  offset: number;
  total_items: number;
  next_cursor: string | null;
}
export type EvidenceSet = {
  action: "matches";
  results: Hit[];
  examined: number;
  excluded_lookups?: number;
  fallback_reason: string | null;
  effective_mode: Mode;
  semantic_coverage: number;
} | {
  action: "browse";
  items: Hit[];
  next_offset: number | null;
};
type Catalog = { projects: EvidenceProject[]; next_offset: number | null };
type Cache = { verified: number; recovered: number };

export function evidenceClient(server: string | null) {
  function request<T>(args: object) {
    return invoke<T>("recall_evidence", { server, request: args });
  }
  return {
    projects: (offset: number) => request<Catalog>({ action: "projects", offset }),
    browse: (project: string, category: Category, offset: number) =>
      request<EvidenceSet>({ action: "browse", project, category: category || null, offset }),
    find: (project: string, query: string, category: Category, mode: Mode) =>
      request<EvidenceSet>({ action: "find", project: project || null, query, mode, category: category || null, limit: 20 }),
    timeline: (project: string, filters: TimelineFilters, cursor: string | null, limit = 20) =>
      request<TimelinePage>({ action: "timeline", project: project || null, ...filters, cursor, limit }),
    resume: (project: string, cursor: string | null) =>
      request<ResumePage>({ action: "resume", project, cursor }),
    review: (project: string | null, range: ReviewRange, cursor: string | null) =>
      request<ReviewPage>({ action: "review", project, ...range, cursor }),
    read: (project: string, key: string, offset: number) =>
      request<Original>({ action: "read", project: project || null, key, offset }),
    checkCitations: (project: string, key: string) =>
      request<CitationReport>({ action: "check_citations", project, key }),
    originals: (project: string, document: string, version: string | null, offset: number, cursor: string | null, head?: string) =>
      request<OriginalVersions>({ action: "originals", project, document_id: document, version_id: version, offset, cursor, head_sha256: head }),
    cache: (project: string) => invoke<Cache>("recall_cache_project", { project, server }),
  };
}
