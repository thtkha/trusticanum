import { useEffect, useRef, useState } from "react";
import type { Passage } from "./client";
import type { WorkspaceTab } from "./session";

export type Pane = WorkspaceTab & {
  sectionId?: string;
  targetToken?: number;
  highlightId?: string;
  drawingId?: string;
};
export type Slot = "primary" | "beside";

export function useWorkspaceView() {
  const [collection, setCollection] = useState<string>();
  const [tag, setTag] = useState<string>();
  const [tabs, setTabs] = useState<string[]>([]);
  const [primary, setPrimary] = useState<Pane>();
  const [beside, setBeside] = useState<Pane>();
  const [active, setActive] = useState<Slot>("primary");
  const [unfiledOpen, setUnfiledOpen] = useState(true);
  const [split, setSplit] = useState(50);
  const [detailsOpen, setDetailsOpen] = useState(() => window.innerWidth > 1030);
  const [query, setQuery] = useState("");
  const [searched, setSearched] = useState("");
  const [matches, setMatches] = useState<Passage[]>();
  const [searchFallback, setSearchFallback] = useState<string>();
  const [searching, setSearching] = useState(false);
  const searchToken = useRef(0);
  const rememberedPanes = useRef(new Map<string, Pane>());

  useEffect(() => {
    if (primary) rememberedPanes.current.set(primary.id, primary);
    if (beside) rememberedPanes.current.set(beside.id, beside);
  }, [primary, beside]);

  function clearSearch() {
    searchToken.current += 1;
    setQuery("");
    setSearched("");
    setSearching(false);
    setMatches(undefined);
    setSearchFallback(undefined);
  }

  function close(id: string) {
    rememberedPanes.current.delete(id);
    const remaining = tabs.filter(tab => tab !== id);
    setTabs(remaining);
    if (beside?.id === id) {
      setBeside(undefined);
      setActive("primary");
    } else if (primary?.id === id) {
      const replacement = remaining.at(-1);
      setPrimary(beside ?? (replacement ? rememberedPanes.current.get(replacement) ?? { id: replacement } : undefined));
      setBeside(undefined);
      setActive("primary");
    }
    return remaining;
  }

  function reset() {
    rememberedPanes.current.clear();
    setTabs([]);
    setPrimary(undefined);
    setBeside(undefined);
    setActive("primary");
    setCollection(undefined);
    setUnfiledOpen(true);
    setTag(undefined);
    clearSearch();
  }

  return {
    collection, setCollection, tag, setTag, tabs, setTabs, primary, setPrimary, beside, setBeside, active, setActive,
    unfiledOpen, setUnfiledOpen, split, setSplit, detailsOpen, setDetailsOpen,
    query, setQuery, searched, setSearched, matches, setMatches, searchFallback, setSearchFallback, searching, setSearching,
    searchToken, rememberedPanes, clearSearch, close, reset,
  };
}
