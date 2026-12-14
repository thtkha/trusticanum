import { ChevronLeft, ChevronRight, SlidersHorizontal } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { explain } from "./client";
import type { evidenceClient, TimelineFilters, TimelinePage, TimelineSource } from "./evidence-client";

type TimelineDraft = {
  query: string; source: TimelineSource | ""; from: string; through: string;
  device: string; session: string; oldest: boolean;
};
const defaults: TimelineDraft = { query: "", source: "", from: "", through: "", device: "", session: "", oldest: false };
const firstPage = { cursor: null as string | null, previous: [] as (string | null)[] };
const sameFilters = (a: TimelineDraft, b: TimelineDraft) =>
  (Object.keys(defaults) as Array<keyof TimelineDraft>).every(key => a[key] === b[key]);
const epoch = new Date(0);
const firstLocalDate = [epoch.getFullYear(), epoch.getMonth() + 1, epoch.getDate()]
  .map(part => String(part).padStart(2, "0")).join("-");
const lastLocalDate = "9999-12-31";

function localMidnight(date: string, tomorrow = false): number | null {
  if (!date) return null;
  const midnight = new Date(date + "T00:00:00");
  // Calendar arithmetic keeps the final day inclusive across DST changes.
  if (tomorrow) midnight.setDate(midnight.getDate() + 1);
  return Math.max(0, midnight.getTime());
}

function filters(values: TimelineDraft): TimelineFilters {
  return {
    since_ms: localMidnight(values.from), until_ms: localMidnight(values.through, true),
    source: values.source || null, query: values.query.trim() || null,
    device_id: values.device.trim().toLowerCase() || null, session_id: values.session.trim() || null,
    oldest_first: values.oldest,
  };
}

export function useTimeline(api: ReturnType<typeof evidenceClient>, project: string, active: boolean) {
  const [draft, setDraft] = useState(defaults);
  const [applied, setApplied] = useState(defaults);
  const [navigation, setNavigation] = useState(firstPage);
  const [requestNumber, rerun] = useState(0);
  const [page, setPage] = useState<TimelinePage>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const firstSnapshot = useRef<TimelinePage | undefined>(undefined);

  useLayoutEffect(() => {
    // Keep at most one page, only during this visit to this timeline.
    firstSnapshot.current = undefined;
    if (!active) setNavigation(firstPage);
  }, [active, api, applied, project]);

  useLayoutEffect(() => {
    let live = true;
    setError("");
    const saved = navigation.cursor === null ? firstSnapshot.current : undefined;
    setPage(active ? saved : undefined);
    setBusy(active && !saved);
    // A null cursor would capture new anchors and invalidate the preceding pages.
    if (saved) return;
    if (!active) return;
    api.timeline(project, filters(applied), navigation.cursor).then(data => {
      if (!live) return;
      if (navigation.cursor === null) firstSnapshot.current = data;
      setPage(data);
    }).catch(err => {
      if (live) setError(explain(err));
    }).finally(() => {
      if (live) setBusy(false);
    });
    return () => { live = false; };
  }, [active, api, applied, navigation.cursor, project, requestNumber]);

  function refresh() {
    firstSnapshot.current = undefined;
    setNavigation(firstPage);
    rerun(n => n + 1);
  }
  function apply(values = draft) {
    setDraft(values);
    setApplied(values);
    refresh();
  }
  function switchLocation() {
    // Keep what the user typed, never what they authorized for the other location.
    setApplied(defaults);
    setNavigation(firstPage);
  }
  function step(direction: "previous" | "next") {
    if (busy) return;
    if (direction === "next") {
      if (page?.next_cursor == null) return;
      setNavigation({ cursor: page.next_cursor, previous: [...navigation.previous, navigation.cursor] });
    } else if (navigation.previous.length) {
      setNavigation({ cursor: navigation.previous.at(-1) ?? null, previous: navigation.previous.slice(0, -1) });
    }
  }

  return {
    draft, setDraft, apply, switchLocation, step, refresh, busy, error, page,
    changed: !sameFilters(draft, applied),
    filtered: !sameFilters(applied, defaults),
    number: navigation.previous.length + 1,
    resetCursor: () => setNavigation(firstPage),
    clear: () => apply(defaults),
    retry: () => rerun(n => n + 1),
  };
}

export function TimelineFilterBar({ timeline, saving, onApply, onClear }: {
  timeline: ReturnType<typeof useTimeline>; saving: boolean; onApply: () => void; onClear: () => void;
}) {
  const { draft, setDraft, changed, filtered } = timeline;
  const [expanded, setExpanded] = useState(false);
  const controls = useId();
  const feedback = controls + "-feedback";
  const update = <K extends keyof TimelineDraft>(key: K, value: TimelineDraft[K]) =>
    setDraft(previous => ({ ...previous, [key]: value }));
  const invalidDate = (date: string) => !!date &&
    (date < firstLocalDate || date > lastLocalDate || !Number.isFinite(localMidnight(date)));
  const badStart = invalidDate(draft.from);
  const badEnd = invalidDate(draft.through);
  const invalidDateRange = !badStart && !badEnd && draft.through !== "" &&
    (localMidnight(draft.through, true) ?? 0) <= (localMidnight(draft.from) ?? 0);
  const device = draft.device.trim();
  const session = draft.session.trim();
  const query = draft.query.trim();
  const invalidDevice = !!device && !/^[a-f0-9]{32}$/i.test(device);
  const invalidSession = !!session && !/^[A-Za-z0-9._:-]{1,128}$/.test(session);
  const invalidQuery = query.includes("\0") || new TextEncoder().encode(query).length > 2048;
  const errors = [
    (badStart || badEnd) && `Date filters must be between ${firstLocalDate} and ${lastLocalDate} in this time zone.`,
    invalidDateRange && "Through date must be on or after From date.",
    invalidDevice && "Enter a 32-digit hexadecimal device ID.",
    invalidSession && "Session IDs use 1–128 letters, digits, ., _, : or -.",
    invalidQuery && "Contains text must be at most 2,048 UTF-8 bytes and cannot include a null character.",
  ].filter(Boolean);
  const anyFilters = changed || filtered;

  return <form className="timeline-filters" aria-label="Timeline filters" data-expanded={expanded} onSubmit={event => {
    event.preventDefault();
    if (!saving && !errors.length) onApply();
  }}>
    <div className="timeline-filter-summary">
      <button className="button button-outline" type="button" aria-expanded={expanded} aria-controls={controls}
        onClick={() => setExpanded(open => !open)}><SlidersHorizontal /> Timeline filters</button>
      <small>{changed ? "Not applied" : filtered ? "Custom filters" : "All sources · newest first"}</small>
    </div>
    <div className="timeline-filter-content" id={controls}>
      <div className="timeline-filter-grid">
        <label className="timeline-keyword"><span>Contains text</span><input type="search" value={draft.query}
          placeholder="Error, phrase or command…" maxLength={2048} autoComplete="off" aria-invalid={invalidQuery}
          aria-describedby={invalidQuery ? feedback : undefined} onChange={event => update("query", event.target.value)} /></label>
        <label><span>Source</span><select value={draft.source} onChange={event => update("source", event.target.value as TimelineDraft["source"])}>
          <option value="">All sources</option><option value="codex">Codex</option><option value="claude">Claude Code</option>
          <option value="commands">Command captures</option><option value="imports">Imported transcripts</option>
          <option value="records">Decision &amp; iteration versions</option>
        </select></label>
        <label className="timeline-date" data-empty={!draft.from}><span>From</span><input type="date" min={firstLocalDate} max={lastLocalDate} value={draft.from}
          aria-invalid={badStart || invalidDateRange} aria-describedby={badStart || invalidDateRange ? feedback : undefined}
          onChange={event => update("from", event.target.value)} /></label>
        <label className="timeline-date" data-empty={!draft.through}><span>Through</span><input type="date" min={firstLocalDate} max={lastLocalDate} value={draft.through}
          aria-invalid={badEnd || invalidDateRange} aria-describedby={badEnd || invalidDateRange ? feedback : undefined}
          onChange={event => update("through", event.target.value)} /></label>
        <label><span>Order</span><select value={draft.oldest ? "oldest" : "newest"} onChange={event => update("oldest", event.target.value === "oldest")}>
          <option value="newest">Newest first</option><option value="oldest">Oldest first</option>
        </select></label>
        <button className="button button-primary" type="submit" disabled={saving || !!errors.length}>Apply filters</button>
      </div>
      <div className="timeline-filter-footer">
        <details>
          <summary>Device &amp; session</summary>
          <div className="timeline-exact-filters">
            <label><span>Device ID</span><input value={draft.device} maxLength={128} autoComplete="off"
              aria-invalid={invalidDevice} aria-describedby={invalidDevice ? feedback : undefined}
              placeholder="Exact device ID" onChange={event => update("device", event.target.value)} /></label>
            <label><span>Session ID</span><input value={draft.session} maxLength={128} autoComplete="off"
              aria-invalid={invalidSession} aria-describedby={invalidSession ? feedback : undefined}
              placeholder="Exact session ID" onChange={event => update("session", event.target.value)} /></label>
          </div>
        </details>
        {anyFilters && <button className="button button-outline" type="button" disabled={saving} onClick={onClear}>Reset filters</button>}
        {errors.length ? <small role="alert" id={feedback}>{errors.join(" ")}</small>
          : changed && <small role="status">Apply filters to use them at this location.</small>}
      </div>
    </div>
  </form>;
}

export function TimelinePages({ timeline, saving, onPage }: {
  timeline: ReturnType<typeof useTimeline>; saving: boolean; onPage: (direction: "previous" | "next") => void;
}) {
  return <div className="recall-pages timeline-pages">
    <button className="button button-outline" type="button" disabled={saving || timeline.busy || timeline.number === 1}
      onClick={() => onPage("previous")}><ChevronLeft /> Previous page</button>
    <span role="status">Page {timeline.number}</span>
    <button className="button button-outline" type="button" disabled={saving || timeline.busy || timeline.page?.next_cursor == null}
      onClick={() => onPage("next")}>Next page <ChevronRight /></button>
  </div>;
}
