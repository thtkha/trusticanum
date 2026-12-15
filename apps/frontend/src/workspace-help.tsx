import { CircleHelp, X } from "lucide-react";
import { useId, useRef } from "react";
import { version } from "../package.json";
import fontLicense from "../fonts/IBM-Plex-Sans.LICENSE?raw";
import "./workspace-help.css";

const desktop = [
  ["Documents", "Register files in place or write a local Markdown note. Registering a path does not back up the original."],
  ["Projects", "Choose an existing working folder. Keep decisions and iterations under Records. Linking a folder does not turn on recording."],
  ["History", "Review recorded work or open settings to approve a folder, configure an assistant, or manage recovery."],
  ["Evidence", "Find a decision, a command or a source passage. Check which source is selected before searching. Your local library is separate from the server."],
  ["Shared", "Open your team’s website or use a one-time project code. Connecting a project does not share your private activity."],
];

const web = [
  ["Your account", "If your organization offers sign-in, use that to return to your notebooks. An invitation opens only the project named in the invitation."],
  ["My workspace", "Your personal decisions and iterations stay separate from shared projects. Review the exact text before sharing a copy."],
  ["Project roles", "Readers can read. Editors can also add and revise records. Managers can also manage project access. A project role does not grant server administration."],
  ["Devices and agents", "To connect your desktop, get a device code for a shared project. For an agent, ask a project manager for a separate, named invitation."],
  ["Administration", "Server administrators manage access, storage and backups. That role alone does not grant access to project records or personal notebooks."],
];

export function WorkspaceHelp({ browser = false }: { browser?: boolean }) {
  const panel = useRef<HTMLDialogElement>(null);
  const title = useId();
  return <>
    <button type="button" className={browser ? "team-button team-quiet team-theme" : "icon-btn"}
      aria-label="Workspace help" title="Workspace help" aria-haspopup="dialog"
      onClick={() => panel.current?.showModal()}><CircleHelp aria-hidden /></button>
    <dialog ref={panel} className="workspace-help" aria-labelledby={title}>
      <header>
        <h2 id={title}>Workspace guide</h2>
        <button type="button" aria-label="Close guide" title="Close guide" onClick={() => panel.current?.close()}><X aria-hidden /></button>
      </header>
      <div className="guide-body" role="region" aria-label="Workspace guide contents" tabIndex={0}>
        <dl>{(browser ? web : desktop).map(([name, text]) => <div key={name}>
          <dt>{name}</dt><dd>{text}</dd>
        </div>)}</dl>
        <section>
          <h3>Reading settings</h3>
          <p>Use <strong>Aa</strong> in the top bar to switch between Console and Reading Room or adjust the text size. Code and PDF pages use their own type.</p>
        </section>
        {!browser && <section>
          <h3>Keyboard shortcuts</h3>
          <dl className="guide-keys">{[
            ["/", "Search files from outside the editor"], ["Ctrl K", "Find evidence"],
            ["Ctrl S", "Save an editable note"], ["Ctrl + / −", "Zoom the active PDF"],
            ["Esc", "Return from a destination or cancel a dialog"],
          ].map(([keys, action]) => <div key={keys}><dt><kbd>{keys}</kbd></dt><dd>{action}</dd></div>)}</dl>
        </section>}
        <footer>
          <span>Trusticanum {version} · {browser ? "Web" : "Desktop"}</span>
          <details><summary>IBM Plex Sans license</summary><pre>{fontLicense}</pre></details>
        </footer>
      </div>
    </dialog>
  </>;
}
