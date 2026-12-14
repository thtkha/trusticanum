import { invoke } from "@tauri-apps/api/core";
import { createContext, createElement, useContext, useEffect, useState, type ReactNode } from "react";

export type Formula = { latex: string; display: boolean };
export const MathResults = createContext<ReadonlyMap<string, ReactNode>>(new Map());

const mathTags = new Set([
  "math", "semantics", "annotation", "mrow", "mi", "mn", "mo", "mtext", "mspace",
  "mfrac", "msqrt", "mroot", "msub", "msup", "msubsup", "munder", "mover", "munderover",
  "mtable", "mtr", "mtd", "mstyle", "mpadded", "mphantom", "menclose", "merror",
  "mmultiscripts", "mprescripts", "none", "maction", "mglyph",
]);

const mathAttributes = new Set([
  "display", "displaystyle", "scriptlevel", "mathvariant", "mathsize", "stretchy", "symmetric",
  "form", "fence", "separator", "largeop", "movablelimits", "accent", "accentunder",
  "lspace", "rspace", "minsize", "maxsize", "width", "height", "depth", "voffset",
  "columnalign", "rowalign", "columnspacing", "rowspacing", "columnspan", "rowspan",
  "notation", "encoding", "linethickness",
]);

function renderMathMl(markup: string): ReactNode {
  const parsed = new DOMParser().parseFromString(markup, "application/xml");
  const math = parsed.documentElement;
  if (math.localName !== "math") return null;

  function render(node: Node, key: number): ReactNode {
    if (node.nodeType === Node.TEXT_NODE) return node.textContent;
    if (!(node instanceof Element)) return null;
    if (!mathTags.has(node.localName)) return node.textContent;
    const attributes: Record<string, string | number> = { key };
    for (const { name, value } of node.attributes) {
      if (mathAttributes.has(name)) attributes[name] = value;
    }
    // Keep ordinary fraction rules visible when the local math font supplies no usable rule thickness.
    if (node.localName === "mfrac" && attributes.linethickness === undefined) attributes.linethickness = "1px";
    return createElement(node.localName, attributes, Array.from(node.childNodes, render));
  }

  return render(math, 0);
}

export function formulaKey(formula: Formula) {
  return JSON.stringify([formula.display, formula.latex]);
}

export function MathExpression({ formula, source }: { formula: Formula; source: string }) {
  const results = useContext(MathResults);
  const key = formulaKey(formula);
  return <span className={formula.display ? "markdown-math markdown-math-display" : "markdown-math"}
    title={results.has(key) && results.get(key) === null ? "This equation could not be rendered" : undefined}>
    {results.get(key) ?? source}
  </span>;
}

export function useMarkdownMath(request: string) {
  const [results, setResults] = useState<Map<string, ReactNode>>(() => new Map());

  useEffect(() => {
    if (request === "[]") return;
    let active = true;
    const timer = window.setTimeout(async () => {
      const formulas = JSON.parse(request) as Formula[];
      const next = new Map<string, ReactNode>();
      try {
        for (let offset = 0; active && offset < formulas.length; offset += 64) {
          const batch = formulas.slice(offset, offset + 64);
          const rendered = await invoke<Array<string | null>>("render_markdown_math", { formulas: batch });
          batch.forEach((formula, index) => {
            const markup = rendered[index];
            next.set(formulaKey(formula), markup ? renderMathMl(markup) : null);
          });
        }
      } catch {
        // Keep the original formula visible if native rendering is unavailable.
      }
      if (active) setResults(next);
    }, 75);
    return () => { active = false; window.clearTimeout(timer); };
  }, [request]);

  return results;
}
