import { invoke } from "@tauri-apps/api/core";
import type { Protection } from "./recovery-client";

export type EventKind = "command" | "prompt" | "reply" | "patch" | "tool" | "interruption";
export type Delivery = "local_only" | "pending" | "confirmed";
export type Coverage = "complete" | "truncated" | "source_bounded" | "unavailable" | "tail_only" | "omitted_non_utf8";
type Maybe<T> = T | null;

export interface TranscriptFork {
  parent_session_id: string;
  inherited_turns: number;
  inherited_events: number;
  last_inherited_evidence: string;
}

export interface JournalStatus {
  workspace_id: string;
  workspace_pending: boolean;
  device_id: string;
  server_id: Maybe<string>;
  protection?: Maybe<Protection>;
  paused: boolean;
  events: number;
  latest_event_id: Maybe<string>;
  projects: string[];
  project_activity: Record<string, number>;
  delivery: "local_only" | "connected";
  remote_host: Maybe<string>;
  receive_only?: boolean;
  browse_only?: boolean;
  pending: number;
  confirmed: number;
  last_confirmed_event_id: Maybe<string>;
  last_synced_at_ms: Maybe<number>;
  last_error: Maybe<string>;
  capture_gaps: number;
  codex_enabled: boolean;
  claude_enabled?: boolean;
  claude?: JournalStatus["integration"];
  integration: {
    detected: boolean;
    installed: boolean;
    last_event_ms: Maybe<number>;
    problem: Maybe<string>;
  };
  can_install: boolean;
  auto_sync: boolean;
  sync_running: boolean;
  routes: Array<{ path: string; project_id: Maybe<string> }>;
}

export interface Pairing {
  origin: string;
  workspace_id: string;
  server_id: string;
  device_id: string;
  read_only: boolean;
  expires_at_ms: number;
  ca_sha256: Maybe<string>;
}

export interface ExclusionReview {
  device_id: string;
  path: string;
  project_folder: string;
  project_id: string;
}

export type ExclusionAction =
  | { action: "exclude_folder"; review: ExclusionReview }
  | { action: "remove_exclusion"; path: string; deviceId: string };

export interface SavedArchive {
  path: string;
  workspace_id: string;
  project_id: Maybe<string>;
  events: number;
  sha256: string;
}

export interface ArchiveReview extends SavedArchive {
  selection: number;
  target_workspace: string;
  restore_new: boolean;
}

export type JournalAction =
  { action: "link_project"; value: string; expectedFolder: string } |
  { action: "unlink_project"; value: string; expectedFolder: string } |
  { action: "link_projects"; projects: Array<{ project_id: string; path: string }> } |
  { action: "connect"; value: string; receiveOnly?: boolean } |
  { action: "browse_connect"; value: string } |
  { action: "claude_install" | "claude_uninstall" | "claude_on" | "claude_off" } |
  { action: "sync" | "disconnect" | "pause" | "resume" |
    "codex_install" | "codex_uninstall" | "codex_on" | "codex_off" | "auto_on" | "auto_off" };

export interface EventHeader {
  event_id: string;
  workspace_id: string;
  project_id: string;
  device_id: string;
  session_id: string;
  turn_id?: Maybe<string>;
  actor: Maybe<string>;
  kind?: EventKind;
  source: "run" | "record" | "codex" | "claude" | "codex_transcript" | "claude_transcript";
  source_id: string;
  source_sequence: Maybe<number>;
  started_at_ms: Maybe<number>;
  occurred_at_ms: Maybe<number>;
  observed_at_ms: number;
}

interface Outcome {
  tool_reported_error?: boolean;
  exit_code: Maybe<number>;
  signal: Maybe<number>;
  spawn_error: Maybe<string>;
}

interface CoverageFlags {
  stdout_state?: Coverage;
  stderr_state?: Coverage;
  text_state?: Coverage;
  redacted: boolean;
}

export interface EventSummary extends EventHeader, Outcome, CoverageFlags {
  argv_preview: string[];
  text_preview?: Maybe<string>;
  delivery: Delivery;
  backed_up?: boolean;
}

export interface Evidence extends Outcome, CoverageFlags {
  argv: string[];
  stdout: string;
  stderr: string;
  stdout_bytes: Maybe<number>;
  stderr_bytes: Maybe<number>;
  text?: Maybe<string>;
  tool?: Maybe<string>;
  combined_output?: boolean;
}

export interface JournalEvent {
  header: EventHeader;
  evidence: Evidence;
}

export interface TimelinePage {
  events: EventSummary[];
  next_before: Maybe<number>;
}

export interface TimelineFilter {
  project?: string;
  query?: string;
  sinceMs?: number;
  untilMs?: number;
}

export type PairedWorkspace = { name: string; browseOnly: boolean };

export const historyClient = {
  status: () => invoke<JournalStatus>("history_status"),
  pairing: () => invoke<PairedWorkspace | null>("history_pairing"),
  action: (args: JournalAction) => invoke<JournalStatus>("history_action", args),
  pairPreview: (url: string, code: string, receiveOnly: boolean) =>
    invoke<Pairing>("history_pair_preview", { url, code, receiveOnly }),
  pairConfirm: (review: Pairing, code: string, browseOnly = false) =>
    invoke<JournalStatus>("history_pair_confirm", { review, code, ...(browseOnly && { browseOnly }) }),
  openWorkspace: (serverId: string, origin: string) =>
    invoke<void>("history_open_workspace", { serverId, origin }),
  previewExclusion: () => invoke<ExclusionReview | null>("history_exclusion_preview"),
  excludeFolder: (review: ExclusionReview) => invoke<JournalStatus>("history_exclude_folder", { review }),
  removeExclusion: (path: string, deviceId: string) =>
    invoke<JournalStatus>("history_remove_exclusion", { path, deviceId }),
  exportArchive: (deviceId: string, workspaceId: string, project?: string) =>
    invoke<SavedArchive | null>("history_archive_export", { deviceId, workspaceId, project }),
  verifyArchive: () => invoke<ArchiveReview | null>("history_archive_review"),
  cancelArchiveReview: (ticket: number) => invoke<void>("history_archive_cancel", { ticket }),
  importArchive: (ticket: number, sha256: string) =>
    invoke<{ inserted: number; replayed: number }>("history_archive_import", { ticket, sha256 }),
  list: (args: TimelineFilter & { before?: number }) =>
    invoke<TimelinePage>("history_list", { ...args }),
  get: (eventId: string, project: string) => invoke<JournalEvent>("history_get", { eventId, project }),
};
