import { useCallback, useEffect, useRef } from "react";
import { client } from "./client";

export type WorkspaceAppearance = "system" | "light" | "dark";
export type ReaderView = { layout: "vertical" | "horizontal" | "spread"; fit: "width" | "height"; zoom: number };
export type MarkdownView = "source" | "preview" | "split";
export type WorkspaceTab = {
  id: string; version?: string; page?: number; line?: number;
  reader?: ReaderView; markdownView?: MarkdownView;
};

export type WorkspaceSession = {
  tabs: WorkspaceTab[];
  primary?: string;
  beside?: string;
  active: "primary" | "beside";
  split: number;
  detailsOpen: boolean;
  navWidth?: number;
  documentsWidth?: number;
  detailsWidth?: number;
  collection?: string;
  tag?: string;
  theme?: WorkspaceAppearance;
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function location(value: unknown): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0
    ? value : undefined;
}

function readerView(value: unknown): ReaderView | undefined {
  if (!isRecord(value)) return;
  const { layout, fit, zoom } = value;
  if ((layout === "vertical" || layout === "horizontal" || layout === "spread")
    && (fit === "width" || fit === "height") && typeof zoom === "number" && Number.isFinite(zoom)) {
    return { layout, fit, zoom: Math.min(4, Math.max(0.5, zoom)) };
  }
}

export function restoreWorkspaceSession(
  value: unknown, documentIds: readonly string[],
): WorkspaceSession | undefined {
  if (!isRecord(value) || !Array.isArray(value.tabs)) return;
  const existing = new Set(documentIds);
  const tabs: WorkspaceTab[] = [];
  const restored = new Set<string>();
  for (const tab of value.tabs) {
    if (!isRecord(tab) || typeof tab.id !== "string" || !existing.has(tab.id) || restored.has(tab.id)) continue;
    const version = typeof tab.version === "string" && /^[a-f0-9]{64}$/.test(tab.version) ? tab.version : undefined;
    const markdownView = tab.markdownView === "source" || tab.markdownView === "preview" || tab.markdownView === "split"
      ? tab.markdownView : typeof tab.markdownPreview === "boolean" ? tab.markdownPreview ? "preview" : "source" : undefined;
    tabs.push({
      id: tab.id, version, page: location(tab.page), line: location(tab.line), reader: readerView(tab.reader),
      markdownView,
    });
    restored.add(tab.id);
  }
  const primary = typeof value.primary === "string" && restored.has(value.primary) ? value.primary : tabs[0]?.id;
  const beside = typeof value.beside === "string" && value.beside !== primary && restored.has(value.beside) ? value.beside : undefined;
  const split = typeof value.split === "number" && Number.isFinite(value.split)
    ? Math.max(30, Math.min(70, Math.round(value.split))) : 50;
  return {
    tabs, primary, beside, split,
    active: value.active === "beside" && beside ? "beside" : "primary",
    detailsOpen: typeof value.detailsOpen === "boolean" ? value.detailsOpen : true,
    navWidth: location(value.navWidth),
    documentsWidth: location(value.documentsWidth),
    detailsWidth: location(value.detailsWidth),
    collection: typeof value.collection === "string" ? value.collection : undefined,
    tag: typeof value.tag === "string" ? value.tag : undefined,
    theme: value.theme === "light" || value.theme === "dark" || value.theme === "system" ? value.theme : undefined,
  };
}

export function useWorkspaceSessionWriter(
  path: string, session: WorkspaceSession | undefined, onError?: (error: unknown) => void,
): () => Promise<void> {
  const writing = useRef(Promise.resolve());
  const latest = useRef<{ path: string; snapshot: string } | undefined>(undefined);
  const reportError = useRef(onError);

  useEffect(() => { reportError.current = onError; }, [onError]);

  useEffect(() => {
    if (!path || !session) return;
    const snapshot = JSON.stringify(session);
    if (latest.current?.path === path && latest.current.snapshot === snapshot) return;
    const request = { path, snapshot };
    latest.current = request;
    writing.current = writing.current.then(async () => {
      // Skip pending intermediate layouts while maintaining write order.
      if (latest.current === request) await client.saveWorkspaceSession(path, session);
    }).catch(error => {
      if (latest.current === request) reportError.current?.(error);
    });
  }, [path, session]);

  return useCallback(() => writing.current, []);
}
