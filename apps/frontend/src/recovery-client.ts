import { invoke } from "@tauri-apps/api/core";

export interface RestorePoint {
  id: string;
  workspace_id: string;
  server_id: string;
  created_at_ms: number;
  through_sequence: number;
  library_sequence: number;
  events: number;
  snapshots: number;
}

export interface Protection {
  checked_at_ms?: number | null;
  workspace_id: string;
  server_id: string;
  events: number;
  through_sequence: number;
  library_sequence: number;
  backup: RestorePoint | null;
  backup_problem?: { attempted_at_ms: number; message: string } | null;
}

export interface Snapshot {
  sequence: number;
  sha256: string;
  bytes: number;
  created_at_ms: number;
  device_id: string;
}

export interface SavedLibrary {
  id: string;
  path: string;
  active: boolean;
  sha256: string | null;
}

export interface Policy {
  originals: string[];
  git_excerpts: boolean;
}

export interface VersionPreview {
  document_id: string;
  version_id: string;
  title: string;
  source: string;
  managed: boolean;
  status: "original_preserved" | "reference_only" | "original_unavailable" | "metadata_only";
  content_sha256: string | null;
  bytes: number | null;
  format: string | null;
}

export interface GitPreview {
  project_id: string;
  reference: string;
  status: "reference_only" | "excerpt_preserved" | "excerpt_unavailable";
  revision: string;
  subject: string;
  path: string | null;
  line_start: number | null;
  line_end: number | null;
}

export interface Preview {
  linked_paths?: Record<string, string[]>;
  format_version: number;
  content_sha256?: string;
  source_schema: number;
  documents: number;
  versions: number;
  projects: number;
  project_titles: Record<string, string>;
  records: number;
  originals_preserved: number;
  reference_only: number;
  originals_unavailable: number;
  git_excerpts_preserved: number;
  git_excerpts_unavailable: number;
  versions_detail: VersionPreview[];
  git_detail: GitPreview[];
}

export interface RecoveryOverview {
  protection: Protection;
  snapshots: Snapshot[];
}

export interface SnapshotFile {
  path: string;
  preview: Preview;
}

export const recoveryClient = {
  overview: (serverId: string) => invoke<RecoveryOverview>("recovery_overview", { serverId }),
  preview: (libraryPath: string, policy: Policy) => invoke<Preview>("recovery_preview", { libraryPath, policy }),
  publish: (serverId: string, libraryPath: string, policy: Policy, reviewedHash: string, base: string | null) =>
    invoke<Snapshot>("recovery_publish", { serverId, libraryPath, policy, reviewedHash, base }),
  restore: (serverId: string, snapshot: string) => invoke<{ library: SavedLibrary; preview: Preview }>("recovery_restore", { serverId, snapshot }),
  exportLocal: (libraryPath: string, policy: Policy, reviewedHash: string) =>
    invoke<SnapshotFile | null>("recovery_export_local", { libraryPath, policy, reviewedHash }),
  verifyLocal: () => invoke<SnapshotFile | null>("recovery_verify_local"),
  cancelLocal: (digest: string) => invoke<void>("recovery_cancel_local", { digest }),
  restoreLocal: (digest: string) => invoke<{ library: SavedLibrary; preview: Preview }>("recovery_restore_local", { digest }),
  libraries: () => invoke<SavedLibrary[]>("recovery_libraries"),
  open: (id: string, libraryPath: string) => invoke<null>("recovery_open", { id, libraryPath }),
};
