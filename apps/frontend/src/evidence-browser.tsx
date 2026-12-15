import {
  ArrowLeft, CalendarRange, ChevronLeft, ChevronRight, ClipboardList, Clock3, Cloud, Copy, Download, FileText, Folder, HardDrive,
  History, Layers3, RefreshCw, Search,
} from "lucide-react";
import { lazy, Suspense, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { explain } from "./client";
import { evidenceClient, type Category, type EvidenceProject, type EvidenceSet, type Hit, type Mode, type Original, type TimelineEntry } from "./evidence-client";
import { historyClient, type JournalStatus } from "./history-client";
import { TimelineFilterBar, TimelinePages, useTimeline } from "./timeline-view";
import { CitationCheck } from "./citation-check";
import { RetainedText } from "./retained-text";
import "./evidence.css";

const OriginalHistory = lazy(() => import("./original-history"));
const ResumeView = lazy(() => import("./resume-view"));
const ReviewView = lazy(() => import("./review-view"));

type Location = { key: string; offset: number; readProject?: string; retained?: Original };
type Scope = { id: string; label: string };
const dates = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
const days = new Intl.DateTimeFormat(undefined, { weekday: "long", month: "short", day: "numeric", year: "numeric" });
const clocks = new Intl.DateTimeFormat(undefined, { timeStyle: "medium", hourCycle: "h23" });
const timezone = new Intl.DateTimeFormat().resolvedOptions().timeZone;
function when(ms: number | null) {
  return ms != null && Number.isFinite(new Date(ms).getTime()) ? dates.format(ms) : undefined;
}
function coverage(p: EvidenceProject, compact = false) {
  const count = (n: number, label: string) => n ? `${n} ${label}${n === 1 ? "" : "s"}` : "";
  const parts = [count(p.events, "event"), count(p.records, "record"), count(p.documents, "document")].filter(Boolean);
  return parts.slice(0, compact ? 2 : 3).join(" · ") || "No retained evidence";
}
function matchLabel(hit: Hit) {
  if (hit.kind === "decision" || hit.kind === "iteration") {
    return hit.location.replaceAll("_", " ").replace("unspecified · ", "recorded ")
      .replace(/\d{4}-\d\d-\d\dT\S+Z$/, date => when(Date.parse(date)) ?? date);
  }
  if (hit.key.startsWith("event:")) return hit.location.split(" · session ")[0].replace(/^session .*/, "");
  return hit.location;
}
function commandLabel(title: string) {
  try {
    const args: unknown = JSON.parse(title);
    if (Array.isArray(args) && args.every(a => typeof a === "string")) {
      return args.map(arg => /^[\w/@.+:=,-]+$/.test(arg) ? arg : JSON.stringify(arg)).join(" ");
    }
  } catch { /* Tool titles can also be plain text or clipped. */ }
  return title;
}
function excerpt(hit: Hit) {
  if (hit.kind === "command" && hit.excerpt.startsWith("argv: " + hit.title)) {
    return hit.excerpt.slice(6 + hit.title.length).trim() || hit.excerpt;
  }
  return hit.excerpt || hit.location;
}
function linkLabel(link: Original["related"][number]) {
  if (link.relation.includes("command")) return commandLabel(link.title);
  if (link.relation.startsWith("same ")) return link.title.replace(/\d{12,}$/, ms => when(Number(ms)) ?? ms);
  return link.title;
}
function provider(source: string) {
  switch (source) {
    case "claude": return "Claude Code";
    case "codex": return "Codex";
    case "claude_transcript": return "Claude Code · imported";
    case "codex_transcript": return "Codex · imported";
    case "run": return "Command wrapper";
    case "record": return "Submitted result";
    case "record_version": return "Saved version";
    default: return source;
  }
}

function TimelineRows({ entries, selected, onInspect }: {
  entries: TimelineEntry[]; selected: string | undefined; onInspect: (entry: TimelineEntry) => void;
}) {
  const grouped = new Map<string, TimelineEntry[]>();
  for (const entry of entries) {
    const date = new Date(entry.timestamp_ms);
    const day = Number.isFinite(date.getTime()) ? days.format(date) : "Unknown date";
    const rows = grouped.get(day);
    if (rows) rows.push(entry);
    else grouped.set(day, [entry]);
  }
  return <ol className="timeline-days" aria-label="Timeline dates">{[...grouped].map(([day, rows]) =>
    <li key={day}>
      <h3 className="timeline-day"><Clock3 aria-hidden="true" />{day}</h3>
      <ol className="timeline-entries" aria-label={day}>{rows.map(entry => {
        const eventTime = new Date(entry.timestamp_ms);
        const basis = { occurred: "Source time", observed: "Observed", recorded: "Version saved" }[entry.time_basis];
        const context = matchLabel(entry);
        return <li key={entry.key}><button className="timeline-entry" type="button" data-evidence-key={entry.key}
          aria-pressed={selected === entry.key} onClick={() => onInspect(entry)}>
          <span className="timeline-clock">
            {Number.isFinite(eventTime.getTime()) ? <time dateTime={eventTime.toISOString()} title={dates.format(eventTime)}>{clocks.format(eventTime)}</time>
              : <small>Time unavailable</small>}
            <small>{basis}</small>
          </span>
          <span className="timeline-entry-body">
            <span className="timeline-byline">
              <span className="timeline-project-name" title={entry.project_id}>{entry.project_title}</span>
              <span>{entry.kind} · {provider(entry.source)}</span>
            </span>
            <strong>{entry.kind === "command" ? commandLabel(entry.title) : entry.title}</strong>
            {context && <small className="timeline-outcome">{context}</small>}
            {!!entry.excerpt && <span className="timeline-excerpt">{excerpt(entry)}</span>}
            <span className="timeline-provenance">
              {entry.actor && <small>{entry.actor}</small>}
              {entry.session_id && <small>Session <code>{entry.session_id}</code></small>}
              {entry.device_id && <small title={entry.device_id}>Device <code>{entry.device_id.slice(0, 8)}{entry.device_id.length > 8 ? "…" : ""}</code></small>}
              {entry.occurred_on && <small>Reported date {entry.occurred_on}</small>}
            </span>
          </span>
          <ChevronRight className="timeline-entry-arrow" aria-hidden="true" />
        </button></li>;
      })}</ol>
    </li>)}</ol>;
}

function Detail({ item, onLink, onBack, onOpen, onPage, server, api, projectLabel, hidden, reviewing }: {
  item: Original; onLink: (key: string, project?: string) => void; onBack: () => void;
  onOpen?: (item: Hit) => void; onPage: (offset: number) => void;
  server: string | null; api: ReturnType<typeof evidenceClient>; projectLabel?: string; hidden: boolean; reviewing: boolean;
}) {
  const title = useRef<HTMLHeadingElement>(null);
  const [copied, setCopied] = useState("");
  const [showVersions, setShowVersions] = useState(false);
  const versionsId = useId();
  const onlineDocument = server && item.kind === "document" ? item.document_id : undefined;
  const versionScope = server && onlineDocument && item.project_id
    ? { server, document: onlineDocument, project: item.project_id } : undefined;
  useLayoutEffect(() => { if (!hidden) title.current?.focus({ preventScroll: true }); }, [hidden]);
  return <article className="recall-detail" aria-label="Retained evidence" hidden={hidden}>
    <header className="recall-detail-heading">
      <h2 tabIndex={-1} ref={title}>{item.kind === "command" ? commandLabel(item.title) : item.title}</h2>
      <p className="recall-subtle">{[
        item.kind === "original" ? "Original-file proof" : `${item.kind} · ${provider(item.source)}`,
        projectLabel, when(item.timestamp_ms), item.kind === "decision" || item.kind === "iteration" ? matchLabel(item) : item.location,
      ].filter(Boolean).join(" · ")}</p>
    </header>
    <div className="recall-detail-actions">
      <button type="button" className="button button-outline" onClick={onBack}><ArrowLeft aria-hidden="true" /> Back</button>
      {onOpen && item.document_id && <button className="button button-outline" onClick={() => onOpen(item)}>
        <FileText /> Open document</button>}
      {versionScope && <button type="button" className="button button-outline" aria-expanded={showVersions}
        aria-controls={versionsId} onClick={() => setShowVersions(open => !open)}><History /> Original versions</button>}
      <button className="button button-outline" title={item.key} onClick={async () => {
        try { await navigator.clipboard.writeText(item.key); setCopied("Copied"); }
        catch { setCopied("Select the key below"); }
      }}><Copy /> {copied || "Copy citation"}</button>
    </div>
    {reviewing && <p className="recall-subtle">Viewing the exact retained source. Related links reflect what is available now, not what the review could see then.</p>}
    <code className="recall-key">{item.key}</code>
    {!hidden && item.project_id && (item.kind === "decision" || item.kind === "iteration") &&
      /^record:[a-f0-9]{32}$/i.test(item.key) && <CitationCheck key={JSON.stringify([item.project_id, item.key, server])}
        api={api} project={item.project_id} recordKey={item.key} remote={!!server} onOpen={onLink} />}
    {onlineDocument && !versionScope && <p className="recall-subtle">Choose a project and reopen this section to check its original versions.</p>}
    {versionScope && <div id={versionsId} hidden={!showVersions}>{showVersions &&
      <Suspense fallback={<p role="status">Opening original versions…</p>}>
        <OriginalHistory {...versionScope} projectLabel={projectLabel ?? versionScope.project}
          selectedVersion={item.version_id} onOpenProof={key => onLink(key, versionScope.project)} />
      </Suspense>}</div>}
    {item.kind === "original" && <p className="recall-subtle">Checksum proof only. No original file was downloaded or restored.</p>}
    <RetainedText item={item} />
    {(item.offset > 0 || item.next_offset != null) && <div className="recall-pages">
      <button className="button button-outline" disabled={!item.offset}
        onClick={() => onPage(Math.max(0, item.offset - 4096))}><ChevronLeft /> Previous part</button>
      <button className="button button-outline" disabled={item.next_offset == null}
        onClick={() => { if (item.next_offset != null) onPage(item.next_offset); }}>Next part <ChevronRight /></button>
    </div>}
    {item.related.length > 0 && <section className="recall-links">
      <h3>Related evidence</h3>
      {item.related.some(link => link.relation.startsWith("same ")) &&
        <p className="recall-subtle">A shared session shows proximity, not cause.</p>}
      {item.related.map((link, index) => <button key={link.key + index} onClick={() => onLink(link.key)}>
        <span><small>{link.relation}</small>{linkLabel(link)}</span><ChevronRight />
      </button>)}
    </section>}
  </article>;
}

export function EvidenceBrowser({ initialQuery, scope, online = false, localTimeline, returnLabel = "Workspace", onClose, onOpen }: {
  initialQuery: string; scope?: Scope; online?: boolean; localTimeline?: { key?: string }; returnLabel?: string;
  onClose: () => void; onOpen?: (item: Hit) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const timelineTab = useRef<HTMLButtonElement>(null);
  const localLocation = useRef<HTMLButtonElement>(null);
  const results = useRef<HTMLElement>(null);
  const resultsTitle = useRef<HTMLHeadingElement>(null);
  const detailOrigin = useRef<HTMLButtonElement | null>(null);
  const active = useRef(true);
  const [status, setStatus] = useState<JournalStatus>();
  const [server, setServer] = useState<string | null>(null);
  const [ready, setReady] = useState(false);
  const [project, setProject] = useState(scope?.id ?? "");
  const [reviewAll, setReviewAll] = useState(false);
  const [projects, setProjects] = useState<EvidenceProject[]>([]);
  const [catalogReady, setCatalogReady] = useState(false);
  const [catalogError, setCatalogError] = useState("");
  const [query, setQuery] = useState(initialQuery);
  const [view, setView] = useState<"search" | "timeline" | "resume" | "review">(localTimeline ? "timeline" : "search");
  const [submitted, setSubmitted] = useState(online ? "" : initialQuery.trim());
  const [revision, setRevision] = useState(0);
  const [category, setCategory] = useState<Category>("");
  const [mode, setMode] = useState<Mode>("hybrid");
  const [offset, setOffset] = useState(0);
  const [page, setPage] = useState<EvidenceSet>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [trail, setTrail] = useState<Location[]>(() => localTimeline?.key && scope?.id
    ? [{ key: localTimeline.key, offset: 0, readProject: scope.id }] : []);
  const [original, setOriginal] = useState<Original>();
  const [readError, setReadError] = useState("");
  const [cache, setCache] = useState<"idle" | "confirm" | "saving">("idle");
  const [notice, setNotice] = useState("");
  const [filter, setFilter] = useState("");
  const [catalogVersion, setCatalogVersion] = useState(0);
  const position = trail.at(-1);
  const proofParent = position?.key.startsWith("original:") ? trail.at(-2) : undefined;
  const current = projects.find(p => p.id === project);
  const api = useMemo(() => evidenceClient(server), [server]);
  const connected = status?.remote_host?.startsWith("https://") && status.delivery === "connected" && status.server_id;
  const saving = cache === "saving";
  const searching = view === "search";
  const chronological = view === "timeline";
  const resuming = view === "resume";
  const reviewing = view === "review";
  const reviewScope = project ? current?.id : reviewAll ? null : undefined;
  const needsProject = resuming || (reviewing && reviewScope === undefined);
  const timeline = useTimeline(api, project, chronological && ready && catalogReady && !catalogError);
  const label = (id: string) => projects.find(p => p.id === id)?.title ?? (id === scope?.id ? scope.label : id);
  const changeProject = (id: string, allConfirmed = false) => {
    setProject(id); setOffset(0); setTrail([]); setCache("idle"); setNotice(""); timeline.resetCursor();
    setReviewAll(allConfirmed);
    detailOrigin.current = null;
    if (!searching) results.current?.scrollTo(0, 0);
  };
  function switchSource(destination: string | null) {
    if (server === destination) return;
    // Switching sources must never send a local query to the remote workspace.
    setServer(destination); setSubmitted(""); setPage(undefined); setCatalogReady(false);
    setFilter(""); timeline.switchLocation(); changeProject(resuming || reviewing ? "" : scope?.id ?? "");
  }
  function useThisDevice() {
    switchSource(null);
    if (!searching) localLocation.current?.focus();
    else input.current?.focus();
  }
  function changeView(next: typeof view) {
    if (next === view) return;
    setView(next); setTrail([]); setCache("idle"); setNotice(""); setReviewAll(false);
    detailOrigin.current = null;
    results.current?.scrollTo(0, 0);
  }

  useLayoutEffect(() => {
    active.current = true;
    const element = dialog.current!;
    element.showModal();
    (localTimeline ? timelineTab.current : input.current)?.focus();
    return () => { active.current = false; element.close(); };
  }, []);
  useEffect(() => {
    let live = true;
    historyClient.status().then(value => {
      if (!live) return;
      setStatus(value);
      if (!localTimeline && (online || (value.browse_only && !initialQuery.trim())) && value.delivery === "connected"
        && value.server_id && value.remote_host?.startsWith("https://")) setServer(value.server_id);
    }).catch(() => { /* An offline library can still be searched. */ })
      .finally(() => { if (live) setReady(true); });
    return () => { live = false; };
  }, [online, initialQuery, localTimeline]);

  useEffect(() => {
    if (!ready) return;
    let live = true;
    setCatalogReady(false); setCatalogError(""); setProjects([]);
    async function catalog() {
      const rows: EvidenceProject[] = [];
      let at: number | null = 0;
      do {
        const data = await api.projects(at);
        if (!live) return;
        rows.push(...data.projects);
        if (data.next_offset !== null && data.next_offset <= at) throw new Error("Invalid project page");
        at = data.next_offset;
      } while (at != null);
      if (live) setProjects(rows);
    }
    void catalog().catch(e => { if (live) setCatalogError(explain(e)); })
      .finally(() => { if (live) setCatalogReady(true); });
    return () => { live = false; };
  }, [api, ready, catalogVersion]);

  useLayoutEffect(() => {
    let live = true;
    setPage(undefined); setError("");
    if (!searching) { setBusy(false); return; }
    setTrail([]);
    if (!catalogReady || (!submitted && !project)) { setBusy(false); return; }
    setBusy(true);
    const call = submitted ? api.find(project, submitted, category, mode) : api.browse(project, category, offset);
    call.then(value => { if (live) setPage(value); })
      .catch(e => { if (live) setError(explain(e)); })
      .finally(() => { if (live) setBusy(false); });
    return () => { live = false; };
  }, [api, catalogReady, category, mode, offset, project, searching, submitted, revision]);

  useLayoutEffect(() => {
    let live = true;
    setReadError(""); setOriginal(undefined);
    if (!position || position.retained) return;
    api.read(position.readProject ?? project, position.key, position.offset)
      .then(value => {
        if (!live) return;
        const scopedProject = position.readProject ?? (resuming ? project : undefined);
        if (scopedProject && (value.key !== position.key || value.project_id !== scopedProject ||
          value.offset !== position.offset || (position.key.startsWith("original:") && value.kind !== "original"))) {
          throw new Error("The returned evidence did not match this project and citation.");
        }
        setOriginal(value);
      })
      .catch(e => { if (live) setReadError(explain(e)); });
    return () => { live = false; };
  }, [api, position, project, resuming]);

  async function saveActivity() {
    if (!server || !current || saving) return;
    setCache("saving");
    try {
      const saved = await api.cache(current.id);
      if (active.current) setNotice(`${saved.verified} events verified · ${saved.recovered} new on this device.`);
    } catch (e) { if (active.current) setNotice(explain(e)); }
    finally { if (active.current) setCache("idle"); }
  }

  const items = page?.action === "matches" ? page.results : page?.items;
  const matches = page?.action === "matches" ? page : undefined;
  const filtered = projects.filter(p => !filter || `${p.title} ${p.id}`.toLowerCase().includes(filter.toLowerCase()));
  function back() {
    if (trail.length === 1) {
      const key = position?.key;
      const origin = detailOrigin.current;
      requestAnimationFrame(() => {
        if (origin && results.current?.contains(origin)) origin.focus();
        else {
          const row = [...results.current?.querySelectorAll<HTMLButtonElement>("[data-evidence-key]") ?? []]
            .find(node => node.dataset.evidenceKey === key);
          (row ?? resultsTitle.current)?.focus();
        }
      });
    }
    setTrail(path => path.slice(0, -1));
  }
  function follow(key: string, readProject?: string) {
    if (key.startsWith("original:")) {
      const section = position?.retained ?? original;
      readProject ??= section?.project_id ?? undefined;
      if (!server || !readProject) return;
      // Keep the opened inventory mounted underneath its proof. Back can
      // return to the same results without issuing another remote request.
      if (section && position?.key === section.key && section.kind === "document") {
        setTrail(path => [...path.slice(0, -1), { ...position, retained: section }, { key, offset: 0, readProject }]);
        return;
      }
    }
    setTrail(path => [...path, { key, offset: 0, readProject }]);
  }
  function refresh() { setRevision(n => n + 1); setOffset(0); setTrail([]); }
  function dismiss() {
    if (saving) return;
    if (position) back();
    else onClose();
  }
  return <dialog ref={dialog} className="history-dialog recall-dialog" aria-label="Find evidence"
    onKeyDown={event => {
      if (event.key !== "Escape" || event.nativeEvent.isComposing || event.defaultPrevented) return;
      event.preventDefault(); event.stopPropagation(); dismiss();
    }}
    onCancel={event => { event.preventDefault(); dismiss(); }}
    onClose={event => {
      if (!active.current || event.currentTarget.open) return;
      if (saving) event.currentTarget.showModal();
      else onClose();
    }}>
    <div className="recall-frame" data-view={view} data-reading={!!position}>
      <header className="history-topline">
        <button type="button" className="history-return" aria-label={`Back to ${returnLabel}`} title={`Back to ${returnLabel}`}
          disabled={saving} onClick={onClose}><ArrowLeft aria-hidden="true" /><span>{returnLabel}</span></button>
        <div className="history-title">
          <h1>{reviewing ? "Review work" : resuming ? "Resume work" : chronological ? "Evidence timeline" : "Find evidence"}</h1>
        </div>
        {connected && <div role="group" aria-label="Search location" className="recall-switch recall-location">
          <button type="button" ref={localLocation} aria-pressed={!server} disabled={saving} onClick={() => switchSource(null)}>
            <HardDrive aria-hidden="true" /> This device</button>
          <button type="button" aria-pressed={!!server} disabled={saving} title={status?.remote_host ?? ""}
            onClick={() => switchSource(connected)}><Cloud aria-hidden="true" /> Workspace</button>
        </div>}
      </header>
      <div className="recall-subnav">
        <nav className="recall-switch recall-view" aria-label="Evidence view">
          <button type="button" aria-pressed={searching} disabled={saving} onClick={() => changeView("search")}><Search aria-hidden="true" /> Search</button>
          <button type="button" ref={timelineTab} aria-pressed={chronological} disabled={saving} onClick={() => changeView("timeline")}><Clock3 aria-hidden="true" /> Timeline</button>
          <button type="button" aria-pressed={resuming} disabled={saving} onClick={() => changeView("resume")}><ClipboardList aria-hidden="true" /> Resume</button>
          <button type="button" aria-pressed={reviewing} disabled={saving} onClick={() => changeView("review")}><CalendarRange aria-hidden="true" /> Review</button>
        </nav>
        <div className="recall-scope">
          {server ? <Cloud aria-hidden="true" /> : <HardDrive aria-hidden="true" />}
          <span>{server ? `Workspace: ${status?.workspace_id ?? "Paired workspace"}` : "On this device"}</span>
        </div>
      </div>
      {chronological ? <TimelineFilterBar timeline={timeline} saving={saving}
        onApply={() => { timeline.apply(); setTrail([]); results.current?.scrollTo(0, 0); }}
        onClear={() => { timeline.clear(); setTrail([]); results.current?.scrollTo(0, 0); }}
      /> : searching && <form className="recall-query" role="search" aria-label="Find evidence" onSubmit={event => {
        event.preventDefault(); setSubmitted(query.trim()); refresh();
      }}>
        <label><Search /><input ref={input} type="search" aria-label="Symptom, question or error" maxLength={1024}
          placeholder="Describe a symptom, decision, or error…" value={query} onChange={event => {
            setQuery(event.target.value);
            if (!event.target.value) { setSubmitted(""); refresh(); }
          }} /></label>
        <select value={category} aria-label="Evidence type" onChange={event => { setCategory(event.target.value as Category); setOffset(0); }}>
          <option value="">All evidence</option><option value="activity">Activity</option>
          <option value="records">Decisions &amp; iterations</option><option value="documents">Documents</option><option value="git">Git</option>
        </select>
        <select value={mode} aria-label="Retrieval mode" onChange={event => setMode(event.target.value as Mode)}>
          <option value="hybrid">Hybrid</option><option value="keyword">Keyword</option><option value="semantic">Semantic</option>
        </select>
        <button className="button button-primary" disabled={!ready || !query.trim() || busy || saving} type="submit">Search</button>
      </form>}
      <div className="recall-body" data-reading={!!position}>
        <nav aria-label="Evidence projects" className="recall-projects">
          <h2 className="recall-projects-title">Projects</h2>
          <input type="search" aria-label="Filter evidence projects" placeholder="Filter projects…" value={filter}
            onChange={event => setFilter(event.target.value)} />
          {!resuming && <button disabled={saving} aria-pressed={!project && (!reviewing || reviewAll)}
            onClick={() => changeProject("", reviewing)}><Layers3 /> All projects</button>}
          {!catalogReady && <p role="status">Loading projects…</p>}
          {catalogError && <p role="alert">{catalogError} <button className="button button-outline" onClick={() => setCatalogVersion(n => n+1)}>Retry</button></p>}
          {filtered.map(p => <button key={p.id} title={p.id} disabled={saving} aria-pressed={project === p.id}
            onClick={() => changeProject(p.id)}><Folder />
            <span>{p.title}<small>{coverage(p, true)}</small></span></button>)}
          {!!filter && !filtered.length && <p>No matching projects.</p>}
        </nav>
        <section className="recall-results" aria-label={reviewing ? "Review results" : resuming ? "Resume results" : chronological ? "Timeline results" : "Evidence results"} ref={results}>
          <div className="recall-list-head">
            <div className="recall-list-title">
              <h2 ref={resultsTitle} tabIndex={-1}>{project && (!needsProject || current) ? label(project)
                : needsProject ? "Choose a project" : "All projects"}</h2>
              {chronological && <button className="button button-outline" type="button" disabled={saving || !catalogReady || !!catalogError || timeline.busy}
                title="Start a fresh timeline using the applied filters" onClick={() => {
                  timeline.refresh(); setTrail([]); results.current?.scrollTo(0, 0);
                }}><RefreshCw /> Refresh timeline</button>}
            </div>
            {!reviewing && !resuming && current && <>
              <small>{coverage(current)}</small>
              {current.earliest_event_ms != null && <small>Earliest retained activity: {when(current.earliest_event_ms)}
                {current.imported_events > 0 && ` · ${current.imported_events} imported`}</small>}
            </>}
            {!reviewing && !resuming && server && current && current.events > 0 && (cache === "confirm" ? <>
              <p>Save activity and the name of {current.title} in plain text here? Currently {current.events} events. This won’t copy documents or turn on sync.</p>
              <div className="recall-pages">
                <button className="button button-primary" onClick={() => void saveActivity()}>Save activity</button>
                <button className="button button-outline" onClick={() => setCache("idle")}>Cancel</button>
              </div></> : <button className="button button-outline" disabled={saving} onClick={() => { setNotice(""); setCache("confirm"); }}>
                <Download /> {saving ? "Saving…" : "Keep activity offline"}</button>)}
            {notice && <p role="status">{notice}</p>}
            {chronological && <small role="status">
              {timeline.page?.items.length ? `${timeline.page.items.length} ${timeline.page.items.length === 1 ? "entry" : "entries"} · ` : ""}
              {timezone} · Only recorded activity and saved versions.
            </small>}
            {searching && matches && <>
              <small>{matches.results.length} {matches.results.length === 1 ? "result" : "results"} · {matches.effective_mode} · {matches.examined} sources checked</small>
              {matches.fallback_reason && <p role="status">Showing keyword results. {matches.fallback_reason}</p>}
              {!!matches.excluded_lookups && <p role="status">Skipped {matches.excluded_lookups} earlier {matches.excluded_lookups === 1 ? "lookup" : "lookups"}. Select Activity to include them.</p>}
              {matches.effective_mode !== "keyword" && matches.semantic_coverage < matches.examined &&
                <p role="status">Semantic ranking covered {matches.semantic_coverage} of {matches.examined} sources. Narrow the scope or use Keyword for a full text search.</p>}
            </>}
          </div>
          {!items && server && catalogError && <div className="recall-intro">
            <HardDrive /><h2>Workspace projects unavailable</h2>
            <p>{reviewing ? "Switch to this device and choose a scope to review locally."
              : resuming ? "Switch to this device and choose a project to read its local brief."
              : chronological ? "You can still browse activity and saved versions on this device. Apply any filters again after switching."
              : "You can still search activity saved on this device and your local documents. Your question stays in the search box until you submit it."}</p>
            <button type="button" className="button button-outline" disabled={saving} onClick={useThisDevice}>Use this device</button>
          </div>}
          {reviewing ? (catalogReady && !catalogError && (reviewScope === undefined
            ? <div className="recall-intro">
              <CalendarRange aria-hidden="true" /><h2>Look back at the work.</h2>
              <p>Choose a project, or select All projects, then choose which dates and evidence to include.</p>
            </div>
            : <Suspense fallback={<p role="status" className="recall-callout">Opening Review…</p>}>
              <ReviewView key={JSON.stringify([server, reviewScope])} api={api} project={reviewScope} remote={!!server}
                label={label} selected={position?.key} onReset={() => { setTrail([]); detailOrigin.current = null; }}
                onInspect={(key, readProject, button) => {
                  detailOrigin.current = button; setTrail([{ key, offset: 0, readProject }]);
                }} />
            </Suspense>
          )) : resuming ? (catalogReady && !catalogError && (current
            ? <Suspense fallback={<p role="status" className="recall-callout">Opening Resume…</p>}>
              <ResumeView key={JSON.stringify([server, current.id])} api={api} project={current.id} remote={!!server}
                selected={position?.key} saving={saving} onInspect={(key, button) => {
                  detailOrigin.current = button; setTrail([{ key, offset: 0 }]);
                }} />
            </Suspense>
            : <div className="recall-intro">
              <ClipboardList aria-hidden="true" /><h2>Pick up where you left off.</h2>
              <p>Choose one project to read its decisions, open work, and recent outcomes.</p>
            </div>
          )) : chronological ? <>
            {timeline.error && <div className="recall-callout">
              <p role="alert">{timeline.error}</p>
              <div className="recall-pages">
                <button className="button button-outline" type="button" onClick={timeline.retry}>Retry timeline</button>
                {server && <button className="button button-outline" type="button" disabled={saving} onClick={useThisDevice}>Use this device</button>}
              </div>
            </div>}
            {timeline.busy && <p role="status" className="recall-callout">Loading timeline…</p>}
            {timeline.page?.items.length === 0 && <div className="recall-callout"><h3>No matching timeline entries</h3>
              <p>Try a wider date range, different filters, or All projects. Missing entries don’t establish that no work happened.</p></div>}
            {!!timeline.page?.items.length && <TimelineRows entries={timeline.page.items} selected={trail[0]?.key}
              onInspect={item => setTrail([{ key: item.key, offset: 0 }])} />}
            {(timeline.number > 1 || timeline.page?.next_cursor != null) && <TimelinePages timeline={timeline} saving={saving}
              onPage={direction => {
                timeline.step(direction); setTrail([]);
                resultsTitle.current?.focus({ preventScroll: true });
                results.current?.scrollTo(0, 0);
              }} />}
          </> : <>
            {error && <p className="recall-callout" role="alert">{error} <button className="button button-outline" onClick={refresh}>Retry</button></p>}
            {busy && <p role="status" className="recall-callout">{submitted ? "Ranking evidence…" : "Opening project…"}</p>}
            {!busy && !error && !items && catalogReady && !catalogError && <div className="recall-intro">
              <Search /><h2>Start with what you remember.</h2>
              <p>Search conversations, commands, decisions and documents together, or select a project to browse its originals.</p>
              <p>{server ? "Search runs on your paired server, including its latest published library." : "Search runs locally. No question is sent to a server."}</p>
            </div>}
            {items?.length === 0 && <div className="recall-callout"><h3>{submitted ? "No matching evidence" : "No entries here"}</h3>
              <p>{submitted ? "Try another phrase or broaden the scope. A missing result doesn’t prove something never happened."
                : "Check the selected source or choose another evidence type."}</p></div>}
            {items?.map(hit => <button type="button" key={hit.key} className="recall-hit" data-evidence-key={hit.key} aria-pressed={position?.key === hit.key}
              onClick={() => setTrail([{ key: hit.key, offset: 0 }])}>
              <span className="recall-hit-heading"><strong>{hit.kind === "command" ? commandLabel(hit.title) : hit.title}</strong>
                <ChevronRight aria-hidden="true" /></span>
              <small>{[hit.kind, provider(hit.source), !project && hit.project_id && label(hit.project_id), when(hit.timestamp_ms)].filter(Boolean).join(" · ")}</small>
              {matchLabel(hit) && <small>{matchLabel(hit)}</small>}
              <span className="recall-hit-excerpt">{excerpt(hit)}</span>
              {hit.matched_by && <small>{hit.matched_by} match{hit.occurrences > 1 && ` · ${hit.occurrences} identical occurrences`}</small>}
            </button>)}
            {page?.action === "browse" && (offset > 0 || page.next_offset != null) && <div className="recall-pages">
              <button type="button" className="button button-outline" disabled={!offset}
                onClick={() => setOffset(Math.max(0, offset - 20))}><ChevronLeft /> Previous</button>
              <button type="button" className="button button-outline" disabled={page.next_offset == null}
                onClick={() => setOffset(page.next_offset ?? offset)}>Next <ChevronRight /></button>
            </div>}
          </>}
        </section>
        {[proofParent, position].map(loc => {
          if (!loc) return null;
          const item = loc.retained ?? (original?.key === loc.key && original.offset === loc.offset ? original : undefined);
          const key = JSON.stringify([server, project, loc.readProject, loc.key, loc.offset]);
          return item ? <Detail key={key} item={item} hidden={loc !== position} onBack={back} server={server} api={api}
            reviewing={reviewing}
            projectLabel={item.project_id ? label(item.project_id) : undefined} onLink={(key, scope) => follow(key, scope ?? loc.readProject)}
            onPage={offset => setTrail(path => [...path.slice(0, -1), { ...loc, offset, retained: undefined }])}
            onOpen={!server ? onOpen : undefined} /> : loc === position && <div key={key} className="recall-callout">
              {readError ? <><p role="alert">{readError}</p><button className="button button-outline" onClick={back}>Back</button></>
                : <p role="status">Opening original…</p>}</div>;
        })}
      </div>
    </div>
  </dialog>;
}
