import { ArrowLeft, ArrowRight, BookLock, ChevronDown, ChevronRight, Copy, FolderKanban, Laptop, LockKeyhole,
  LogOut, PanelLeft, RefreshCw, ShieldCheck, UserRound } from "lucide-react";
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { accountLogin, accountLogout, AccountChanged, AccountDenied, boundNotebook, canInspect, checkAccount, controlAccount } from "./account-client";
import type { ControlOperation, Dashboard, Invitation, SessionInfo } from "./account-client";
import { AccountNotice, AdminConsole, MyDevices, ProjectPermissions, roleLabel } from "./account-controls";
import type { AdminView } from "./account-controls";
import { ReviewNotebookCopy } from "./account-copy";
import { browserTeamClient } from "./team-client";
import { TeamPanel } from "./team-panel";
import "./account.css";

type View = { kind: "personal" } | { kind: "project"; id: string } |
  { kind: "permissions"; id: string; fromAdmin: boolean } | { kind: "admin"; tab: AdminView } |
  { kind: "devices"; project?: string };
type DisplaySession = SessionInfo & { inspected?: string };

function withoutInspection(status: DisplaySession): DisplaySession {
  const session = status.session;
  return { ...status, inspected: undefined, session: session ?
    { ...session, projects: session.projects.map(p => ({ ...p, access: null })), people: session.admin ? session.people : [] } : null };
}

function AccountIdentifier({ id }: { id: string }) {
  const [message, setMessage] = useState("");
  return <details className="account-id" onBlur={event => {
    if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget)) event.currentTarget.open = false;
  }} onKeyDown={event => {
    if (event.key !== "Escape" || !event.currentTarget.open) return;
    event.preventDefault();
    event.currentTarget.open = false;
    event.currentTarget.querySelector("summary")?.focus();
  }}>
    <summary>Account ID</summary>
    <div className="account-id-body">
      <p className="team-muted">Share this identifier with a project manager if they need to distinguish your account from others with the same name.</p>
      <code className="team-key">{id}</code>
      <button className="team-button" type="button" onClick={() => {
        const manual = () => setMessage("Clipboard unavailable. Select the ID above to copy it.");
        if (!navigator.clipboard) manual(); else void navigator.clipboard.writeText(id).then(() => setMessage("Account ID copied.")).catch(manual);
      }}><Copy aria-hidden="true" /> Copy account ID</button>
      <span role="status">{message}</span>
    </div>
  </details>;
}

function SignIn({ label, expired }: { label: string; expired: boolean }) {
  const [invitation, setInvitation] = useState(false);
  const [launching, setLaunching] = useState(false);
  const [failed, setFailed] = useState(() => location.hash === "#sign-in-failed");
  const [error, setError] = useState("");
  const active = useRef(true);
  const locked = useRef(false);
  useEffect(() => {
    active.current = true;
    if (location.hash === "#sign-in-failed") history.replaceState(null, "", "/");
    const reset = () => {
      locked.current = false;
      setLaunching(false);
    };
    window.addEventListener("pageshow", reset);
    return () => { active.current = false; window.removeEventListener("pageshow", reset); };
  }, []);

  async function begin() {
    if (locked.current) return;
    locked.current = true;
    setLaunching(true);
    setFailed(false);
    setError("");
    try {
      const url = await accountLogin();
      if (active.current) location.assign(url);
    } catch (issue) {
      if (active.current) {
        setError(issue instanceof Error && issue.constructor === Error ? issue.message : "Could not start sign-in.");
        locked.current = false;
        setLaunching(false);
      }
    }
  }

  if (invitation) return <>
    <div className="account-invite-back">
      <button className="team-button team-quiet" type="button" onClick={() => setInvitation(false)}>
        <ArrowLeft aria-hidden="true" /> Back to account sign-in
      </button>
    </div>
    <TeamPanel api={browserTeamClient} />
  </>;

  return <section className="account-sign-in" aria-labelledby="team-sign-in-title">
    <div className="account-sign-gate">
      <h1 id="team-sign-in-title">Sign in to your workspace</h1>
      <p className="account-sign-summary">Use the identity provider configured by your organization. Your membership and notebooks will be here when you return.</p>
      {failed && <AccountNotice error>Sign-in did not complete. Try again or contact your workspace administrator.</AccountNotice>}
      {expired && !failed && <AccountNotice>Your previous session ended. Sign in again to reopen your projects.</AccountNotice>}
      {error && <AccountNotice error>{error}</AccountNotice>}
      <button className="team-button team-primary" type="button" disabled={launching} onClick={() => void begin()}>
        {launching ? "Opening sign-in…" : `Continue with ${label}`} <ArrowRight aria-hidden="true" />
      </button>
      <div className="account-invite-choice">
        <p>Have a one-time project code instead?</p>
        <button className="team-button team-quiet" type="button" disabled={launching} onClick={() => setInvitation(true)}>Use an invitation</button>
      </div>
    </div>
    <aside className="account-sign-note" aria-labelledby="sign-in-scope">
      <h2 id="sign-in-scope">Know what connects</h2>
      <dl>
        <div>
          <dt><LockKeyhole aria-hidden="true" /> Your files stay where they are</dt>
          <dd>Sign-in does not upload local files or activity.</dd>
        </div>
        <div>
          <dt><FolderKanban aria-hidden="true" /> Project access is assigned</dt>
          <dd>You only see the shared projects you’re allowed to open.</dd>
        </div>
        <div>
          <dt><Laptop aria-hidden="true" /> Connect a device separately</dt>
          <dd>After signing in, use My devices to connect a desktop or CLI to a shared project.</dd>
        </div>
      </dl>
    </aside>
  </section>;
}

function AccountWorkspace({ session, inspected, inspect, refresh, apply, signOut }: {
  session: Dashboard; refresh: (conceal?: boolean) => Promise<void>;
  inspected?: string; inspect: (id?: string) => void;
  apply: (next: Dashboard, project?: string) => boolean; signOut: () => void;
}) {
  const [view, setView] = useState<View>({ kind: "personal" });
  const [draft, setDraft] = useState<{ key: string; dirty: boolean } | null>(null);
  const [receipt, setReceipt] = useState<Invitation | null>(null);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState("");
  const [message, setMessage] = useState("");
  const [navigationOpen, setNavigationOpen] = useState(false);
  const navigationId = useId();
  const navigationToggle = useRef<HTMLButtonElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const active = useRef(true);
  const writing = useRef(false);
  useEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);

  const project = "id" in view ? session.projects.find(p => p.id === view.id) : undefined;
  const inspectAllowed = project && canInspect(session, project);
  const selected = view.kind === "personal" ? session.personal : view.kind === "project" ? project?.grant : null;
  const client = useMemo(() => selected ? boundNotebook(session.session_id, selected) : null, [session.session_id, selected]);
  // Changing a role or identity invalidates any editor bound to the old grant.
  const notebookKey = selected ? JSON.stringify(selected) : "";
  const onDirty = useCallback((dirty: boolean) => setDraft({ key: notebookKey, dirty }), [notebookKey]);
  const onDenied = useCallback(() => { void refresh(true); }, [refresh]);
  const dirty = draft?.key === notebookKey && draft.dirty;
  const members = session.projects.filter(p => p.grant);
  const pendingReceipt = (invitation: Invitation) => {
    if (invitation.offer.expires_at_ms <= Date.now()) return false;
    const matches = (id: string) => id === invitation.offer.grant.grant_id;
    return view.kind === "devices" ?
      session.devices.some(d => d.state === "pending" && matches(d.grant.grant_id)) :
      view.kind === "permissions" && session.projects.some(p => p.id === view.id && p.role === "manager" &&
        inspected === p.id &&
        p.access?.devices.some(d => d.state === "pending" && matches(d.grant.grant_id)));
  };
  const visibleReceipt = receipt && pendingReceipt(receipt) ? receipt : null;

  useEffect(() => {
    // While waiting for the same project's detailed snapshot, keep a
    // receipt in memory but never display it without a matching pending grant.
    if (receipt && !visibleReceipt && (view.kind !== "permissions" || inspected === view.id)) setReceipt(null);
  }, [receipt, visibleReceipt, view, inspected]);

  function navigate(next: View) {
    if (writing.current || (dirty && !window.confirm("Leave this space and discard the unsaved draft?"))) return;
    inspect(next.kind === "permissions" ? next.id : undefined);
    setView(next);
    setNavigationOpen(false);
    setReceipt(null);
    setFailure("");
    setMessage("");
    requestAnimationFrame(() => {
      window.scrollTo(0, 0);
      body.current?.scrollTo(0, 0);
      body.current?.querySelector<HTMLElement>("[data-account-heading]")?.focus({ preventScroll: true });
    });
  }

  function closeNavigation() {
    setNavigationOpen(false);
    navigationToggle.current?.focus();
  }

  async function run(operation: ControlOperation): Promise<boolean> {
    if (writing.current) return false;
    writing.current = true;
    setPending(true);
    setFailure("");
    setMessage("");
    const detail = view.kind === "permissions" ? view.id : undefined;
    try {
      const next = await controlAccount(session, operation, detail);
      if (!active.current || !apply(next.session, detail)) return false;
      setReceipt(next.invitation ?? null);
      setMessage(operation.command === "backup" ? "Backup completed. Check storage status for the latest run." :
        operation.command === "verify_backup" ? "Restore point verified against its receipt." :
        operation.command === "connect" ? "Device code issued. Use the one-time receipt below." :
        operation.command === "invite" ? "Invitation issued. Review the one-time receipt below." : "Change applied.");
      return true;
    } catch (issue) {
      if (!active.current) return false;
      setFailure(issue instanceof AccountChanged || issue instanceof AccountDenied ||
        (issue instanceof Error && issue.constructor === Error) ? issue.message :
        "The workspace did not confirm the change. Review the current settings before retrying.");
      await refresh(issue instanceof AccountDenied);
      return false;
    } finally {
      writing.current = false;
      if (active.current) setPending(false);
    }
  }

  const locationLabel = view.kind === "personal" ? "My workspace" : view.kind === "devices" ? "My devices" :
    view.kind === "admin" || (view.kind === "permissions" && view.fromAdmin) ? "Administration" :
      project?.name ?? "Project unavailable";
  return <div className="account-workspace" onKeyDown={event => {
    if (event.key === "Escape" && !event.defaultPrevented && navigationOpen && navigationToggle.current?.getClientRects().length) {
      event.preventDefault();
      closeNavigation();
    }
  }}>
    <div className="account-mobile-nav">
      <button type="button" className="account-mobile-toggle" ref={navigationToggle}
        aria-expanded={navigationOpen} aria-controls={navigationId} aria-label={`${locationLabel}: workspace navigation`}
        onClick={() => setNavigationOpen(open => !open)}>
        <PanelLeft aria-hidden="true" /><span>{locationLabel}</span><ChevronDown aria-hidden="true" />
      </button>
    </div>
    <aside id={navigationId} className="account-sidebar" data-mobile-open={navigationOpen}>
      <nav aria-label="Knowledge spaces">
        <div className="account-side-group">
          <p className="account-side-label">Personal</p>
          <button type="button" className="account-nav" aria-current={view.kind === "personal" ? "page" : undefined}
            onClick={() => view.kind === "personal" ? closeNavigation() : navigate({ kind: "personal" })} disabled={pending}>
            <BookLock aria-hidden="true" /> <span>My workspace</span>
          </button>
          <button type="button" className="account-nav" aria-current={view.kind === "devices" ? "page" : undefined}
            onClick={() => view.kind === "devices" ? closeNavigation() : navigate({ kind: "devices" })} disabled={pending}>
            <Laptop aria-hidden="true" /> <span>My devices</span>
          </button>
        </div>
        <div className="account-side-group">
          <p className="account-side-label">Shared projects</p>
          {members.length === 0 && <p className="account-side-empty">No projects assigned</p>}
          {members.map(p => <button type="button" className="account-nav" key={p.id} disabled={pending}
            aria-current={(view.kind === "project" || (view.kind === "permissions" && !view.fromAdmin)) && p.id === view.id ? "page" : undefined}
            onClick={() => view.kind === "project" && view.id === p.id ? closeNavigation() : navigate({ kind: "project", id: p.id })}>
            <FolderKanban aria-hidden="true" /><span>{p.name}</span><ChevronRight className="account-nav-end" aria-hidden="true" />
          </button>)}
        </div>
        {session.admin && <div className="account-side-group">
          <p className="account-side-label">Server</p>
          <button className="account-nav" type="button" disabled={pending}
            aria-current={view.kind === "admin" || (view.kind === "permissions" && view.fromAdmin) ? "page" : undefined}
            onClick={() => view.kind === "admin" ? closeNavigation() : navigate({ kind: "admin", tab: "people" })}>
            <ShieldCheck aria-hidden="true" /> <span>Administration</span>
          </button>
        </div>}
      </nav>
      <div className="account-user">
        <div className="account-user-summary">
          <UserRound size={16} aria-hidden="true" />
          <div><strong>{session.me.name}</strong><small>{session.me.admin ? "Administrator" : "Member"} · {session.workspace_id}</small></div>
        </div>
        <button className="team-button team-quiet" type="button" disabled={pending} onClick={() => {
          if (!dirty || window.confirm("Sign out and discard your unsaved draft?")) signOut();
        }}><LogOut aria-hidden="true" /> Sign out</button>
      </div>
    </aside>
    <div className="account-content" ref={body}>
      {(failure || message || pending) && <div className="account-messages">
        {failure && <AccountNotice error>{failure}</AccountNotice>}
        {message && <AccountNotice>{message}</AccountNotice>}
        {pending && !failure && !message && <AccountNotice>Waiting for the workspace…</AccountNotice>}
      </div>}
      {view.kind === "admin" && <div className="account-page">
        <AdminConsole session={session} view={view.tab} change={tab => navigate({ kind: "admin", tab })}
          openProject={id => navigate({ kind: "permissions", id, fromAdmin: true })} pending={pending} run={run} onDenied={onDenied} />
      </div>}
      {view.kind === "devices" && <div className="account-page">
        <MyDevices key={view.project ?? "all"} session={session} initialProject={view.project} run={run}
          pending={pending} receipt={visibleReceipt} dismissReceipt={() => setReceipt(null)} />
      </div>}
      {view.kind === "permissions" && <div className="account-page account-stack">
        <div className="team-actions">
          <button className="team-button team-quiet" type="button" disabled={pending}
            onClick={() => navigate(view.fromAdmin ? { kind: "admin", tab: "projects" } : { kind: "project", id: view.id })}>
            <ArrowLeft aria-hidden="true" /> {view.fromAdmin ? "Back to administration" : "Back to notebook"}
          </button>
        </div>
        <header className="account-page-header">
          <h1 tabIndex={-1} data-account-heading>Project access</h1>
          <p className="account-page-description">{project?.name ?? "Project unavailable"}
            {project && <> <span aria-hidden="true">·</span> <code>{project.id}</code></>}</p>
        </header>
        {project?.access && inspected === view.id ? <ProjectPermissions key={project.id} session={session} project={project}
          run={run} pending={pending} receipt={visibleReceipt} dismissReceipt={() => setReceipt(null)} /> :
          inspectAllowed && inspected !== view.id ? <AccountNotice>Loading project access…</AccountNotice> :
          inspectAllowed ? <AccountNotice error>Could not open this project’s access settings. <button className="team-button"
            type="button" onClick={() => void refresh()}>Check project access</button></AccountNotice> :
          <AccountNotice>You no longer manage this project.</AccountNotice>}
      </div>}
      {(view.kind === "personal" || view.kind === "project") && (client && selected ? <>
        <TeamPanel key={notebookKey} api={client} onDirtyChange={onDirty} toolbar={
          view.kind === "personal" ? <AccountIdentifier id={session.me.id} /> : project && <>
            <button className="team-button team-quiet" type="button" onClick={() => navigate({ kind: "devices", project: project.id })}>
              <Laptop aria-hidden="true" /> Connect my device
            </button>
            {inspectAllowed && <button className="team-button" type="button" onClick={() => navigate({ kind: "permissions", id: project.id, fromAdmin: false })}>
              <ShieldCheck aria-hidden="true" /> Manage access
            </button>}
          </>
        } notebook={view.kind === "personal" ? {
          name: "My workspace", role: "Private", private: true, lease: selected, onAccessLost: onDenied,
          reviewCopy: (source, close) => <ReviewNotebookCopy source={source} projects={members}
            sessionId={session.session_id} close={close} onDenied={onDenied} />,
        } : {
          name: project?.name ?? "Shared project", role: project?.role ? roleLabel(project.role) : "Access ended",
          lease: selected, onAccessLost: onDenied,
        }} />
      </> : <div className="account-page"><AccountNotice error>Access to this project ended. Its records are hidden.</AccountNotice></div>)}
    </div>
  </div>;
}

export function AccountEntry() {
  const [status, setStatus] = useState<DisplaySession | null>(null);
  const [issue, setIssue] = useState("");
  const [expired, setExpired] = useState(false);
  const [out, setOut] = useState<"working" | "uncertain" | null>(null);
  const current = useRef<DisplaySession | null>(null);
  const inspection = useRef<string | undefined>(undefined);
  const active = useRef(true);
  const check = useRef<AbortController | null>(null);
  const sequence = useRef(0);
  const guard = useRef<HTMLDivElement>(null);
  const hold = useRef(false);
  const loggingOut = useRef<string | null>(null);
  const setLock = useCallback((locked: boolean) => {
    if (guard.current) {
      guard.current.inert = locked;
      guard.current.classList.toggle("account-concealed", locked);
    }
  }, []);

  const refresh = useCallback(async (conceal = true) => {
    if (hold.current) return;
    const request = ++sequence.current;
    const requestedProject = inspection.current;
    check.current?.abort();
    const controller = new AbortController();
    check.current = controller;
    if (conceal) setLock(true);
    try {
      const next = await checkAccount({ signal: controller.signal, allowLegacy: current.current === null, project: requestedProject });
      if (!active.current || sequence.current !== request || hold.current || inspection.current !== requestedProject) return;
      const previous = current.current?.session;
      if (previous && !next.session && next.enabled) setExpired(true);
      // A refresh begun before a confirmed mutation must not replace it.
      if (!previous || !next.session || next.session.session_id !== previous.session_id || next.session.version >= previous.version) {
        // Keep the old DOM concealed until React has committed the new grant
        // or sign-in page, even when the status check was a background poll.
        if (previous) setLock(true);
        const sameAccount = previous?.session_id === next.session?.session_id;
        if (!sameAccount) inspection.current = undefined;
        const display: DisplaySession = requestedProject && !sameAccount ? withoutInspection(next) :
          { ...next, inspected: sameAccount ? requestedProject : undefined };
        current.current = display;
        setStatus(display);
      } else if (document.visibilityState !== "hidden") {
        setLock(false);
      }
      setIssue("");
    } catch {
      if (!active.current || sequence.current !== request || hold.current) return;
      setIssue("Could not verify workspace access. Check your connection and try again.");
      setLock(true);
      return;
    } finally {
      if (check.current === controller) check.current = null;
    }
  }, [setLock]);

  const inspect = useCallback((project?: string) => {
    if (inspection.current === project) return;
    inspection.current = project;
    if (current.current?.inspected !== undefined) {
      const summary = withoutInspection(current.current);
      current.current = summary;
      setStatus(summary);
    }
    void refresh(false);
  }, [refresh]);

  useLayoutEffect(() => {
    if (status === current.current && !issue && !out && !hold.current && !check.current &&
        document.visibilityState !== "hidden") setLock(false);
  }, [status, issue, out, setLock]);

  useEffect(() => {
    active.current = true;
    void refresh();
    const hide = () => {
      sequence.current++;
      check.current?.abort();
      setLock(true);
    };
    const show = () => {
      if (document.visibilityState !== "hidden" && current.current?.enabled !== false) void refresh();
    };
    const visibility = () => document.visibilityState === "hidden" ? hide() : show();
    document.addEventListener("visibilitychange", visibility);
    window.addEventListener("pagehide", hide);
    window.addEventListener("pageshow", show);
    window.addEventListener("focus", show);
    const interval = window.setInterval(() => {
      if (document.visibilityState === "visible" && current.current?.enabled) void refresh(false);
    }, 30_000);
    return () => {
      active.current = false;
      hide();
      window.clearInterval(interval);
      document.removeEventListener("visibilitychange", visibility);
      window.removeEventListener("pagehide", hide);
      window.removeEventListener("pageshow", show);
      window.removeEventListener("focus", show);
    };
  }, [refresh, setLock]);

  function apply(session: Dashboard, project?: string): boolean {
    const latest = current.current;
    if (!active.current || hold.current || project !== inspection.current || !latest?.session || latest.session.session_id !== session.session_id ||
        latest.session.server_id !== session.server_id || latest.session.me.id !== session.me.id ||
        latest.session.version > session.version) return false;
    // Discard any parallel session refresh initiated before the mutation.
    sequence.current++;
    check.current?.abort();
    check.current = null;
    setLock(true);
    const next = { ...latest, session, inspected: project };
    current.current = next;
    setStatus(next);
    setIssue("");
    return true;
  }

  async function signOut(expected = current.current?.session?.session_id) {
    if (!expected || loggingOut.current) return;
    loggingOut.current = expected;
    hold.current = true;
    sequence.current++;
    check.current?.abort();
    setLock(true);
    setIssue("");
    setOut("working");
    try {
      await accountLogout(expected);
    } catch (issue) {
      if (!active.current) return;
      if (!(issue instanceof AccountDenied)) {
        setOut("uncertain");
        return;
      }
    } finally {
      loggingOut.current = null;
    }
    if (!active.current) return;
    // Discard the old notebook rather than exposing it during revalidation.
    if (current.current?.session?.session_id === expected) {
      inspection.current = undefined;
      const cleared = { ...current.current, session: null, inspected: undefined };
      setStatus(cleared);
      current.current = cleared;
    }
    hold.current = false;
    setExpired(false);
    setOut(null);
    await refresh();
  }

  if (status?.enabled === false) return <TeamPanel api={browserTeamClient} />;
  return <>
    {out && <div className="account-guard-message">
      {out === "working" ? <AccountNotice>Signing out…</AccountNotice> :
        <><AccountNotice error>Sign-out could not be verified. Workspace records remain hidden.</AccountNotice>
          <button className="team-button" type="button" onClick={() => void signOut()}>Retry sign-out</button></>}
    </div>}
    {!out && issue && <div className="account-guard-message">
      <AccountNotice error>{issue}</AccountNotice>
      <button className="team-button" type="button" onClick={() => void refresh()}>
        <RefreshCw aria-hidden="true" /> Check workspace access
      </button>
    </div>}
    {!status && !issue && <div className="account-guard-message"><AccountNotice>Checking workspace access…</AccountNotice></div>}
    <div ref={guard}>
      {status?.enabled && (status.session ? <AccountWorkspace key={status.session.session_id} session={status.session}
        inspected={status.inspected} inspect={inspect} refresh={refresh} apply={apply} signOut={() => void signOut()} /> :
        <SignIn label={status.login_label} expired={expired} />)}
    </div>
  </>;
}
