import { Sparkles } from "lucide-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import { client, type SemanticStatus } from "./client";
import "./search-settings.css";

/** Passive status only. The bundled model and index require no user action. */
export function SearchSettings({ libraryPath, onModeChange }: {
  libraryPath: string;
  onModeChange: () => void;
}) {
  const [status, setStatus] = useState<SemanticStatus>();
  const readyMode = useRef<boolean | undefined>(undefined);
  const notifyModeChange = useEffectEvent(onModeChange);

  useEffect(() => {
    let active = true;
    let timer: number | undefined;

    async function check() {
      let delay = 4000;
      try {
        const next = await client.semanticStatus(libraryPath);
        if (!active) return;
        if (readyMode.current !== undefined && readyMode.current !== next.ready) notifyModeChange();
        readyMode.current = next.ready;
        setStatus(next);
        if (next.job?.phase === "preparing" || next.job?.phase === "indexing") delay = 700;
      } catch {
        if (!active) return;
        setStatus(undefined);
      }
      if (active) timer = window.setTimeout(check, delay);
    }

    void check();
    return () => { active = false; window.clearTimeout(timer); };
  }, [libraryPath]);

  const job = status?.job;
  const percent = job?.phase === "indexing" && job.total && job.total > 0
    ? Math.floor(Math.min(100, 100 * (job.completed ?? 0) / job.total)) : undefined;
  const caption = job?.phase === "preparing" ? "Preparing the local semantic index…"
    : job?.phase === "indexing" ? `Indexing library passages${percent !== undefined ? ` · ${percent}%` : "…"}`
    : job?.phase === "error" ? job.message ?? "Semantic indexing paused; keyword search is available."
    : !status ? "Checking semantic search…"
    : !status.available ? "Keyword search only in this build."
    : status.ready ? "Semantic search ready · local model"
    : "Semantic search will be ready after indexing. Keyword search is available now.";

  return <span className="semantic-search-status" role="status" aria-label={caption}
    title={caption} data-ready={Boolean(status?.ready)}>
    <Sparkles aria-hidden="true" />
  </span>;
}
