import "./index.css";
import { Moon, Sun } from "lucide-react";
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { AccountEntry } from "./account-web";
import { BrandMark } from "./brand";
import { ReadingType } from "./reading-type";
import { WorkspaceHelp } from "./workspace-help";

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
      <div className="team-wordmark">
        <BrandMark /> <span>Trusticanum</span>
      </div>
      <div className="team-web-context">
        <span title={location.host}>{location.host}</span>
        <ReadingType />
        <WorkspaceHelp browser />
        <button className="team-button team-quiet team-theme" type="button" aria-label={dark ? "Use light theme" : "Use dark theme"}
          title={dark ? "Use light theme" : "Use dark theme"} onClick={() => setTheme(dark ? "light" : "dark")}>
          {dark ? <Sun aria-hidden="true" /> : <Moon aria-hidden="true" />}
        </button>
      </div>
    </header>
    <main><AccountEntry /></main>
  </div>;
}

const root = document.getElementById("team-root");
if (root) createRoot(root).render(<TeamWeb />);
