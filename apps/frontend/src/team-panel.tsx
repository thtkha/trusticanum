import { ArrowLeft, ArrowRight, BookOpenText, ChevronRight, CircleAlert, Copy, FileCheck2, FileText, GitBranch,
  Link2, LockKeyhole, Paperclip, Plus, RefreshCw, Search, Share2, UsersRound } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import {
  matchesTeamReply, sameGrant, sharedKey, sourceKey, TeamAccessError, TeamRejectedError, teamCode, validGrant, validOffer,
} from "./team-client";
import type {
  Entry, EvidencePreview, Grant, Offer, RecordStatus, Summary, TeamAction, TeamClient, TeamRecord,
  TeamReply, WriteAction,
} from "./team-client";
import "./team.css";

const accessLost = "Access ended. No project content is shown. Ask the owner for a new invitation.";
const unavailable = "The shared workspace did not complete that request. Try again.";
const clock = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short", timeZone: "UTC" });
const kindText = { evidence: "Evidence", decision: "Decision", iteration: "Iteration" };
const kindIcon = { evidence: Paperclip, decision: FileText, iteration: GitBranch };
const nowText = (ms: number) => clock.format(ms) + " UTC";
const showError = (error: unknown) => error instanceof Error ? error.message : unavailable;
const secureOrigin = (value: string) => {
  try {
    const url = new URL(value.trim());
    if (url.protocol === "https:" && !url.username && !url.password && url.pathname === "/" && !url.search && !url.hash) {
      return url.origin;
    }
  } catch { /* Invalid text is handled by the form. */ }
  return "";
};
const nonce = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), x => x.toString(16).padStart(2, "0")).join("");

function Notice({ children, error = false }: { children: ReactNode; error?: boolean }) {
  return <p className={error ? "team-notice team-notice-error" : "team-notice"} role={error ? "alert" : "status"}>
    {error && <CircleAlert aria-hidden="true" />}<span>{children}</span>
  </p>;
}

function Key({ value }: { value: string }) {
  return <code className="team-key">{value}</code>;
}

function TextList({ title, items }: { title: string; items: string[] }) {
  return items.length > 0 && <section className="team-text-block">
    <h4>{title}</h4>
    <ul>{items.map((item, index) => <li key={index}>{item}</li>)}</ul>
  </section>;
}

function SavedConnection({ api, dirty, onForgot }: { api: TeamClient; dirty: boolean; onForgot: () => void }) {
  const [saved, setSaved] = useState<Grant | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const first = useRef<HTMLButtonElement>(null);
  const back = useRef<HTMLButtonElement>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    void api.saved?.().then(grant => {
      if (alive.current && grant && validGrant(grant, "device")) setSaved(grant);
    }).catch(() => { /* An unreadable local connection must never unlock project content. */ });
    return () => { alive.current = false; };
  }, [api]);
  useLayoutEffect(() => {
    if (confirm) back.current?.focus({ preventScroll: true });
  }, [confirm]);
  if (!saved) return null;
  async function forget() {
    if (!saved || !api.forget || busy) return;
    setBusy(true);
    setError("");
    try {
      await api.forget(saved);
      if (alive.current) onForgot();
    } catch (issue) {
      if (alive.current) setError(issue instanceof TeamAccessError
        ? "The saved connection changed. Close Shared and reopen it before trying again." : showError(issue));
    } finally {
      if (alive.current) setBusy(false);
    }
  }
  return <section className="team-saved-connection" aria-label="Saved connection on this device">
    <h3>Saved on this device · not verified</h3>
    <p>{saved.member} · {saved.workspace_id} · {saved.project_id}</p>
    <p className="team-muted">These local connection details do not grant access to project records.</p>
    {!confirm ? <button className="team-button" ref={first} type="button" onClick={() => setConfirm(true)}>
      Forget on this device
    </button> : <div className="team-forget-review">
      <h4>Forget the local connection?</h4>
      <p>This does not contact the server or revoke your grant there. Ask the workspace owner to revoke it if needed. You will need a new invitation to connect again.</p>
      {dirty && <p>Your unsaved shared draft will also be discarded.</p>}
      <div className="team-actions">
        <button className="team-button" type="button" ref={back} disabled={busy} onClick={() => {
          setConfirm(false);
          requestAnimationFrame(() => first.current?.focus());
        }}>Keep connection</button>
        <button className="team-button team-primary" type="button" disabled={busy} onClick={() => void forget()}>
          {busy ? "Forgetting…" : "Forget this local connection"}
        </button>
      </div>
    </div>}
    {error && <Notice error>{error}</Notice>}
  </section>;
}

interface BoundNotebook {
  /** Current grant from the verified account dashboard, not browser storage. */
  lease: Grant;
  name: string;
  role: string;
  private?: boolean;
  onAccessLost?: () => void;
  reviewCopy?: (record: TeamRecord, close: () => void) => ReactNode;
}

export function TeamPanel({ api, onDirtyChange, notebook, toolbar, device }: {
  device?: { origin: string; setOrigin: (origin: string) => void };
  api: TeamClient; onDirtyChange?: (dirty: boolean) => void; notebook?: BoundNotebook; toolbar?: ReactNode;
}) {
  const [grant, setGrant] = useState<Grant | null>(() => notebook?.lease ?? null);
  const origin = device?.origin ?? "";
  const [offer, setOffer] = useState<Offer | null>(null);
  const [busy, setBusy] = useState<"opening" | "invitation" | "logout" | null>(notebook ? null : "opening");
  const [error, setError] = useState("");
  const [authIssue, setAuthIssue] = useState("");
  const [notice, setNotice] = useState("");
  const [dirty, setDirty] = useState(false);
  const source = useRef(api);
  source.current = api;
  const bound = useRef(notebook);
  bound.current = notebook;
  const code = useRef<HTMLInputElement>(null);
  const reserved = useRef<{ code: string; origin: string } | null>(null);
  const current = useRef(grant);
  const epoch = useRef(0);
  const checking = useRef(0);
  const logoutHold = useRef(false);
  const screen = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const claimButton = useRef<HTMLButtonElement>(null);

  function apply(next: Grant | null) {
    current.current = next;
    setGrant(next);
    if (!next) setDirty(false);
  }
  const lock = useCallback((locked: boolean) => {
    if (screen.current) {
      screen.current.inert = locked;
      screen.current.classList.toggle("team-lease-locked", locked);
    }
  }, []);

  const onAccessError = useCallback(() => {
    epoch.current++;
    logoutHold.current = false;
    current.current = null;
    setGrant(null);
    setDirty(false);
    setAuthIssue("");
    setBusy(null);
    setError(bound.current ? "Access changed. Records in this space are hidden." : accessLost);
    lock(true);
    bound.current?.onAccessLost?.();
  }, [lock]);

  const checkSession = useCallback(async (conceal = true, initial = false) => {
    // Refocus, visibility and periodic checks must not undo the operator's
    // pending sign-out or redisplay a grant after an unconfirmed response.
    if (logoutHold.current) return;
    const before = current.current;
    const generation = epoch.current;
    const request = ++checking.current;
    const activeApi = source.current;
    if (conceal && before) lock(true);
    try {
      const session = await activeApi.session();
      if (generation !== epoch.current || request !== checking.current) return;
      if (before) {
        if (!session || !sameGrant(before, session)) {
          onAccessError();
          return;
        }
      } else if (initial && session) {
        if (!validGrant(session, activeApi.channel)) throw new Error("The returned session did not match this client.");
        apply(session);
      }
      setAuthIssue("");
      if (document.visibilityState !== "hidden") lock(false);
    } catch (issue) {
      if (generation !== epoch.current || request !== checking.current) return;
      if (issue instanceof TeamAccessError) {
        if (before) onAccessError();
      } else if (before) {
        lock(true);
        setAuthIssue("Could not verify access to this project. Retry before using shared content.");
      } else {
        setError("Could not check the shared workspace. Try checking the session again or review a new invitation.");
      }
    } finally {
      if (initial && generation === epoch.current) setBusy(null);
    }
  }, [lock, onAccessError]);

  const verifiedLease = notebook?.lease;
  useLayoutEffect(() => {
    if (!verifiedLease || (current.current && sameGrant(current.current, verifiedLease))) return;
    // A scoped denial hides the notebook immediately. Only another freshly
    // checked account dashboard can supply a new lease and reopen it.
    epoch.current++;
    checking.current++;
    current.current = verifiedLease;
    setGrant(verifiedLease);
    setError("");
    setAuthIssue("");
    setBusy(null);
    lock(false);
  }, [verifiedLease, lock]);

  const standalone = notebook === undefined;
  useEffect(() => {
    // Bound notebooks use the account page's session lock. A second focus
    // check here can independently fail and strand the user behind two locks.
    if (!standalone) return;
    void checkSession(true, true);
    const hide = () => {
      checking.current++;
      if (current.current) lock(true);
    };
    const recheck = () => {
      if (document.visibilityState !== "hidden" && current.current) void checkSession();
    };
    const visibility = () => document.visibilityState === "hidden" ? hide() : recheck();
    window.addEventListener("pagehide", hide);
    window.addEventListener("pageshow", recheck);
    window.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", visibility);
    const lease = window.setInterval(() => {
      if (document.visibilityState === "visible" && current.current) void checkSession(false);
    }, 30_000);
    return () => {
      epoch.current++;
      checking.current++;
      window.clearInterval(lease);
      window.removeEventListener("pagehide", hide);
      window.removeEventListener("pageshow", recheck);
      window.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [api.channel, checkSession, lock, standalone]);

  useEffect(() => {
    onDirtyChange?.(dirty);
    if (!dirty) return;
    const before = (event: BeforeUnloadEvent) => { event.preventDefault(); event.returnValue = ""; };
    window.addEventListener("beforeunload", before);
    return () => window.removeEventListener("beforeunload", before);
  }, [dirty, onDirtyChange]);

  useEffect(() => {
    if (offer) claimButton.current?.focus();
  }, [offer]);

  useEffect(() => {
    if (grant) {
      if (standalone && document.visibilityState === "hidden") lock(true);
      heading.current?.focus({ preventScroll: true });
    }
  }, [grant, lock, standalone]);

  function clearOffer() {
    reserved.current = null;
    setOffer(null);
    if (code.current) code.current.value = "";
  }

  async function preview(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    const host = api.channel === "browser" ? location.origin : secureOrigin(origin);
    const value = teamCode(code.current?.value ?? "");
    if (code.current) code.current.value = "";
    if (!host || !/^[0-9a-f]{48}$/.test(value)) {
      setError(!host ? "Enter the full HTTPS workspace origin, without a path." : api.channel === "device" ? "Enter the 48-character project invitation or device code." : "Enter the 48-character invitation code from the owner.");
      code.current?.focus();
      return;
    }
    const generation = ++epoch.current;
    setBusy("invitation");
    setError("");
    setNotice("");
    try {
      const item = await api.preview(value, host);
      if (epoch.current !== generation) return;
      if (!validOffer(item, api.channel) || item.expires_at_ms <= Date.now()) {
        throw new Error("The invitation is expired or does not match this client.");
      }
      reserved.current = { code: value, origin: host };
      setOffer(item);
    } catch (issue) {
      if (epoch.current === generation) setError(showError(issue));
    } finally {
      if (epoch.current === generation) setBusy(null);
    }
  }

  async function claim() {
    const pending = reserved.current;
    if (!pending || !offer || busy) return;
    if (offer.expires_at_ms <= Date.now()) {
      clearOffer();
      setError("The invitation expired. Ask the owner for a new code.");
      return;
    }
    const generation = ++epoch.current;
    setBusy("invitation");
    setError("");
    setNotice("");
    // Do not keep a reusable code around after submitting the confirmation.
    reserved.current = null;
    try {
      const joined = await api.claim(pending.code, pending.origin, offer);
      if (epoch.current !== generation) return;
      if (!sameGrant(offer.grant, joined)) {
        await api.logout(joined);
        throw new Error("The joined workspace did not match the reviewed invitation.");
      }
      if (epoch.current !== generation) return;
      apply(joined);
      if (document.visibilityState !== "hidden") lock(false);
      if (api.channel === "browser") void checkSession(document.visibilityState === "hidden");
    } catch (issue) {
      if (epoch.current === generation) setError(showError(issue));
    } finally {
      if (epoch.current === generation) {
        clearOffer();
        setBusy(null);
      }
    }
  }

  async function logout() {
    if (busy || (dirty && !window.confirm("Sign out and discard your unsaved draft?"))) return;
    const generation = ++epoch.current;
    logoutHold.current = true;
    setBusy("logout");
    setError("");
    setAuthIssue("");
    lock(true);
    try {
      const selected = current.current;
      if (!selected) throw new TeamAccessError();
      await api.logout(selected);
      if (epoch.current === generation) {
        logoutHold.current = false;
        apply(null);
      }
    } catch (issue) {
      if (epoch.current !== generation) return;
      if (issue instanceof TeamAccessError) {
        logoutHold.current = false;
        apply(null);
      }
      else {
        setAuthIssue("Sign-out could not be verified. Project content is hidden. Retry signing out.");
      }
    } finally {
      if (epoch.current === generation) setBusy(null);
    }
  }

  function forgot() {
    epoch.current++;
    checking.current++;
    logoutHold.current = false;
    lock(true);
    apply(null);
    clearOffer();
    setBusy(null);
    setAuthIssue("");
    setError("");
    setNotice("Connection forgotten on this device. The server grant was not revoked.");
    requestAnimationFrame(() => code.current?.focus());
  }

  const displayOrigin = reserved.current?.origin ?? "";
  const generatedProject = grant && /^[0-9a-f]{32}$/.test(grant.project_id);
  const sectionName = notebook?.private ? "Personal notebook" : "Shared workspace";
  const headingText = notebook?.name ?? (grant ? (generatedProject ? grant.workspace_id : grant.project_id) : "Join a project");
  return <section className={grant ? "team-panel team-panel-connected" : "team-panel team-panel-guest"}
    aria-label={notebook ? sectionName : "Shared team projects"}>
    <header className="team-top">
      <div className="team-heading">
        {notebook || api.channel === "browser"
          ? <h1 tabIndex={-1} ref={heading} data-account-heading>{headingText}</h1>
          : <h2 tabIndex={-1} ref={heading}>{headingText}</h2>}
        {generatedProject && !notebook && <p className="team-project-id">Project <Key value={grant.project_id} /></p>}
        {notebook?.private && <p className="team-project-id">Only your account can open these records in the app. The operator controls storage and backups.</p>}
        {notebook && !notebook.private && <p className="team-project-id">Shared with people and agents who have access to this project.</p>}
      </div>
      {grant && notebook ? <div className="team-top-actions">
        <span className="team-badge team-scope" title={sectionName}>
          {notebook.private ? <LockKeyhole aria-hidden="true" /> : <UsersRound aria-hidden="true" />} {notebook.role}
        </span>
        {toolbar}
      </div> : grant && <div className="team-identity">
        <p><strong>{grant.member}</strong> · {grant.role === "editor" ? "Editor" : "Read-only"}</p>
        <p>{!generatedProject && <>{grant.workspace_id} · </>}{grant.device}</p>
        <button type="button" className="team-button team-quiet" onClick={() => void logout()} disabled={!!busy}>Sign out</button>
      </div>}
    </header>
    {error && <Notice error>{error}</Notice>}
    {notice && <Notice>{notice}</Notice>}
    {authIssue && <div className="team-access-issue">
      <Notice error>{authIssue}</Notice>
      {logoutHold.current ? <button className="team-button" type="button" disabled={!!busy} onClick={() => {
        logoutHold.current = false;
        setAuthIssue("Verifying access before reopening this project.");
        void checkSession();
      }}>Cancel sign-out and verify access</button> :
        <button className="team-button" type="button" onClick={() => void checkSession()}>Check access</button>}
    </div>}
    {api.channel === "device" && api.saved && api.forget && !busy && !offer && (!grant || authIssue) &&
      <SavedConnection api={api} dirty={dirty} onForgot={forgot} />}
    {busy === "opening" ? <Notice>Checking access…</Notice> : null}
    {!grant && busy !== "opening" && notebook && <div className="team-actions">
      <button className="team-button" type="button" onClick={notebook.onAccessLost}>Check access</button>
    </div>}
    {!grant && busy !== "opening" && !notebook && <div className="team-join-wrap">
      {offer ? <section className="team-join-card" aria-label={device ? "Review connection" : "Review invitation"}>
        <h3>{device ? "Review your connection" : "Review your invitation"}</h3>
        <p>Access is limited to this project. Joining does not send files, history or credentials from another workspace.</p>
        <dl className="team-facts">
          <div><dt>Server</dt><dd>{displayOrigin}</dd></div>
          <div><dt>Workspace</dt><dd>{offer.grant.workspace_id}</dd></div>
          <div><dt>Project</dt><dd>{offer.grant.project_id}</dd></div>
          <div><dt>Member</dt><dd>{offer.grant.member} · {offer.grant.kind}</dd></div>
          <div><dt>Access</dt><dd>{offer.grant.role === "editor" ? "Read and edit shared records" : "Read only"}</dd></div>
          <div><dt>Device</dt><dd>{offer.grant.device} · {offer.grant.channel}</dd></div>
          <div><dt>Expires</dt><dd>{nowText(offer.expires_at_ms)}</dd></div>
        </dl>
        <div className="team-actions">
          <button type="button" className="team-button team-primary" ref={claimButton} onClick={() => void claim()} disabled={!!busy}>
            {busy ? "Joining…" : "Join this project"} <ArrowRight aria-hidden="true" />
          </button>
          <button type="button" className="team-button" disabled={!!busy} onClick={clearOffer}>Cancel</button>
        </div>
      </section> : <form className="team-join-card" onSubmit={preview}>
        <h3>{device ? "Connect a project" : "Use an invitation"}</h3>
        {api.channel === "device"
          ? <p>Use a code for this desktop. To get one or to use your private notebook, sign in on the web.</p>
          : <p>Get a one-time code from the project owner. Review the project and the role before accepting.</p>}
        {device && <label>Workspace URL
          <input type="url" required placeholder="https://workspace.example" value={origin}
            disabled={!!busy} onChange={event => device.setOrigin(event.currentTarget.value)} />
        </label>}
        <label>{device ? "Project invitation or device code" : "Invitation code"}
          {/* A code entered for one host must never follow an edit to another host. */}
          <input key={origin} type="password" ref={code} disabled={!!busy} required autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={70} />
        </label>
        <div className="team-actions">
          <button className="team-button team-primary" disabled={!!busy} type="submit">{busy ? "Checking…" : device ? "Review connection" : "Review invitation"} <ArrowRight aria-hidden="true" /></button>
          {error && <button className="team-button" type="button" disabled={!!busy} onClick={() => { setBusy("opening"); setError(""); void checkSession(true, true); }}>Check session</button>}
        </div>
      </form>}
    </div>}
    {grant && <div className="team-lease" ref={screen}>
      <Ledger key={grant.grant_id} api={api} grant={grant} onAccessError={onAccessError} onDirty={setDirty}
        personal={notebook?.private ?? false} reviewCopy={notebook?.reviewCopy} />
    </div>}
  </section>;
}

function RecordList({ rows, selected, onOpen, history = false }: {
  rows: Summary[]; selected?: string; onOpen: (key: string) => void; history?: boolean;
}) {
  return <ul className="team-list">
    {rows.map(row => {
      const Icon = kindIcon[row.kind];
      return <li key={row.key}>
      <button type="button" className="team-list-item" aria-current={row.key === selected ? "true" : undefined} onClick={() => onOpen(row.key)}>
        <Icon className="team-list-icon" aria-hidden="true" />
        <span className="team-list-title">
          <strong>{row.title}</strong>
          <small>{kindText[row.kind]} · {row.member}</small>
          <small>{nowText(row.created_at_ms)}</small>
        </span>
        <span className="team-list-meta">
          <span className={"team-badge " + (row.conflict || row.unresolved ? "team-badge-warning" : "")}>
            {row.conflict ? (row.unresolved ? "Conflict" : "Conflict copy") :
              row.unresolved && !history ? `${row.unresolved} conflict${row.unresolved === 1 ? "" : "s"}` : row.status ?? kindText[row.kind]}
          </span>
          <ChevronRight aria-hidden="true" />
        </span>
      </button>
      </li>;
    })}
  </ul>;
}

const fields = (): TeamRecord => ({ kind: "decision", title: "", summary: "", rationale: "", status: "proposed",
  supersedes: null, references: [], verification: [], alternatives: [], open_work: [] });

interface EditorState {
  record: TeamRecord;
  base: string | null;
  branch: Entry | null;
  changed: boolean;
}

function copyRecord(entry: Entry): TeamRecord | null {
  return entry.content.kind === "evidence" ? null : structuredClone(entry.content);
}

function asDraft(record: TeamRecord) {
  function clean(items: string[]) { return items.flatMap(item => item.split("\n")).map(item => item.trim()).filter(Boolean); }
  const common = { title: record.title.trim(), summary: record.summary.trim(),
    references: clean(record.references), verification: clean(record.verification), open_work: clean(record.open_work) };
  return record.kind === "decision" ? { ...record, ...common, rationale: record.rationale.trim(),
    supersedes: record.supersedes?.trim() || null, alternatives: clean(record.alternatives) } : { ...record, ...common };
}

function RecordEditor({ editor, write, busy, personal, onEdit, onSave, onCancel, onOpen }: {
  editor: EditorState; write: WriteAction | null; busy: boolean; personal: boolean;
  onEdit: (record: TeamRecord) => void; onSave: () => void; onCancel: () => void; onOpen: (key: string) => void;
}) {
  const focus = useRef<HTMLInputElement>(null);
  useEffect(() => focus.current?.focus(), []);
  const record = editor.record;
  const decision = record.kind === "decision" ? record : null;
  const lists = ["open_work", "verification", "references"] as const;
  const labels = { open_work: "Open follow-ups", verification: "Reported checks",
    references: personal ? "Notebook references (one exact key per line)" : "Shared references (one exact key per line)" };
  const draft = asDraft(record);
  const bytes = (value: string) => new TextEncoder().encode(value).length;
  const hasInvalidKeys = draft.references.some(key => !sharedKey.test(key)) ||
    Boolean(draft.kind === "decision" && draft.supersedes && !sharedKey.test(draft.supersedes));
  const tooLarge = bytes(draft.title) > 200 || bytes(draft.summary) > 8 * 1024 ||
    (draft.kind === "decision" && bytes(draft.rationale) > 8 * 1024) ||
    [...lists.map(key => draft[key]), ...(draft.kind === "decision" ? [draft.alternatives] : [])]
      .some(entries => entries.length > 32 || entries.some(value => bytes(value) > 1024)) ||
    bytes(JSON.stringify(draft)) > 24 * 1024;
  const valid = draft.title && draft.summary && !hasInvalidKeys && !tooLarge &&
    (draft.kind !== "decision" || draft.status !== "accepted" || draft.rationale);
  return <form className="team-editor" onSubmit={event => { event.preventDefault(); if (!busy && (write || valid)) onSave(); }}>
    <h3>{editor.branch ? "Reconcile a conflict" : editor.base ? "Edit " + record.kind : "New " + record.kind}</h3>
    {editor.branch ? <Notice>Compare the conflict with the current version. Reconciliation saves another version and keeps both originals readable.</Notice>
      : editor.base ? <p className="team-muted">If someone saves first, your edit becomes a conflict copy rather than replacing their work.</p> : null}
    {editor.base && <div className="team-editor-base"><span>Editing from</span> <Key value={editor.base} /></div>}
    {editor.branch && <details className="team-text-block" open>
      <summary>Conflict copy from {editor.branch.author.member}</summary>
      <Key value={editor.branch.key} />
      {editor.branch.content.kind !== "evidence" && <>
        <p><strong>{editor.branch.content.title}</strong></p><p>{editor.branch.content.summary}</p>
        {editor.branch.content.kind === "decision" && <p>{editor.branch.content.rationale}</p>}
      </>}
      <button className="team-button" type="button" disabled={!!write || busy} onClick={() => {
        const copy = editor.branch && copyRecord(editor.branch);
        if (copy) onEdit(copy);
      }}>Use conflict as draft</button>
    </details>}
    {write && <Notice>Save was not confirmed. Retrying sends the same operation, so a lost response cannot create a duplicate record.</Notice>}
    <fieldset disabled={busy || !!write}>
      <legend className="team-sr-only">Record content</legend>
      <label>Title <input required maxLength={200} value={record.title} ref={focus} onChange={e => onEdit({ ...record, title: e.currentTarget.value })} /></label>
      <label>Summary <textarea required rows={3} value={record.summary} onChange={e => onEdit({ ...record, summary: e.currentTarget.value })} /></label>
      {decision && <>
        <label>Status <select value={decision.status} onChange={e => onEdit({ ...decision, status: e.currentTarget.value as RecordStatus })}>
          <option value="proposed">Proposed</option><option value="accepted">Accepted</option><option value="superseded">Superseded</option>
        </select></label>
        <label>Rationale{decision.status === "accepted" ? " (required for acceptance)" : ""}
          <textarea required={decision.status === "accepted"} rows={3} value={decision.rationale} onChange={e => onEdit({ ...decision, rationale: e.currentTarget.value })} />
        </label>
        <details className="team-text-block" open={decision.alternatives.length > 0 || !!decision.supersedes || undefined}>
          <summary>Decision alternatives and predecessor</summary>
          <label>Alternatives (one per line)<textarea rows={2} value={decision.alternatives.join("\n")} onChange={e => onEdit({ ...decision, alternatives: e.currentTarget.value.split("\n") })} /></label>
          <label>Replaces an existing decision ({personal ? "exact notebook version key" : "exact shared key"})
            <input spellCheck={false} autoComplete="off" value={decision.supersedes ?? ""} onChange={e => onEdit({ ...decision, supersedes: e.currentTarget.value || null })} />
          </label>
        </details>
      </>}
      <details className="team-text-block" open={lists.some(key => record[key].some(Boolean)) || undefined}>
        <summary>Follow-ups, reported checks and references</summary>
        {lists.map(key => <label key={key}>{labels[key]}
          <textarea rows={2} spellCheck={key !== "references"} value={record[key].join("\n")}
            onChange={e => onEdit({ ...record, [key]: e.currentTarget.value.split("\n") })} />
        </label>)}
      </details>
    </fieldset>
    {hasInvalidKeys && <p className="team-muted">{personal ?
      "Use version keys from this notebook, not links or paths." : "Use exact shared: keys, not links, paths, or private citations."}</p>}
    {tooLarge && <p className="team-muted">{personal ? "Shorten the record before saving." :
      "Shorten the record or move longer material into an explicitly shared evidence copy."}</p>}
    <div className="team-actions">
      <button type="submit" className="team-button team-primary" disabled={busy || !(write || valid)}>
        {busy ? "Saving…" : write ? "Retry same save" : editor.branch ? "Save reconciliation" : "Save record"}
      </button>
      <button className="team-button" type="button" disabled={busy} onClick={onCancel}>Cancel</button>
      {editor.branch && <button className="team-button" type="button" disabled={busy} onClick={() => {
        if (editor.branch) onOpen(editor.branch.key);
      }}>Open conflict copy</button>}
    </div>
  </form>;
}

function SharedCitation({ value }: { value: string }) {
  const [message, setMessage] = useState("");
  async function copy() {
    try {
      await navigator.clipboard.writeText(value);
      setMessage("Copied");
    } catch {
      setMessage("Select the key above to copy it manually.");
    }
  }
  return <details className="team-text-block team-citation">
    <summary>Exact version key</summary>
    <Key value={value} />
    <div className="team-actions team-copy">
      <button type="button" className="team-button" onClick={() => void copy()}>
        <Copy aria-hidden="true" /> Copy citation
      </button>
      <span role="status">{message}</span>
    </div>
  </details>;
}

function Detail({ entry, effective, historical, unresolved, personal, actions, onOpen }: {
  entry: Entry; effective?: RecordStatus | null; historical: boolean; unresolved?: boolean; personal: boolean;
  actions: ReactNode; onOpen: (key: string) => void;
}) {
  const c = entry.content;
  const title = c.kind === "evidence" ? c.packet.title : c.title;
  const linked = [
    ...(entry.base ? [{ key: entry.base, label: "Base version" }] : []),
    ...(entry.resolves ? [{ key: entry.resolves, label: "Reconciled branch" }] : []),
    ...(c.kind === "decision" && c.supersedes ? [{ key: c.supersedes, label: "Predecessor decision" }] : []),
    ...(c.kind !== "evidence" ? c.references.map((key, index) => ({ key, label: `${personal ? "Notebook" : "Shared"} reference ${index + 1}` })) : []),
  ].filter(link => sharedKey.test(link.key) && link.key !== entry.key);
  return <article className="team-detail-record">
    <header className="team-record-heading">
      <h3 tabIndex={-1} data-team-detail-heading>{title}</h3>
      <p className="team-muted">{entry.author.member} · {entry.author.kind} · {entry.author.device} · {nowText(entry.created_at_ms)}</p>
      <div className="team-detail-meta">
        <span className="team-badge">{kindText[c.kind]}</span>
        {c.kind === "decision" && <span className="team-badge">Saved status: {c.status}</span>}
        {c.kind === "decision" && effective && effective !== c.status &&
          <span className="team-badge">Effective at last check: {effective}</span>}
        {historical && !entry.conflict && <span className="team-badge team-badge-warning">Historical version</span>}
        {entry.conflict && <span className="team-badge team-badge-warning">
          {unresolved === false ? "Resolved conflict" : "Conflict copy"} · not current
        </span>}
      </div>
    </header>
    {actions}
    {c.kind === "evidence" ? <>
      <p className="team-muted">Contributor-supplied copy. The server records who shared it, not whether its source or claims are authentic. Source label: {c.packet.source}</p>
      <Key value={c.packet.key} />
      <pre className="team-evidence-text">{c.packet.text}</pre>
    </> : <>
      <p className="team-body-copy">{c.summary}</p>
      {c.kind === "decision" && c.rationale && <section className="team-text-block"><h4>Rationale</h4><p>{c.rationale}</p></section>}
      {c.kind === "decision" && <TextList title="Alternatives" items={c.alternatives} />}
      <TextList title="Open follow-ups in this version" items={c.open_work} />
      <TextList title="Reported checks (not measured results)" items={c.verification} />
    </>}
    {linked.length > 0 && <section className="team-link-block">
      <h4>{personal ? "References in this notebook" : "Shared sources"}</h4>
      <ul>{linked.map((link, index) => <li key={index}>
        <button type="button" className="team-button" onClick={() => onOpen(link.key)}>
          <Link2 aria-hidden="true" /><span>{link.label}</span><Key value={link.key} />
        </button>
      </li>)}</ul>
    </section>}
    <SharedCitation key={entry.key} value={entry.key} />
  </article>;
}

function EvidenceShare({ packet, pending, busy, onCancel, onPrepare, onConfirm }: {
  packet: EvidencePreview | null; pending: boolean; busy: boolean;
  onCancel: () => void; onPrepare: (key: string) => void; onConfirm: () => void;
}) {
  const [key, setKey] = useState("");
  useEffect(() => {
    if (!pending) setKey("");
  }, [pending]);
  return packet ? <section className="team-share-review">
    <h3>Review exactly what will be shared</h3>
    <p>This copies only the packet below into <strong>{packet.packet.project_id}</strong>. It does not publish the source file, its attachments or other links. Consider any sensitive text before sharing.</p>
    <dl className="team-facts">
      <div><dt>Title</dt><dd>{packet.packet.title}</dd></div>
      <div><dt>Source</dt><dd>{packet.packet.source}</dd></div>
      <div><dt>Citation</dt><dd><Key value={packet.packet.key} /></dd></div>
      <div><dt>Review checksum</dt><dd><Key value={packet.reviewed} /></dd></div>
    </dl>
    <pre className="team-evidence-text" tabIndex={0} aria-label="Exact share packet text">{packet.packet.text}</pre>
    {pending && <Notice>The previous response did not confirm the share. Retrying sends the identical packet and operation ID.</Notice>}
    <div className="team-actions">
      <button className="team-button team-primary" disabled={busy} type="button" onClick={onConfirm}>
        <FileCheck2 aria-hidden="true" /> {busy ? "Sharing…" : pending ? "Retry same share" : "Share this exact copy"}
      </button>
      <button type="button" className="team-button" disabled={busy} onClick={onCancel}>Cancel</button>
    </div>
  </section> : <form className="team-share-review" onSubmit={event => {
    event.preventDefault();
    if (!busy && sourceKey.test(key.trim())) onPrepare(key.trim());
  }}>
    <h3>Share an exact source</h3>
    <p>Paste an exact citation from your own records for this project. Paths, URLs and linked material are not opened or shared.</p>
    <label>Evidence citation<input required autoFocus autoComplete="off" spellCheck={false} value={key} onChange={event => setKey(event.currentTarget.value)} /></label>
    <div className="team-actions">
      <button className="team-button team-primary" type="submit" disabled={!sourceKey.test(key.trim()) || busy}>Review packet</button>
      <button className="team-button" type="button" disabled={busy} onClick={onCancel}>Cancel</button>
    </div>
  </form>;
}

interface PagePin { offset: number; snapshot: string }
type ExactRead = Extract<TeamReply, { action: "read" | "read_with_context" }>;
type CheckedRead = Extract<ExactRead, { action: "read_with_context" }>;

function nextPage(page: Extract<TeamReply, { action: "list" | "history" }>): PagePin | null {
  return page.next_offset === null ? null : { offset: page.next_offset, snapshot: page.snapshot };
}

function Ledger({ api, grant, onAccessError, onDirty, personal, reviewCopy }: {
  api: TeamClient; grant: Grant; onAccessError: () => void; onDirty: (dirty: boolean) => void;
  personal: boolean; reviewCopy?: BoundNotebook["reviewCopy"];
}) {
  const [query, setQuery] = useState("");
  const [search, setSearch] = useState({ value: "", revision: 0 });
  const [rows, setRows] = useState<Summary[]>([]);
  const [nextList, setNextList] = useState<PagePin | null>(null);
  const [listBusy, setListBusy] = useState(true);
  const [selected, setSelected] = useState<Entry | null>(null);
  const [checked, setChecked] = useState<CheckedRead | null>(null);
  const [history, setHistory] = useState<Summary[]>([]);
  const [nextHistory, setNextHistory] = useState<PagePin | null>(null);
  const [historyBusy, setHistoryBusy] = useState(false);
  const [busy, setBusy] = useState(false);
  const [editor, setEditor] = useState<EditorState | null>(null);
  const [share, setShare] = useState<{ preview: EvidencePreview | null } | null>(null);
  const [copy, setCopy] = useState<TeamRecord | null>(null);
  const [write, setWrite] = useState<WriteAction | null>(null);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");
  const [showHistory, setShowHistory] = useState(false);
  const alive = useRef(true);
  const listTurn = useRef(0);
  const viewTurn = useRef(0);
  const historyPin = useRef<string | null>(null);
  const details = useRef<HTMLDivElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const apiRef = useRef(api);
  apiRef.current = api;
  const dirty = Boolean(editor?.changed || write || copy);
  const focused = Boolean(selected || editor || share || copy || busy);
  const canEdit = grant.role === "editor";

  const call = useCallback(async (action: TeamAction): Promise<TeamReply> => {
    try {
      const result = await apiRef.current.request(grant, action);
      if (!matchesTeamReply(result, grant, action)) throw new Error("The shared response did not match this project and operation.");
      return result;
    } catch (issue) {
      if (alive.current && issue instanceof TeamAccessError) onAccessError();
      throw issue;
    }
  }, [grant, onAccessError]);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      listTurn.current++;
      viewTurn.current++;
    };
  }, []);
  useLayoutEffect(() => onDirty(dirty), [dirty, onDirty]);
  useEffect(() => {
    const turn = ++listTurn.current;
    setListBusy(true);
    setRows([]);
    setNextList(null);
    void call({ action: "list", query: search.value || null, offset: 0 }).then(page => {
      if (alive.current && turn === listTurn.current && page.action === "list") {
        setRows(page.items);
        setNextList(nextPage(page));
      }
    }).catch(issue => {
      if (alive.current && turn === listTurn.current && !(issue instanceof TeamAccessError)) setError(showError(issue));
    }).finally(() => {
      if (alive.current && turn === listTurn.current) setListBusy(false);
    });
  }, [call, search]);

  function refresh(value = search.value) {
    setSearch(previous => ({ value, revision: previous.revision + 1 }));
  }

  async function loadMoreList() {
    if (nextList === null || listBusy) return;
    const turn = ++listTurn.current;
    setListBusy(true);
    setError("");
    try {
      const page = await call({ action: "list", query: search.value || null, ...nextList });
      if (!alive.current || turn !== listTurn.current || page.action !== "list") return;
      if (page.items.some(item => rows.some(row => row.record_id === item.record_id))) {
        throw new Error("The list moved while you were reading. Refresh the list before continuing.");
      }
      setRows([...rows, ...page.items]);
      setNextList(nextPage(page));
    } catch (issue) {
      if (alive.current && turn === listTurn.current && !(issue instanceof TeamAccessError)) {
        setNextList(null);
        setError("Could not verify the next page. Refresh shared records before continuing.");
      }
    } finally {
      if (alive.current && turn === listTurn.current) setListBusy(false);
    }
  }

  function allowChange() {
    if (busy) return false;
    if (write) return window.confirm("The last response did not confirm the save. Discard this retry and leave the draft?");
    return !editor?.changed && !copy || window.confirm("Discard your unsaved edits?");
  }

  function changeView(next: () => void) {
    if (!allowChange()) return false;
    viewTurn.current++;
    setEditor(null);
    setShare(null);
    setCopy(null);
    setWrite(null);
    setStatus("");
    setError("");
    setHistoryBusy(false);
    next();
    return true;
  }

  async function readHistory(entry: Entry, cursor: PagePin | null, turn: number, existing: Summary[] = []) {
    setHistoryBusy(true);
    try {
      const page = await call({ action: "history", record_id: entry.record_id, ...(cursor ?? { offset: 0 }) });
      if (alive.current && turn === viewTurn.current && page.action === "history") {
        if (page.items.some(item => existing.some(row => row.key === item.key))) {
          throw new Error("Version history moved. Refresh it before continuing.");
        }
        historyPin.current = page.snapshot;
        setHistory([...existing, ...page.items]);
        setNextHistory(nextPage(page));
      }
    } catch (issue) {
      if (alive.current && turn === viewTurn.current && !(issue instanceof TeamAccessError)) {
        if (cursor) setNextHistory(null);
        setError(cursor ? "Could not verify the next version page. Refresh history before continuing." : showError(issue));
      }
    } finally {
      if (alive.current && turn === viewTurn.current) setHistoryBusy(false);
    }
  }

  function display(entry: Entry, turn: number, keepHistoryOpen = false, context: CheckedRead | null = null) {
    setSelected(entry);
    setChecked(context);
    historyPin.current = null;
    setHistory([]);
    setNextHistory(null);
    setShowHistory(keepHistoryOpen || entry.conflict);
    void readHistory(entry, null, turn);
    requestAnimationFrame(() => {
      if (turn !== viewTurn.current) return;
      const title = details.current?.querySelector<HTMLElement>("[data-team-detail-heading]");
      title?.focus({ preventScroll: true });
      // Respect each pane's scroll boundary as well as the window. Opening
      // long records should always reveal their title, not a prior scroll position.
      const bounds = title?.getBoundingClientRect();
      const pane = details.current?.closest<HTMLElement>(".team-detail");
      const paneBounds = pane?.getBoundingClientRect();
      if (bounds && paneBounds && (bounds.top < Math.max(0, paneBounds.top) || bounds.bottom > Math.min(window.innerHeight, paneBounds.bottom))) {
        pane?.scrollTo(0, 0);
        title?.scrollIntoView({ block: "nearest" });
      }
    });
  }

  async function exactRead(key: string, turn: number): Promise<ExactRead> {
    let result: TeamReply;
    try {
      result = await call({ action: "read_with_context", key });
    } catch (issue) {
      // Earlier receivers reject the new operation with 422. Only retry
      // an exact read of the same key under the same grant, never a search.
      if (!(issue instanceof TeamRejectedError) || !alive.current || turn !== viewTurn.current) throw issue;
      result = await call({ action: "read", key });
    }
    if (result.action !== "read" && result.action !== "read_with_context") throw new Error(unavailable);
    return result;
  }

  function open(key: string) {
    if (!sharedKey.test(key)) return;
    const keep = showHistory;
    if (!changeView(() => {
      setBusy(true);
      if (selected?.key !== key) {
        setSelected(null);
        setChecked(null);
        setHistory([]);
        setNextHistory(null);
      }
    })) return;
    const turn = viewTurn.current;
    void exactRead(key, turn).then(result => {
      if (!alive.current || turn !== viewTurn.current) return;
      display(result.entry, turn, keep, result.action === "read_with_context" ? result : null);
      if (result.action === "read") setStatus("This server only returned the saved version. Check its history for later changes.");
    }).catch(issue => {
      if (alive.current && turn === viewTurn.current && !(issue instanceof TeamAccessError)) {
        setError(issue instanceof TeamRejectedError ? (personal ? "That citation is not available in this notebook." :
          "That citation is not available in this shared project.") : showError(issue));
      }
    }).finally(() => {
      if (alive.current && turn === viewTurn.current) setBusy(false);
    });
    return true;
  }

  function refreshView(value = search.value) {
    setError("");
    refresh(value);
    // Refresh the open version too: a newer acceptance can retire a saved
    // approval without modifying that edition's key. Never replace a draft.
    if (selected && !editor && !share && !copy && !busy) open(selected.key);
  }

  function submitSearch(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    const value = query.trim();
    if (sharedKey.test(value)) {
      if (open(value)) setQuery(search.value);
    } else if (/^(shared|event|record|git|section|original):/i.test(value)) {
      // Never send a personal source key as a free-text search.
      setError(personal ? "Use a version key from this notebook, or search for words." :
        "Use a shared: citation from this project, or search for words.");
    } else {
      refreshView(value);
    }
  }

  function writeNew(action: WriteAction) {
    if (!canEdit || busy) return;
    const turn = ++viewTurn.current;
    setWrite(action);
    setBusy(true);
    setError("");
    setStatus("");
    void call(action).then(response => {
      if (!alive.current || turn !== viewTurn.current || response.action !== "written") return;
      setEditor(null);
      setShare(null);
      setWrite(null);
      setStatus(response.entry.conflict ?
        "Saved as a conflict copy. Another version is current; your edits are preserved." :
        response.replayed ? "The original save was confirmed. No duplicate was created." :
          response.entry.content.kind === "evidence" ? "The reviewed evidence copy was shared." : "Saved a new version.");
      refresh();
      display(response.entry, turn, response.entry.conflict);
    }).catch(issue => {
      if (alive.current && turn === viewTurn.current && !(issue instanceof TeamAccessError)) {
        if (issue instanceof TeamRejectedError) setWrite(null);
        setError(showError(issue));
      }
    }).finally(() => {
      if (alive.current && turn === viewTurn.current) setBusy(false);
    });
  }

  function save() {
    if (!editor) return;
    try {
      writeNew(write ?? { action: "write", operation_id: nonce(), content: asDraft(editor.record),
        base: editor.base, resolves: editor.branch?.key ?? null, reviewed: null });
    } catch {
      setError("Could not create an operation ID. This client cannot save securely here.");
    }
  }

  async function prepare(key: string) {
    const action = api.prepareEvidence;
    if (!action || !canEdit || busy) return;
    const turn = ++viewTurn.current;
    setBusy(true);
    setError("");
    try {
      const preview = await action(grant, key);
      if (!alive.current || turn !== viewTurn.current) return;
      if (!preview || preview.packet.key !== key || preview.packet.project_id !== grant.project_id ||
        !/^[0-9a-f]{64}$/.test(preview.reviewed) || !preview.packet.title || !preview.packet.source ||
        typeof preview.packet.text !== "string") {
        throw new Error("The preview did not match the project and source you selected. Nothing was shared.");
      }
      setShare({ preview });
    } catch (issue) {
      if (!alive.current || turn !== viewTurn.current) return;
      if (issue instanceof TeamAccessError) onAccessError();
      else setError(showError(issue));
    } finally {
      if (alive.current && turn === viewTurn.current) setBusy(false);
    }
  }

  function confirmShare() {
    const preview = share?.preview;
    if (!preview || !canEdit) return;
    try {
      writeNew(write ?? { action: "write", operation_id: nonce(), content: { kind: "evidence", packet: preview.packet },
        reviewed: preview.reviewed, resolves: null, base: null });
    } catch {
      setError("Could not create an operation ID. This client cannot share securely here.");
    }
  }

  async function reconcile() {
    if (!selected || !canEdit || busy || historyBusy || selected.content.kind === "evidence") return;
    const branch = selected;
    const turn = ++viewTurn.current;
    setBusy(true);
    setError("");
    try {
      // Ask about these exact versions, not the first N pages. Writes also
      // recheck both parents atomically in case someone else resolves first.
      const fresh = await exactRead(branch.key, turn);
      if (!alive.current || turn !== viewTurn.current) return;
      if (fresh.action === "read_with_context") {
        setChecked(fresh);
      } else {
        // Older receivers can still verify the entire snapshot through
        // its first page, even if the selected branch was on a later one.
        const page = await call({ action: "history", record_id: branch.record_id, offset: 0 });
        if (!alive.current || turn !== viewTurn.current) return;
        if (page.action !== "history" || page.snapshot !== historyPin.current) {
          throw new Error("The shared history changed. Refresh history before reconciling.");
        }
      }
      const current = fresh.action === "read_with_context" ? fresh.current : latest;
      const pending = fresh.action === "read_with_context" ? fresh.unresolved : unresolved;
      if (!current || !pending || current.record_id !== branch.record_id || !fresh.entry.conflict) {
        throw new Error("This conflict is no longer available for reconciliation. Refresh its history.");
      }
      const result = await call({ action: "read", key: current.key });
      if (!alive.current || turn !== viewTurn.current || result.action !== "read") return;
      const record = copyRecord(result.entry);
      if (!record || record.kind !== branch.content.kind || result.entry.record_id !== branch.record_id) {
        throw new Error("The current version did not match the conflict's record.");
      }
      setEditor({ record, base: result.entry.key, branch, changed: false });
    } catch (issue) {
      if (alive.current && turn === viewTurn.current && !(issue instanceof TeamAccessError)) setError(showError(issue));
    } finally {
      if (alive.current && turn === viewTurn.current) setBusy(false);
    }
  }

  function newRecord(kind: TeamRecord["kind"]) {
    changeView(() => {
      const blank = fields();
      const record = kind === "decision" ? blank :
        { kind, title: "", summary: "", references: [], verification: [], open_work: [] } as const;
      setEditor({ record: { ...record, references: [], verification: [], open_work: [] }, base: null, branch: null, changed: false });
    });
  }

  const latest = checked?.current ?? history.find(row => !row.conflict);
  const picked = history.find(row => row.key === selected?.key);
  const unresolved = checked?.unresolved ?? (picked?.conflict ? picked.unresolved > 0 : undefined);
  const title = selected?.content.kind === "evidence" ? selected.content.packet.title : selected?.content.title;
  const effective = checked && checked.current.key === selected?.key ?
    checked.current.status : rows.find(row => row.key === selected?.key)?.status;
  const mobile = focused ? "detail" : "list";
  const recordScope = personal ? "private" : "shared";
  return <>
    {error && <Notice error>{error}</Notice>}
    {status && <Notice>{status}</Notice>}
    <div className="team-columns" data-team-view={mobile}>
      <section className="team-index" aria-label={personal ? "Private records" : "Project records"}>
        <div className="team-index-tools">
        <div className="team-index-heading">
          <h2>Records</h2>
          <button className="team-button team-quiet team-refresh" type="button" disabled={busy || listBusy || !!copy}
            onClick={() => refreshView()} aria-label="Refresh" title="Refresh records"><RefreshCw aria-hidden="true" /></button>
        </div>
        <form className="team-search" onSubmit={submitSearch}>
          <label className="team-sr-only" htmlFor={`team-search-${grant.grant_id}`}>Find {recordScope} records or open an exact version key</label>
          <input ref={searchInput} id={`team-search-${grant.grant_id}`} type="search" placeholder={personal ? "Search private records" : "Search or paste shared: key"} autoComplete="off" spellCheck={false} maxLength={512} value={query} onChange={e => setQuery(e.currentTarget.value)} />
          <button type="submit" className="team-button" disabled={busy || !!copy} aria-label={`Find ${recordScope} records`}><Search aria-hidden="true" /></button>
        </form>
        {canEdit && !copy && <div className="team-actions team-create">
          <button type="button" className="team-button team-primary" onClick={() => newRecord("decision")} disabled={busy}><Plus aria-hidden="true" /> Decision</button>
          <button type="button" className="team-button" onClick={() => newRecord("iteration")} disabled={busy}><Plus aria-hidden="true" /> Iteration</button>
          {api.prepareEvidence && <button type="button" className="team-button" disabled={busy}
            onClick={() => changeView(() => setShare({ preview: null }))}><Link2 aria-hidden="true" /> Share evidence</button>}
        </div>}
        </div>
        {listBusy && <p className="team-muted" role="status">Loading {recordScope} records…</p>}
        {!listBusy && rows.length === 0 && <p className="team-empty">{search.value
          ? `No ${recordScope} records match this search.`
          : canEdit ? "No records yet. Start with a decision or iteration." : "No records have been shared here yet."}</p>}
        {rows.length > 0 && <div inert={!!copy}><RecordList rows={rows} onOpen={open} selected={selected?.key} /></div>}
        {nextList !== null && <div className="team-actions team-list-actions">
          <button className="team-button" type="button" disabled={listBusy} onClick={() => void loadMoreList()}>Load more</button>
        </div>}
      </section>
      <section className="team-detail" aria-label={title ?? (personal ? "Private record detail" : "Shared record detail")}>
        {focused && !copy && <button type="button" className="team-button team-back team-quiet" onClick={() => {
          if (changeView(() => { setSelected(null); setHistory([]); setShowHistory(false); })) requestAnimationFrame(() => searchInput.current?.focus());
        }} disabled={busy}><ArrowLeft aria-hidden="true" /> Back to records</button>}
        <div className="team-detail-content" ref={details} aria-busy={busy}>
          {copy && reviewCopy ? reviewCopy(copy, () => {
            setCopy(null);
            requestAnimationFrame(() => details.current?.querySelector<HTMLButtonElement>("[data-review-copy]")?.focus());
          }) : share ? <EvidenceShare packet={share.preview} pending={!!write} busy={busy} onPrepare={key => void prepare(key)}
            onConfirm={confirmShare} onCancel={() => changeView(() => {})} /> :
            editor ? <RecordEditor editor={editor} busy={busy} write={write} personal={personal} onOpen={open}
              onEdit={record => setEditor({ ...editor, record, changed: true })} onSave={save} onCancel={() => changeView(() => {})} /> :
              selected ? <>
                <Detail entry={selected} effective={effective} historical={!!latest && selected.key !== latest.key} personal={personal}
                  unresolved={unresolved} onOpen={open} actions={<div className="team-actions team-version-actions">
                  {canEdit && selected.content.kind !== "evidence" && selected.key === latest?.key &&
                    <button className="team-button team-primary" type="button" disabled={busy} onClick={() => {
                      const record = copyRecord(selected);
                      if (record) changeView(() => setEditor({ record, base: selected.key, branch: null, changed: false }));
                    }}>Edit current version</button>}
                  {canEdit && unresolved && <button className="team-button team-primary" type="button" disabled={busy || historyBusy}
                    onClick={() => void reconcile()}><GitBranch aria-hidden="true" /> Reconcile conflict</button>}
                  {latest && selected.key !== latest.key && <button className="team-button" type="button" disabled={busy}
                    onClick={() => open(latest.key)}>Open current version</button>}
                  {reviewCopy && selected.content.kind !== "evidence" &&
                    <button className="team-button" type="button" data-review-copy disabled={busy}
                      onClick={() => {
                        const record = copyRecord(selected);
                        if (record) changeView(() => setCopy(record));
                      }}><Share2 aria-hidden="true" /> Review &amp; share a copy</button>}
                  <button className="team-button team-quiet" type="button" aria-expanded={showHistory} onClick={() => {
                    if (showHistory) { setShowHistory(false); return; }
                    setShowHistory(true);
                    requestAnimationFrame(() => {
                      const list = details.current?.querySelector<HTMLElement>("[data-team-history-heading]");
                      list?.focus({ preventScroll: true });
                      list?.scrollIntoView({ block: "nearest" });
                    });
                  }}>
                    <GitBranch aria-hidden="true" /> {showHistory ? "Hide version history" : "Show version history"}
                  </button>
                </div>} />
                {showHistory && <section className="team-history" aria-label="Version history">
                  <h4 tabIndex={-1} data-team-history-heading>Version history</h4>
                  <p className="team-muted">Statuses here reflect what the contributor saved at that version, not which decisions are in effect now.</p>
                  {historyBusy && <p className="team-muted" role="status">Loading versions…</p>}
                  <RecordList rows={history} selected={selected.key} onOpen={open} history />
                  <div className="team-actions">
                    {nextHistory !== null && <button type="button" className="team-button" disabled={historyBusy || busy}
                      onClick={() => void readHistory(selected, nextHistory, viewTurn.current, history)}>More versions</button>}
                    <button type="button" className="team-button team-quiet" disabled={historyBusy || busy}
                      onClick={() => open(selected.key)}>Refresh history</button>
                  </div>
                </section>}
              </> : <div className="team-placeholder">
                <BookOpenText aria-hidden="true" />
                <h3>{busy ? "Opening version…" : personal ? "Open a private record" : "Open a shared record"}</h3>
                <p>Inspect a decision, follow a citation, or read the original version behind a correction.</p>
              </div>}
        </div>
      </section>
    </div>
  </>;
}
