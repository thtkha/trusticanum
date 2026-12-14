import { Moon, Sun } from "lucide-react";
import { useLayoutEffect, useState } from "react";
import type { WorkspaceAppearance } from "./session";

const storageKey = "knowledge-workspace.appearance";

function readAppearance(): WorkspaceAppearance {
  try {
    const stored = localStorage.getItem(storageKey);
    if (stored === "light" || stored === "dark") return stored;
  } catch {
    // Appearance still works for the current launch if storage is unavailable.
  }
  return "system";
}

export function AppearanceControl({ appearance: selectedAppearance, onAppearanceChange }: {
  appearance?: WorkspaceAppearance;
  onAppearanceChange?: (appearance: WorkspaceAppearance) => void;
} = {}) {
  const [localAppearance, setAppearance] = useState(readAppearance);
  const appearance = selectedAppearance ?? localAppearance;
  const [systemDark, setSystemDark] = useState(() => window.matchMedia("(prefers-color-scheme: dark)").matches);
  const dark = appearance === "system" ? systemDark : appearance === "dark";
  const label = dark ? "Switch to light mode" : "Switch to dark mode";

  useLayoutEffect(() => {
    if (appearance !== "system") return;
    const preference = window.matchMedia("(prefers-color-scheme: dark)");
    const updateSystemAppearance = () => setSystemDark(preference.matches);
    updateSystemAppearance();
    preference.addEventListener("change", updateSystemAppearance);
    return () => preference.removeEventListener("change", updateSystemAppearance);
  }, [appearance]);

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = dark ? "dark" : "light";
  }, [dark]);

  return <button type="button" className="icon-btn appearance-toggle" aria-label={label} title={label}
    onClick={() => {
      const selected = dark ? "light" : "dark";
      setAppearance(selected);
      onAppearanceChange?.(selected);
      try {
        localStorage.setItem(storageKey, selected);
      } catch {
        // Keep the selected appearance active for this launch.
      }
    }}>
    {dark ? <Sun aria-hidden="true" /> : <Moon aria-hidden="true" />}
  </button>;
}
