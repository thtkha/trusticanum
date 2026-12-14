import { Moon, Sun, UsersRound } from "lucide-react";
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { browserTeamClient } from "./team-client";
import { TeamPanel } from "./team-panel";

function TeamWeb() {
  const [theme, setTheme] = useState<"light" | "dark" | null>(null);
  const [systemDark, setSystemDark] = useState(() => matchMedia("(prefers-color-scheme: dark)").matches);
  useEffect(() => {
    const media = matchMedia("(prefers-color-scheme: dark)");
    const change = () => setSystemDark(media.matches);
    media.addEventListener("change", change);
    return () => media.removeEventListener("change", change);
  }, []);
  const dark = theme === null ? systemDark : theme === "dark";
  return <div className="team-web" data-theme={dark ? "dark" : "light"}>
    <header className="team-web-header">
      <a className="team-wordmark" href="/" aria-label="Trusticanum team home">
        <span><UsersRound aria-hidden="true" /></span> Trusticanum <small>Teams</small>
      </a>
      <button className="team-button team-theme" type="button" aria-label={dark ? "Use light theme" : "Use dark theme"}
        title={dark ? "Use light theme" : "Use dark theme"} onClick={() => setTheme(dark ? "light" : "dark")}>
        {dark ? <Sun aria-hidden="true" /> : <Moon aria-hidden="true" />}
      </button>
    </header>
    <main><TeamPanel api={browserTeamClient} /></main>
  </div>;
}

const root = document.getElementById("team-root");
if (root) createRoot(root).render(<TeamWeb />);
