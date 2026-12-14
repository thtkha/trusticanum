import { invoke } from "@tauri-apps/api/core";

export interface GitRepository {
  id: string;
  path: string;
  working_directory?: boolean;
}

interface GitPin {
  repository_id: string;
  revision: string | null;
  path: string | null;
  line_start: number | null;
  line_end: number | null;
}

export interface GitEvidence {
  reference: string;
  repository_id: string;
  revision: string;
  subject: string;
  path: string | null;
  line_start: number | null;
  line_end: number | null;
}

export interface GitExcerpt extends GitEvidence {
  text: string | null;
}

export function isGitReference(value: string) {
  return /^knowledge:\/\/git\/[a-f0-9]{32}$/.test(value);
}

export const projectGit = {
  repositories: (projectId: string) => invoke<GitRepository[]>("list_git_repositories", { projectId }),
  link: (projectId: string, path: string) => invoke<GitRepository>("link_git_repository", { projectId, path }),
  pin: (projectId: string, input: GitPin) => invoke<GitEvidence>("pin_git_evidence", { projectId, input }),
  open: (projectId: string, reference: string) => invoke<GitExcerpt>("open_git_evidence", { projectId, reference }),
};
