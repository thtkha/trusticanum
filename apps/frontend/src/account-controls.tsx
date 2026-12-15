import { AlertCircle, Archive, ClipboardList, Copy, Database, FolderKanban, KeyRound, Laptop, Link2,
  Plus, ShieldCheck, UsersRound } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import { accountAudit, AccountDenied, canInspect, eligiblePerson, projectIdentifier } from "./account-client";
import type { AccountProject, Administration, AuditEvent, ControlOperation, Dashboard, Device, Invitation, Person, ProjectRole } from "./account-client";
import type { Channel } from "./team-client";

type Run = (operation: ControlOperation) => Promise<boolean>;
export type AdminView = "people" | "projects" | "credentials" | "storage" | "audit";

const adminSections: Record<AdminView, string> = {
  people: "People", projects: "Projects", credentials: "Credentials", storage: "Storage & backup", audit: "Audit log",
};
const adminIcons = { people: UsersRound, projects: FolderKanban, credentials: KeyRound, storage: Database, audit: ClipboardList };
const normalId = /^[a-zA-Z0-9._:-]{1,128}$/;
const time = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short", timeZone: "UTC" });
const bytes = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const counts = new Intl.NumberFormat();
export const roleLabel = (role: ProjectRole) => ({ reader: "Reader", editor: "Editor", manager: "Manager" })[role];
const when = (ms: number | null) => ms === null ? "Not recorded" : time.format(ms) + " UTC";
const shortId = (id: string) => id.slice(0, 10);
const personLabel = (p: Person) => `${p.name} · ${shortId(p.id)}`;
const labelUser = (people: Person[], id: string) => {
  const found = people.find(p => p.id === id);
  return found ? personLabel(found) : id;
};

export function AccountNotice({ children, error = false }: { children: ReactNode; error?: boolean }) {
  return <div className={error ? "team-notice team-notice-error" : "team-notice"} role={error ? "alert" : "status"}>
    {error && <AlertCircle size={17} aria-hidden="true" />}<div>{children}</div>
  </div>;
}

function ControlCard({ title, description, children }: { title: string; description?: string; children: ReactNode }) {
  return <section className="account-card">
    <header><h3>{title}</h3>{description && <p className="team-muted">{description}</p>}</header>
    <div className="account-card-body">{children}</div>
  </section>;
}

function PeoplePicker({ people, selected, onChange, label = "Account" }: {
  people: Person[]; selected: string; onChange: (id: string) => void; label?: string;
}) {
  const [query, setQuery] = useState("");
  const matchingPeople = (value: string) => {
    const filter = value.trim().toLowerCase();
    return people.filter(p => eligiblePerson(p) && `${p.name} ${p.id}`.toLowerCase().includes(filter));
  };
  const matches = matchingPeople(query);
  return <div className="account-picker">
    <label>Filter by name or account ID<input type="search" value={query} onChange={event => {
      const value = event.currentTarget.value;
      setQuery(value);
      if (selected && !matchingPeople(value).some(p => p.id === selected)) onChange("");
    }} /></label>
    <label>{label}<select required value={matches.some(p => p.id === selected) ? selected : ""} onChange={event => onChange(event.currentTarget.value)}>
      <option value="">{matches.length ? "Select an eligible account" : "No matching eligible accounts"}</option>
      {matches.map(p => <option key={p.id} value={p.id}>{personLabel(p)}</option>)}
    </select></label>
  </div>;
}

function RoleOptions({ manager = false }: { manager?: boolean }) {
  return <><option value="reader">Reader</option><option value="editor">Editor</option>
    {manager && <option value="manager">Manager</option>}</>;
}

function SetMembership({ project, people, run, pending }: {
  project: AccountProject; people: Person[]; run: Run; pending: boolean;
}) {
  const [user, setUser] = useState("");
  const [role, setRole] = useState<ProjectRole>("reader");
  const eligible = people.some(p => p.id === user && eligiblePerson(p));
  return <form className="account-form" onSubmit={event => {
    event.preventDefault();
    if (!pending && eligible) {
      if (role !== "manager" && project.access?.direct.some(m => m.user_id === user && m.role === "manager") &&
          !window.confirm(`Change this manager’s role to ${roleLabel(role)}? This revokes project credentials they issued.`)) return;
      void run({ command: "set_member", project: project.id, user_id: user, role });
    }
  }}>
    <fieldset disabled={pending}>
      <legend>Assign a direct role</legend>
      <div className="account-form-grid account-role-fields">
        <PeoplePicker people={people} selected={user} onChange={id => {
          setUser(id);
          setRole(project.access?.direct.find(r => r.user_id === id)?.role ?? "reader");
        }} />
        <label>Project role<select disabled={!eligible} value={eligible ? role : ""} onChange={e => setRole(e.currentTarget.value as ProjectRole)}>
          <option value="" hidden>Choose an account first</option>
          <RoleOptions manager />
        </select></label>
      </div>
      <button className="team-button team-primary" type="submit" disabled={!eligible}>Save membership</button>
    </fieldset>
  </form>;
}

function GroupMapping({ project, run, pending }: { project: AccountProject; run: Run; pending: boolean }) {
  const [group, setGroup] = useState("");
  const [role, setRole] = useState<"reader" | "editor">("reader");
  return <form className="account-form" onSubmit={event => {
    event.preventDefault();
    if (!pending && group.trim()) void run({ command: "set_group", project: project.id, group: group.trim(), role });
  }}>
    <fieldset disabled={pending}>
      <legend>Map an identity-provider group</legend>
      <div className="account-form-grid">
        <label>Exact group claim value<input required maxLength={256} value={group} onChange={e => setGroup(e.currentTarget.value)}
          autoComplete="off" autoCapitalize="none" spellCheck={false} /></label>
        <label>Project role<select value={role} onChange={e => setRole(e.currentTarget.value as typeof role)}><RoleOptions /></select></label>
      </div>
      <button className="team-button team-primary" type="submit" disabled={!group.trim()}>Save group mapping</button>
    </fieldset>
  </form>;
}

function InviteDevice({ project, run, pending }: { project: AccountProject; run: Run; pending: boolean }) {
  const [member, setMember] = useState("");
  const [device, setDevice] = useState("");
  const [role, setRole] = useState<"reader" | "editor">("reader");
  const [channel, setChannel] = useState<Channel>("device");
  const [kind, setKind] = useState<"person" | "agent">("agent");
  const [minutes, setMinutes] = useState("30");
  const [invalid, setInvalid] = useState(false);
  function invite(event: FormEvent) {
    event.preventDefault();
    const lifetime = Number(minutes);
    if (!normalId.test(member.trim()) || !normalId.test(device.trim()) || !Number.isInteger(lifetime) ||
        lifetime < 1 || lifetime > 60) {
      setInvalid(true);
      return;
    }
    setInvalid(false);
    if (pending) return;
    if (role === "editor" && !window.confirm(`Allow ${member.trim()} to create and revise records in ${project.name}?`)) return;
    void run({ command: "invite", project: project.id, member: member.trim(), device: device.trim(),
      role, channel: kind === "agent" ? "device" : channel, kind, lifetime_secs: 60 * lifetime })
      .then(saved => { if (saved) { setMember(""); setDevice(""); setRole("reader"); } });
  }
  return <form className="account-form" onSubmit={invite}>
    <fieldset disabled={pending}>
      <legend>Issue a one-time invitation</legend>
      <p className="team-muted">For a colleague who can sign in, assign a membership instead. An invitation grants access to this project only. Devices last up to 30 days, or up to 8 hours when sign-in requires a group.</p>
      <div className="account-form-grid">
        <label>Credential holder<select value={kind} onChange={e => setKind(e.currentTarget.value as typeof kind)}>
          <option value="agent">Named AI agent</option><option value="person">Person</option>
        </select></label>
        <label>Holder identifier<input required placeholder="build-reviewer" maxLength={128} value={member}
          autoComplete="off" onChange={e => setMember(e.currentTarget.value)} /></label>
        <label>Device label<input required placeholder="ci-runner" maxLength={128} value={device}
          autoComplete="off" onChange={e => setDevice(e.currentTarget.value)} /></label>
        <label>Access<select value={role} onChange={e => setRole(e.currentTarget.value as typeof role)}><RoleOptions /></select></label>
        {kind === "person" && <label>Use invitation from<select value={channel} onChange={e => setChannel(e.currentTarget.value as Channel)}>
          <option value="device">Desktop or CLI</option><option value="browser">Browser</option>
        </select></label>}
        <label>Code valid for (minutes)<input required type="number" min="1" max="60" value={minutes}
          onChange={e => setMinutes(e.currentTarget.value)} /></label>
      </div>
      {invalid && <AccountNotice error>Use letters, numbers, periods, underscores, colons or hyphens in identifiers. Choose between 1 and 60 minutes for the code.</AccountNotice>}
      <button className="team-button team-primary" type="submit"><Plus aria-hidden="true" /> Issue invitation</button>
    </fieldset>
  </form>;
}

function InviteReceipt({ invitation, close, own = false }: { invitation: Invitation; close: () => void; own?: boolean }) {
  const [status, setStatus] = useState("");
  const [visible, setVisible] = useState(false);
  const { grant, expires_at_ms } = invitation.offer;
  return <section className="account-receipt" aria-label={own ? "One-time device code" : "One-time invitation"}>
    <h4>{own ? "Device code created" : "Invitation created"}</h4>
    <p>{grant.member} · {grant.role === "reader" ? "Reader" : "Editor"} · {grant.channel} · code expires {when(expires_at_ms)}</p>
    {own ? <>
      <p>On your device, open <strong>Shared</strong> in Trusticanum. Enter <code className="team-key">{location.origin}</code> and paste the code.</p>
      <p>For a CLI device, run the command below outside a recorded session. Paste the code into the hidden prompt, never into the command. Confirm the project and role before joining.</p>
      <code className="team-key">trusticanum team join {location.origin}</code>
      <p className="team-muted">Use the code only on the intended device. Closing this receipt hides it permanently. A local profile stores one project connection.</p>
    </> : <>
      {grant.kind === "agent" ? <p>Open <strong>Set up MCP</strong> above for {grant.member} on {grant.device}. Give the code only to the person enrolling that agent, not the agent itself.</p> :
        <p>Ask the recipient to open {grant.channel === "browser" ? "the site in a browser" : "Shared in the desktop app"} and choose <strong>Use an invitation</strong>. Workspace: <code className="team-key">{location.origin}</code></p>}
      <p className="team-muted">Send this code privately. It cannot be shown again after you close this receipt.</p>
    </>}
    {visible && <output className="team-key" aria-label="Invitation code">{invitation.code}</output>}
    <div className="team-actions">
      <button className="team-button" type="button" onClick={() => setVisible(!visible)}>{visible ? "Hide code" : "Show code"}</button>
      <button className="team-button" type="button" onClick={() => {
        const manual = () => setStatus("Clipboard unavailable. Show and select the code to copy it.");
        if (!navigator.clipboard) manual(); else void navigator.clipboard.writeText(invitation.code).then(() => setStatus("Code copied.")).catch(manual);
      }}><Copy aria-hidden="true" /> Copy code</button>
      <button className="team-button team-quiet" type="button" onClick={close}>Dismiss receipt</button>
    </div>
    <span role="status">{status}</span>
  </section>;
}

// Only the public grant ID belongs in the launcher. No enrollment code,
// profile path, token, or human-entered device name is executable input.
function AgentSetup({ device }: { device: Device }) {
  const { grant } = device;
  const [expanded, setExpanded] = useState(false);
  return <details className="account-agent" onToggle={e => setExpanded(e.currentTarget.open)}>
    <summary>Set up MCP</summary>
    {expanded && <div>
      <p>Use a separate operating-system account for <strong>{grant.member}</strong> on <strong>{grant.device}</strong>, not your personal profile.</p>
      {device.state === "pending" && <>
        <p>Enroll once outside recorded sessions. Enter the code at the hidden prompt, never in the command, an AI chat, or a config file. Confirm project <strong>{grant.project_id}</strong> and role <strong>{roleLabel(grant.role)}</strong>.</p>
        <code className="team-key">trusticanum team join {location.origin}</code>
      </>}
      <AgentLauncher grant={grant} />
    </div>}
  </details>;
}

function AgentLauncher({ grant }: { grant: Device["grant"] }) {
  const [format, setFormat] = useState("toml");
  const [writes, setWrites] = useState(false);
  const [status, setStatus] = useState("");
  const name = `trusticanum_${grant.grant_id.slice(0, 12)}`;
  const args = ["team", "mcp", "--grant", grant.grant_id];
  if (grant.role === "editor" && writes) args.push("--allow-writes");
  const snippet = format === "toml"
    ? `[mcp_servers.${name}]\ncommand = "trusticanum"\nargs = ${JSON.stringify(args)}`
    : JSON.stringify({ mcpServers: { [name]: { command: "trusticanum", args } } }, null, 2);
  return <>
    <label>Launcher format<select value={format} onChange={e => { setFormat(e.target.value); setStatus(""); }}>
      <option value="toml">Codex · TOML</option>
      <option value="json">mcpServers · JSON</option>
    </select></label>
    {grant.role === "editor" && <label className="account-check">
      <input type="checkbox" checked={writes} onChange={e => { setWrites(e.target.checked); setStatus(""); }} />
      Enable project writes in this launcher. The agent’s Editor grant is unchanged.
    </label>}
    <pre aria-label="Agent MCP configuration">{snippet}</pre>
    <p className="team-muted">Merge this entry into the enrolled agent’s private configuration. Use the trusted executable’s absolute path if needed. Restart the client and check <code>shared_status</code>. No local evidence access is enabled.</p>
    <div className="team-actions">
      <button type="button" className="team-button" onClick={() => {
        const manual = () => setStatus("Select and copy the configuration above.");
        if (!navigator.clipboard) manual(); else void navigator.clipboard.writeText(snippet).then(() => setStatus("Configuration copied. No credentials included.")).catch(manual);
      }}><Copy aria-hidden="true" /> Copy configuration</button>
      <span role="status">{status}</span>
    </div>
  </>;
}

function CredentialRows({ devices, session, run, pending, own = false, manager = false }: {
  devices: Device[]; session: Dashboard; run: Run; pending: boolean; own?: boolean; manager?: boolean;
}) {
  if (!devices.length) return <p className="team-muted">{own ? "No linked devices or pending connection codes." : "No pending invitations or active devices."}</p>;
  return <ul className="account-rows">
    {devices.map(d => <li key={d.grant.grant_id}>
      <div>
        <strong>{own ? d.grant.device : `${d.grant.member} · ${d.grant.device}`}</strong>
        <small>{own ? session.projects.find(p => p.id === d.grant.project_id)?.name ?? d.grant.project_id :
          d.grant.kind === "agent" ? "AI agent" : "Person"} · {d.grant.channel} · {roleLabel(d.grant.role)} · {shortId(d.grant.grant_id)}</small>
        <small>{d.state === "pending" ? "Code expires" : "Credential expires"}: {d.expires_at_ms === null ? "No expiry recorded" : when(d.expires_at_ms)}</small>
        {d.last_seen_ms !== null && <small>Last used: {when(d.last_seen_ms)}</small>}
        {!own && d.issued_by && <small>Issued by {labelUser(session.people, d.issued_by)}</small>}
      </div>
      <div className="team-actions">
        <span className="team-badge">{d.state === "pending" ? "Pending" : "Active"}</span>
        <button type="button" className="team-button" disabled={pending} onClick={() => {
          if (window.confirm(`Revoke project access for ${d.grant.member} on ${d.grant.device}? Downloaded copies cannot be recalled.`)) {
            void run({ command: "revoke", project: d.grant.project_id, grant_id: d.grant.grant_id });
          }
        }}>Revoke</button>
      </div>
      {manager && d.grant.kind === "agent" && d.grant.channel === "device" && <AgentSetup device={d} />}
    </li>)}
  </ul>;
}

export function MyDevices({ session, initialProject, run, pending, receipt, dismissReceipt }: {
  session: Dashboard; initialProject?: string; run: Run; pending: boolean;
  receipt: Invitation | null; dismissReceipt: () => void;
}) {
  const projects = session.projects.filter(p => p.grant !== null);
  const [project, setProject] = useState(initialProject ?? (projects.length === 1 ? projects[0].id : ""));
  const [device, setDevice] = useState("");
  const [role, setRole] = useState<"reader" | "editor">("reader");
  const target = projects.find(p => p.id === project);
  const chosenRole = target?.role === "reader" ? "reader" : role;
  const ready = Boolean(target && normalId.test(device.trim()));
  return <div className="account-stack">
    <header className="account-page-header">
      <h1 tabIndex={-1} data-account-heading>My devices</h1>
      <p className="team-muted">Connect a desktop or CLI device to one shared project. This does not grant access to your private notebook or local activity.</p>
    </header>
    <h2 className="team-sr-only">Device connections</h2>
    <ControlCard title="Connect my device" description="A device uses the project access you already have. Guests and agents need a separate invitation from a manager.">
      {receipt && <InviteReceipt key={receipt.offer.grant.grant_id} invitation={receipt} close={dismissReceipt} own />}
      {projects.length === 0 ? <p className="team-muted">You need a shared project role before you can connect a device.</p> :
        <form className="account-form" onSubmit={event => {
          event.preventDefault();
          if (pending || !ready || !target) return;
          void run({ command: "connect", project: target.id, device: device.trim(), role: chosenRole })
            .then(saved => { if (saved) setDevice(""); });
        }}>
          <fieldset disabled={pending}>
            <legend>Get a one-time device code</legend>
            <div className="account-form-grid">
              <label>Shared project<select required value={project} onChange={event => { setProject(event.currentTarget.value); setRole("reader"); }}>
                <option value="">Select a shared project</option>
                {projects.map(p => <option key={p.id} value={p.id}>{p.name} · {p.id}</option>)}
              </select></label>
              <label>Device label<input required value={device} placeholder="work-laptop" maxLength={128}
                autoComplete="off" autoCapitalize="none" spellCheck={false} onChange={event => setDevice(event.currentTarget.value)} /></label>
              <label>Device role<select disabled={!target || target.role === "reader"} value={chosenRole}
                onChange={event => setRole(event.currentTarget.value as typeof role)}>
                <option value="reader">Reader · read only</option>
                {target?.role !== "reader" && <option value="editor">Editor · read and write</option>}
              </select></label>
            </div>
            <p className="team-muted">The code lasts up to 10 minutes. Linked devices last up to 30 days, or up to 8 hours when sign-in or access depends on a group. Losing the required project role ends access.</p>
            {!!device.trim() && !normalId.test(device.trim()) && <p className="team-muted">Use letters, numbers, periods, underscores, colons or hyphens in the device label.</p>}
            <button type="submit" className="team-button team-primary" disabled={!ready}>
              <KeyRound aria-hidden="true" /> Get device code
            </button>
          </fieldset>
        </form>}
    </ControlCard>
    <ControlCard title="Linked devices" description="Revoking a device does not change your project membership or sign you out of this browser.">
      <CredentialRows devices={session.devices} session={session} run={run} pending={pending} own />
    </ControlCard>
  </div>;
}

function AppointManager({ project, people, run, pending }: {
  project: AccountProject; people: Person[]; run: Run; pending: boolean;
}) {
  const [user, setUser] = useState("");
  const selected = people.find(p => p.id === user && eligiblePerson(p));
  return <form className="account-form" onSubmit={event => {
    event.preventDefault();
    if (!pending && selected && window.confirm(`Give ${personLabel(selected)} manager access to ${project.name}?`)) {
      void run({ command: "appoint_manager", project: project.id, user_id: user });
    }
  }}>
    <fieldset disabled={pending}>
      <legend>Appoint a manager</legend>
      <p>This project has no direct manager. A manager can read and edit its records and manage membership.</p>
      <PeoplePicker people={people} selected={user} onChange={setUser} label="Initial manager" />
      <button className="team-button team-primary" type="submit" disabled={!selected}>Appoint manager</button>
    </fieldset>
  </form>;
}

export function ProjectPermissions({ session, project, run, pending, receipt, dismissReceipt }: {
  session: Dashboard; project: AccountProject; run: Run; pending: boolean;
  receipt: Invitation | null; dismissReceipt: () => void;
}) {
  const access = project.access;
  if (!access) return <AccountNotice>You no longer manage this project.</AccountNotice>;
  const manager = project.role === "manager";
  const orphaned = !access.effective.some(r => r.role === "manager");
  const shown = receipt?.offer.grant.project_id === project.id &&
    access.devices.some(d => d.grant.grant_id === receipt.offer.grant.grant_id && d.state === "pending") &&
    receipt.offer.expires_at_ms > Date.now() ? receipt : null;
  return <div className="account-stack">
    <h2 className="team-sr-only">Project access settings</h2>
    {!manager && <AccountNotice>Administration does not grant notebook access or let you assign ordinary project roles.</AccountNotice>}
    {session.admin && orphaned && <AppointManager project={project} people={session.people} run={run} pending={pending} />}
    <ControlCard title="People & roles" description="The highest direct or mapped group role applies. Suspended accounts and accounts missing the service’s admission group have no access.">
      {access.effective.length === 0 ? <p className="team-muted">No active memberships.</p> :
        <ul className="account-rows">
          {access.effective.map(membership => {
            const direct = access.direct.find(d => d.user_id === membership.user_id);
            const reasons = membership.sources.filter((source, i) => !direct || i !== 0 || !/^direct(?:\b|\s*·)/i.test(source));
            const details = [...(direct ? [`Direct: ${roleLabel(direct.role)}`] : []), ...reasons];
            return <li key={membership.user_id}>
              <div><strong>{labelUser(session.people, membership.user_id)}</strong>
                <small>{details.join(" · ") || "Membership"}</small></div>
              <div className="team-actions">
                <span className="team-badge">{roleLabel(membership.role)}</span>
                {manager && direct && <button className="team-button team-quiet" type="button" disabled={pending}
                  onClick={() => {
                    if (window.confirm(`Remove the direct role for ${labelUser(session.people, direct.user_id)}? Their permissions may change, and a manager's issued project credentials will be revoked. Mapped group access may still apply.`)) {
                      void run({ command: "set_member", project: project.id, user_id: direct.user_id, role: null });
                    }
                  }}>Remove direct role</button>}
              </div>
            </li>;
          })}
        </ul>}
      {access.direct.filter(r => !access.effective.some(e => e.user_id === r.user_id)).map(direct => {
        const person = session.people.find(p => p.id === direct.user_id);
        const reason = person?.disabled ? "Suspended" : person?.admitted === false ? "Admission required" : "Inactive";
        return <div className="account-inline-row" key={direct.user_id}>
          <span>{labelUser(session.people, direct.user_id)} · {roleLabel(direct.role)} · {reason}</span>
          {manager && <button className="team-button team-quiet" type="button" disabled={pending}
            onClick={() => {
              if (window.confirm(`Remove the inactive direct role for ${labelUser(session.people, direct.user_id)}?`)) {
                void run({ command: "set_member", project: project.id, user_id: direct.user_id, role: null });
              }
            }}>Remove direct role</button>}
        </div>;
      })}
      {manager && <SetMembership project={project} people={session.people} run={run} pending={pending} />}
    </ControlCard>
    <ControlCard title="Group mappings" description={session.groups_enabled ?
      "Claims reflect each account’s last sign-in, not continuous directory sync. Groups cannot confer manager access." :
      "Identity-provider group claims are not configured. Direct memberships do not depend on claims."}>
      {access.groups.length === 0 ? <p className="team-muted">No groups mapped to this project.</p> : <ul className="account-rows">
        {access.groups.map(group => <li key={group.group}>
          <div><strong>{group.group}</strong><small>{roleLabel(group.role)}</small></div>
          {manager && session.groups_enabled && <button type="button" className="team-button team-quiet" disabled={pending} onClick={() => {
            if (window.confirm(`Remove the mapping for ${group.group}? Direct memberships are unchanged.`)) {
              void run({ command: "set_group", project: project.id, group: group.group, role: null });
            }
          }}>Remove mapping</button>}
        </li>)}
      </ul>}
      {manager && session.groups_enabled && <GroupMapping project={project} run={run} pending={pending} />}
    </ControlCard>
    <ControlCard title="Project credentials" description="These grants are separate from sign-in memberships and limited to this project.">
      <CredentialRows manager={manager} devices={access.devices} session={session} run={run} pending={pending} />
      {manager && shown && <InviteReceipt key={shown.offer.grant.grant_id} invitation={shown} close={dismissReceipt} />}
      {manager && <InviteDevice project={project} run={run} pending={pending} />}
    </ControlCard>
  </div>;
}

function PersonRow({ person, self, pending, run }: {
  person: Person; self: boolean; pending: boolean; run: Run;
}) {
  function update(admin: boolean, disabled: boolean) {
    if (self || pending) return;
    const warning = disabled ? "This blocks their access immediately and revokes their issued credentials. It does not erase records or project memberships." :
      admin ? "Administrators can manage service access but do not inherit project or notebook content access." :
      person.disabled ? "Existing project memberships may take effect again." : "Project memberships are unchanged.";
    const action = disabled !== person.disabled ? disabled ? "Suspend" : "Re-enable" :
      admin ? "Give administrator access to" : "Remove administrator access from";
    if (window.confirm(`${action} ${personLabel(person)}? ${warning}`)) {
      void run({ command: "set_user", user_id: person.id, admin, disabled });
    }
  }
  return <li>
    <div><strong>{personLabel(person)}{self ? " (you)" : ""}</strong>
      <small>{person.admin ? "Administrator" : "Member"} · {person.disabled ? "Suspended" : person.admitted === false ? "Admission required" : "Active"} · Last sign-in: {when(person.last_login_ms || null)}</small>
      {person.admitted === false && <small>Required service group not present at the last membership check.</small>}
      {(person.groups.length > 0 || Boolean(person.more_groups)) && <small>Groups at last sign-in: {person.groups.join(", ")}
        {Boolean(person.more_groups) && ` · ${person.more_groups} more not shown`}</small>}
    </div>
    {!self && <div className="team-actions">
      <button type="button" className="team-button" disabled={pending || (!person.admin && !eligiblePerson(person))}
        onClick={() => update(!person.admin, person.disabled)}>
        {person.admin ? "Remove admin" : "Make admin"}
      </button>
      <button type="button" className="team-button" disabled={pending} onClick={() => update(person.admin, !person.disabled)}>
        {person.disabled ? "Re-enable" : "Suspend"}
      </button>
    </div>}
  </li>;
}

function CreateProject({ session, pending, run }: { session: Dashboard; pending: boolean; run: Run }) {
  const [name, setName] = useState("");
  const [project, setProject] = useState("");
  const [manager, setManager] = useState("");
  const [open, setOpen] = useState(false);
  const valid = Boolean(name.trim() && projectIdentifier(project.trim()) && session.people.some(p => p.id === manager && eligiblePerson(p)));
  if (!open) return <button type="button" className="team-button team-primary" disabled={pending} onClick={() => setOpen(true)}>
    <Plus aria-hidden="true" /> New shared project
  </button>;
  return <form className="account-form" onSubmit={event => {
    event.preventDefault();
    if (!valid || pending) return;
    void run({ command: "create_project", project: project.trim(), name: name.trim(), manager }).then(saved => {
      if (saved) { setName(""); setProject(""); setManager(""); setOpen(false); }
    });
  }}>
    <fieldset disabled={pending}>
      <legend>New shared project</legend>
      <label>Project name<input autoFocus required maxLength={128} value={name} onChange={e => setName(e.currentTarget.value)} /></label>
      <label>Project identifier<input required maxLength={128} placeholder="release-notes" autoComplete="off" autoCapitalize="none"
        spellCheck={false} value={project} onChange={e => setProject(e.currentTarget.value)} /></label>
      <p className="team-muted">Choose an identifier with letters, numbers, periods, underscores, colons or hyphens. It is also used by CLI and MCP clients.</p>
      <PeoplePicker people={session.people} selected={manager} onChange={setManager} label="Initial manager" />
      <div className="team-actions">
        <button className="team-button team-primary" type="submit" disabled={!valid}>Create project</button>
        <button className="team-button" type="button" onClick={() => setOpen(false)}>Cancel</button>
      </div>
    </fieldset>
  </form>;
}

function AdminPeople({ session, pending, run }: { session: Dashboard; pending: boolean; run: Run }) {
  const [query, setQuery] = useState("");
  const filter = query.trim().toLowerCase();
  const matches = session.people.filter(p => `${p.name} ${p.id}`.toLowerCase().includes(filter));
  return <ControlCard title="Account directory" description="An account appears here after its first permitted sign-in. Invitations are not accounts.">
    <label className="account-filter">Find an account<input value={query} type="search" onChange={e => setQuery(e.currentTarget.value)} /></label>
    {matches.length === 0 && <p className="team-muted">No matching accounts.</p>}
    <ul className="account-rows">
      {matches.map(p => <PersonRow key={p.id} person={p} self={p.id === session.me.id} pending={pending} run={run} />)}
    </ul>
  </ControlCard>;
}

function RestorePoint({ backup, pending, run }: { backup: Administration["backup"]; pending: boolean; run: Run }) {
  const [copyStatus, setCopyStatus] = useState("");
  const point = backup.point_id;
  if (!backup.configured || !backup.verifiable || !point) return null;
  return <section className="account-receipt account-backup-proof" aria-label="Latest restore point">
    <h4>Restore point receipt</h4>
    <code className="team-key" aria-label="Receipt SHA-256">{point}</code>
    <p className="team-muted">Last manual verification: {when(backup.verified_at_ms ?? null)}</p>
    <p className="team-muted">Verification checks whether the configured restore point still matches this receipt. It does not import, replace or restore any data.</p>
    <div className="team-actions">
      <button className="team-button" type="button" onClick={() => {
        const manual = () => setCopyStatus("Clipboard unavailable. Select the receipt above to copy it.");
        if (!navigator.clipboard) manual(); else void navigator.clipboard.writeText(point).then(() => setCopyStatus("Receipt copied.")).catch(manual);
      }}><Copy aria-hidden="true" /> Copy receipt</button>
      <button className="team-button" type="button" disabled={pending} onClick={() => {
        void run({ command: "verify_backup", point_id: point });
      }}><ShieldCheck aria-hidden="true" /> Verify restore point</button>
    </div>
    <span role="status">{copyStatus}</span>
  </section>;
}

function BackupCoverage({ backup }: { backup: Administration["backup"] }) {
  const { coverage, point_id: point } = backup;
  if (!coverage) return null;
  const rows = [
    ["Owner history events", coverage.owner_events],
    ["Published library snapshots", coverage.library_snapshots],
    ["Notebook versions", coverage.notebook_versions],
    ["Access audit entries", coverage.audit_entries],
  ] as const;
  return <section className="account-receipt account-backup-proof" aria-label="Restore point coverage">
    <h4>Restore point coverage</h4>
    <dl className="team-facts">
      {rows.map(([label, prefix]) => <div key={label}>
        <dt>{label}</dt>
        <dd data-coverage={!point || prefix.covered === null ? "unknown" :
          prefix.total === 0 ? undefined : prefix.covered === prefix.total ? "covered" : "partial"}>
          {!point ? `${counts.format(prefix.total)} on server · no verified point` :
          prefix.covered === null ? `${counts.format(prefix.total)} on server · point coverage unknown` :
          <>{counts.format(prefix.covered)} of {counts.format(prefix.total)}
            {prefix.total === 0 ? " · none recorded" : prefix.covered === prefix.total ? " · covered" :
              ` · ${counts.format(prefix.total - prefix.covered)} not in this point`}</>}</dd>
      </div>)}
    </dl>
    <p className="team-muted">Notebook versions combine personal and shared records. New activity, including backup verification itself, may not be in the point yet.</p>
  </section>;
}

function AuditLog({ session, onDenied }: { session: Dashboard; onDenied: () => void }) {
  type Cursor = number | null;
  const [recovery, setRecovery] = useState(false);
  const [events, setEvents] = useState<AuditEvent[]>([]);
  const [page, setPage] = useState<{ cursor: Cursor; older: Cursor; newer: Cursor[] }>({ cursor: null, older: null, newer: [] });
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const request = useRef<AbortController | null>(null);
  const current = useRef(0);
  const cancel = useCallback(() => {
    current.current++;
    request.current?.abort();
  }, []);

  const load = useCallback(async (cursor: Cursor, onlyRecovery: boolean, newer: Cursor[] = []) => {
    cancel();
    const turn = current.current;
    const controller = new AbortController();
    request.current = controller;
    setBusy(true);
    setError("");
    try {
      const result = await accountAudit(session.session_id, cursor, onlyRecovery, controller.signal);
      if (turn !== current.current) return;
      setEvents(result.events);
      setPage({ cursor, older: result.next_before, newer });
    } catch (issue) {
      if (turn !== current.current) return;
      if (issue instanceof AccountDenied) {
        setEvents([]);
        setPage({ cursor: null, older: null, newer: [] });
        setError("Access to audit history ended.");
        onDenied();
      } else setError("Could not load the audit log. Try again.");
    } finally {
      if (turn === current.current) {
        request.current = null;
        setBusy(false);
      }
    }
  }, [cancel, session.session_id, onDenied]);

  useEffect(() => {
    void load(null, recovery);
    return cancel;
  }, [load, recovery, cancel]);

  return <ControlCard title={recovery ? "Restore history" : "Recent administrative changes"}
    description={recovery ? "These historical accounts, roles and group mappings are retained for review. They do not grant current access." :
      "Activity in this view describes access and service changes, not notebook content."}>
    <div className="team-actions">
      <label className="account-check"><input type="checkbox" checked={recovery} onChange={event => {
        cancel();
        setEvents([]);
        setPage({ cursor: null, older: null, newer: [] });
        setBusy(true);
        setRecovery(event.currentTarget.checked);
      }} /><span>Show restore history only</span></label>
      <button type="button" className="team-button team-quiet" disabled={busy} onClick={() => void load(null, recovery)}>Refresh audit log</button>
    </div>
    {error && <AccountNotice error>{error}</AccountNotice>}
    {busy && <p className="team-muted" role="status">Loading audit events…</p>}
    {!busy && !error && !events.length && <p className="team-muted">No recorded changes yet.</p>}
    <ul className="account-rows">
      {events.map((entry, index) => <li key={`${entry.at_ms}-${index}`}>
        <div><strong>{entry.action.replaceAll("_", " ")}</strong><small>{labelUser(session.people, entry.actor)}{entry.target && ` · ${entry.target}`}</small></div>
        <time className="team-muted">{when(entry.at_ms)}</time>
      </li>)}
    </ul>
    {(page.newer.length > 0 || page.older !== null) && <div className="team-actions">
      {page.newer.length > 0 && <button className="team-button" type="button" disabled={busy}
        onClick={() => void load(page.newer.at(-1) ?? null, recovery, page.newer.slice(0, -1))}>Newer events</button>}
      {page.older !== null && <button className="team-button" type="button" disabled={busy}
        onClick={() => void load(page.older, recovery, [...page.newer, page.cursor])}>Load older events</button>}
    </div>}
  </ControlCard>;
}

export function AdminConsole({ session, view, change, openProject, pending, run, onDenied }: {
  session: Dashboard; view: AdminView; change: (view: AdminView) => void;
  openProject: (id: string) => void; pending: boolean; run: Run; onDenied: () => void;
}) {
  const admin = session.admin;
  if (!admin) return <AccountNotice>Administration is not available in this session.</AccountNotice>;
  return <div className="account-stack">
    <header className="account-page-header">
      <h1 tabIndex={-1} data-account-heading>Administration</h1>
      <p className="team-muted">Manage the service without opening private notebooks or unassigned project records.</p>
    </header>
    <nav className="account-admin-nav" aria-label="Administration sections">
      {(Object.keys(adminSections) as AdminView[]).map(key => {
        const Icon = adminIcons[key];
        return <button className="team-button" key={key} type="button" aria-current={key === view ? "page" : undefined}
          onClick={() => change(key)}><Icon aria-hidden="true" /> {adminSections[key]}</button>;
      })}
    </nav>
    <h2 className="team-sr-only">{adminSections[view]}</h2>
    {view === "people" && <div className="account-admin-people">
      <AdminPeople session={session} pending={pending} run={run} />
      <ControlCard title="Identity provider" description="The configured provider authenticates users. Trusticanum controls account status and project roles.">
        <dl className="team-facts">
          <div><dt>Issuer</dt><dd>{admin.issuer}</dd></div>
          <div><dt>Group claim</dt><dd>{admin.groups_claim ?? "Not configured"}</dd></div>
        </dl>
      </ControlCard>
    </div>}
    {view === "projects" && <ControlCard title="Shared projects" description="Create projects and assign the initial manager. Managers maintain daily project access.">
      <CreateProject session={session} pending={pending} run={run} />
      {session.projects.length === 0 && <p className="team-muted">No shared projects yet.</p>}
      <ul className="account-rows">
        {session.projects.map(project => <li key={project.id}>
          <div><strong>{project.name}</strong><small>{project.id} · {project.role ? roleLabel(project.role) : "No content access"}</small></div>
          {canInspect(session, project) && <button className="team-button" type="button" onClick={() => openProject(project.id)}>Inspect project access</button>}
        </li>)}
      </ul>
    </ControlCard>}
    {view === "credentials" && <>
      <ControlCard title="Signed-in browsers" description="Revoke a browser session without removing its account’s project memberships.">
        {!admin.sessions.length && <p className="team-muted">No active browser sessions.</p>}
        <ul className="account-rows">
          {admin.sessions.map(s => <li key={s.id}>
            <div><strong>{labelUser(session.people, s.user_id)}</strong>
              <small>Opened {when(s.created_ms)} · Last active {when(s.last_seen_ms)}</small></div>
            {s.current ? <span className="team-badge">This browser</span> : <button className="team-button" type="button"
              disabled={pending} onClick={() => {
                if (window.confirm(`End this browser session for ${labelUser(session.people, s.user_id)}?`)) {
                  void run({ command: "revoke_session", id: s.id });
                }
              }}>End session</button>}
          </li>)}
        </ul>
      </ControlCard>
      <ControlCard title="Owner journal devices" description="These legacy device credentials can access the owner journal. They are separate from accounts and project credentials.">
        {!admin.owners.length && <p className="team-muted">No active owner devices.</p>}
        <ul className="account-rows">
          {admin.owners.map(d => <li key={d.device_id}>
            <div><strong>{d.device_id}</strong><small>{d.write ? "Read and sync" : "Receive only"}</small></div>
            <button className="team-button" type="button" disabled={pending} onClick={() => {
              if (window.confirm(`Revoke owner device ${d.device_id}? This ends remote journal access and sync. Local records are not erased.`)) {
                void run({ command: "revoke_owner", device_id: d.device_id });
              }
            }}>Revoke owner device</button>
          </li>)}
        </ul>
      </ControlCard>
      <ControlCard title="Project devices & agents" description="Open project access to review a project’s pending invitations and scoped grants.">
        {!session.projects.length && <p className="team-muted">No shared projects.</p>}
        <ul className="account-rows">
          {session.projects.map(p => <li key={p.id}>
            <div><strong>{p.name}</strong><small>{p.device_count == null ? "Credential count unavailable" :
              `${p.device_count} active or pending ${p.device_count === 1 ? "credential" : "credentials"}`}</small></div>
            <button type="button" className="team-button" onClick={() => openProject(p.id)}><Link2 aria-hidden="true" /> Inspect access</button>
          </li>)}
        </ul>
      </ControlCard>
    </>}
    {view === "storage" && <ControlCard title="Storage & backup" description="The operator configures the destination and tests restore separately.">
      <dl className="team-facts">
        <div><dt>Database size</dt><dd>{bytes.format(admin.database_bytes / 1048576)} MiB</dd></div>
        <div><dt>Destination</dt><dd>{admin.backup.configured ? "Configured by the operator" : "Not configured"}</dd></div>
        <div><dt>Last run</dt><dd>{when(admin.backup.last_run_ms)}</dd></div>
        <div><dt>Status</dt><dd>{admin.backup.status}</dd></div>
      </dl>
      <AccountNotice>A completed backup is not proof of off-site recovery or a tested restore.</AccountNotice>
      <RestorePoint key={admin.backup.point_id ?? "none"} backup={admin.backup} pending={pending} run={run} />
      <BackupCoverage backup={admin.backup} />
      <button className="team-button team-primary" type="button" disabled={pending || !admin.backup.configured} onClick={() => {
        if (window.confirm("Run a backup now using the operator’s configured destination? This does not replace a restore test.")) {
          void run({ command: "backup" });
        }
      }}><Archive aria-hidden="true" /> Run backup now</button>
    </ControlCard>}
    {view === "audit" && <AuditLog session={session} onDenied={onDenied} />}
  </div>;
}
