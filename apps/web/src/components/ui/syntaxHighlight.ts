import { createElement, Fragment, type ReactNode } from "react";
import type { Element, ElementContent, Root, RootContent } from "hast";

type LowlightInstance = ReturnType<typeof import("lowlight").createLowlight>;

/** Skip syntax highlighting on very large code blocks to keep rendering responsive. */
const MAX_HIGHLIGHT_CHARS = 40_000;

const LANGUAGE_ALIASES: Record<string, string> = {
  rs: "rust",
  ts: "typescript",
  tsx: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  py: "python",
  sh: "bash",
  zsh: "bash",
  shell: "bash",
  yml: "yaml",
  md: "markdown",
  html: "xml",
  svg: "xml",
  toml: "ini",
  jsonc: "json",
  dockerfile: "makefile",
};

let cachedLowlight: LowlightInstance | null = null;
let loadingPromise: Promise<LowlightInstance> | null = null;

/**
 * Lazily loads `lowlight` with its `common` language subset on first demand so
 * initial workbench startup pays zero syntax-grammar cost.
 */
export function loadHighlighter(): Promise<LowlightInstance> {
  if (cachedLowlight) {
    return Promise.resolve(cachedLowlight);
  }
  if (!loadingPromise) {
    loadingPromise = import("lowlight").then(({ common, createLowlight }) => {
      const instance = createLowlight(common);
      cachedLowlight = instance;
      return instance;
    });
  }
  return loadingPromise;
}

export function getLoadedHighlighter(): LowlightInstance | null {
  return cachedLowlight;
}

export function parseCodeFenceInfo(rawClassName?: string): {
  language: string | null;
  filename: string | null;
  displayLabel: string;
} {
  if (!rawClassName) {
    return { language: null, filename: null, displayLabel: "text" };
  }
  const match = /language-([^\s]+)/.exec(rawClassName);
  const token = match?.[1]?.trim();
  if (!token) {
    return { language: null, filename: null, displayLabel: "text" };
  }
  const colonIdx = token.indexOf(":");
  if (colonIdx > 0 && colonIdx < token.length - 1) {
    const lang = token.slice(0, colonIdx).toLowerCase();
    const filename = token.slice(colonIdx + 1);
    return { language: lang, filename, displayLabel: lang };
  }
  const lang = token.toLowerCase();
  return { language: lang, filename: null, displayLabel: lang };
}

function resolveGrammar(instance: LowlightInstance, lang: string | null): string | null {
  if (!lang) return null;
  const normalized = lang.toLowerCase();
  if (instance.registered(normalized)) return normalized;
  const alias = LANGUAGE_ALIASES[normalized];
  if (alias && instance.registered(alias)) return alias;
  return null;
}

function hastNodeToReact(node: RootContent | ElementContent, key: string): ReactNode {
  if (node.type === "text") {
    return node.value;
  }
  if (node.type === "element") {
    const el = node as Element;
    const rawClasses = el.properties?.className;
    const className = Array.isArray(rawClasses)
      ? rawClasses.filter((c): c is string => typeof c === "string").join(" ")
      : typeof rawClasses === "string"
        ? rawClasses
        : undefined;
    const children = el.children.map((child, idx) => hastNodeToReact(child, `${key}_${idx}`));
    return createElement(el.tagName || "span", { key, className }, ...children);
  }
  return null;
}

function rootToReactNodes(root: Root): ReactNode {
  return createElement(
    Fragment,
    null,
    ...root.children.map((child, idx) => hastNodeToReact(child, `h_${idx}`)),
  );
}

/**
 * Highlights `code` synchronously if `lowlight` is already loaded and the language is
 * registered; returns `null` when plain-text fallback should be rendered.
 */
export function highlightCodeSync(
  instance: LowlightInstance | null,
  code: string,
  language: string | null,
): ReactNode | null {
  if (!instance || !code || code.length > MAX_HIGHLIGHT_CHARS) {
    return null;
  }
  const grammar = resolveGrammar(instance, language);
  if (!grammar) {
    return null;
  }
  try {
    const tree = instance.highlight(grammar, code);
    return rootToReactNodes(tree);
  } catch {
    return null;
  }
}
