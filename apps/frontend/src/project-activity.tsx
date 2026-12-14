import type { Project } from "./client";
import type { JournalStatus } from "./history-client";

type Route = JournalStatus["routes"][number];
type AllowedRoute = Route & { project_id: string };
export type HistoryScope = { id: string; label: string };
type ActivityScope =
  { kind: "unlinked" | "off" } |
  { kind: "excluded"; route: Route } |
  { kind: "owned" | "manual" | "inherited" | "overlap"; route: AllowedRoute };

function within(path: string, root: string): boolean {
  const separator = root.startsWith("/") || !root.includes("\\") ? "/" : "\\";
  return path === root || path.startsWith(root.endsWith(separator) ? root : root + separator);
}

export function projectFolders(project?: Project): string[] {
  return project?.working_folders ?? (project?.working_directory ? [project.working_directory] : []);
}

export function projectActivityScope(project: Project, routes: Route[], path = projectFolders(project)[0]): ActivityScope {
  if (!path) return { kind: "unlinked" };
  const excluded = routes.find(route => route.project_id === null && within(path, route.path));
  if (excluded) return { kind: "excluded", route: excluded };
  const allowed = routes.filter((route): route is AllowedRoute => route.project_id !== null);
  const exact = allowed.find(route => route.path === path);
  if (exact) return { kind: exact.project_id === project.id ? "owned" : "manual", route: exact };
  const parent = allowed.find(route => within(path, route.path));
  if (parent) return { kind: "inherited", route: parent };
  const child = allowed.find(route => within(route.path, path));
  return child ? { kind: "overlap", route: child } : { kind: "off" };
}

export function folderLabel(path: string) {
  return path.split(path.startsWith("/") ? "/" : /[/\\]/).filter(Boolean).at(-1) ?? path;
}

export function projectHistoryScope(project: Project, scope: ActivityScope | undefined): HistoryScope {
  if (scope?.kind === "manual") return { id: scope.route.project_id, label: project.title };
  if (scope?.kind === "inherited") return { id: scope.route.project_id, label: `${folderLabel(scope.route.path)} (parent folder)` };
  return { id: project.id, label: project.title };
}

export function projectRecording(status: JournalStatus, scope: ActivityScope) {
  if (scope.kind !== "owned" && scope.kind !== "manual" && scope.kind !== "inherited")
    return { label: "Off", tone: "quiet" } as const;
  if (status.paused) return { label: "Paused", tone: "caution" } as const;
  if (!(status.integration.installed && status.codex_enabled) && !(status.claude?.installed && status.claude_enabled))
    return { label: "Setup needed", tone: "caution" } as const;
  const at = status.project_activity[scope.route.project_id];
  if (at == null) return { label: "Waiting for first activity", tone: "quiet" } as const;
  return { label: "Last recorded", tone: "ok", at } as const;
}

function publishes(status: JournalStatus) {
  return status.delivery === "connected" && !status.receive_only;
}

export function ActivityDestination({ status }: { status: JournalStatus }) {
  return publishes(status)
    ? <>Saved here and queued for <strong>{status.workspace_id}</strong>.</>
    : <>Saved on this device only.</>;
}

export function ActivityDisclosure({ status }: { status: JournalStatus }) {
  return <>
    <p>Enabled Codex and Claude Code hooks can record prompts, replies, patches (Codex) and supported tool output in each selected folder and its subfolders, except excluded folders. Existing chats are not imported automatically.</p>
    <p>Activity is stored in plain text. <ActivityDestination status={status} /> This does not install or authorize hooks.</p>
  </>;
}
