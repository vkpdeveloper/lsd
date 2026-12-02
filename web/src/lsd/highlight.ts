// Colors for code and a plain rendering of Markdown. Small on purpose: it
// only has to read well for the handful of files on the pretend disk.

import type { Style } from "./buffer";
import type { Lang } from "./fs";

export interface Span {
  text: string;
  style: Style;
}

const KW: Style = { fg: "kw" };
const STR: Style = { fg: "str" };
const NUM: Style = { fg: "num" };
const COM: Style = { fg: "faint" };
const TYPE: Style = { fg: "type" };
const PLAIN: Style = {};

const WORDS: Partial<Record<Lang, Set<string>>> = {
  rust: new Set("fn let mut pub use mod loop match if else return impl struct enum for in while as const".split(" ")),
  js: new Set("const let var function return if else for while new import export from class".split(" ")),
  sh: new Set("export eval if then else fi for do done alias source".split(" ")),
};

const COMMENT: Partial<Record<Lang, string>> = { rust: "//", js: "//", sh: "#", toml: "#", env: "#" };

const TOKEN = /("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`[^`]*`)|(\b\d[\d_.]*\b)|([A-Za-z_][A-Za-z0-9_]*)|(\s+|.)/g;

function code(line: string, lang: Lang): Span[] {
  const mark = COMMENT[lang];
  const cut = mark === undefined ? -1 : commentAt(line, mark);
  const body = cut < 0 ? line : line.slice(0, cut);
  const out: Span[] = [];
  const words = WORDS[lang];
  for (const m of body.matchAll(TOKEN)) {
    const [text, str, num, word] = m;
    let style = PLAIN;
    if (str) style = STR;
    else if (num) style = NUM;
    else if (word && words?.has(word)) style = KW;
    else if (word && /^[A-Z]/.test(word)) style = TYPE;
    out.push({ text, style });
  }
  if (cut >= 0) out.push({ text: line.slice(cut), style: COM });
  return out;
}

/// Where a comment starts, skipping a mark that sits inside a string.
function commentAt(line: string, mark: string): number {
  let quote = "";
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
    } else if (ch === '"' || ch === "'") quote = ch;
    else if (line.startsWith(mark, i)) return i;
  }
  return -1;
}

function keyValue(line: string, hide: boolean): Span[] {
  if (line.trimStart().startsWith("#")) return [{ text: line, style: COM }];
  if (line.startsWith("[")) return [{ text: line, style: KW }];
  const eq = line.indexOf("=");
  if (eq < 0) return [{ text: line, style: PLAIN }];
  const value = line.slice(eq + 1);
  return [
    { text: line.slice(0, eq), style: TYPE },
    { text: "=", style: PLAIN },
    hide ? { text: "••••••••", style: COM } : { text: value, style: /^\s*[\d.]+\s*$/.test(value) ? NUM : STR },
  ];
}

function html(line: string): Span[] {
  const out: Span[] = [];
  for (const m of line.matchAll(/(<\/?[a-zA-Z!][^\s>]*|\/?>)|("[^"]*")|([^<>"]+)/g)) {
    out.push({ text: m[0], style: m[1] ? KW : m[2] ? STR : PLAIN });
  }
  return out;
}

function css(line: string): Span[] {
  const prop = /^(\s*)([a-z-]+)(:\s*)(.*?)(;?)$/.exec(line);
  if (prop) {
    return [
      { text: prop[1], style: PLAIN },
      { text: prop[2], style: TYPE },
      { text: prop[3], style: PLAIN },
      { text: prop[4], style: /^[\d#.]/.test(prop[4]) ? NUM : STR },
      { text: prop[5], style: PLAIN },
    ];
  }
  return [{ text: line, style: line.includes("{") ? KW : PLAIN }];
}

/// One line of a file, colored. `hide` blanks the values in a `.env`.
export function highlight(line: string, lang: Lang, hide = false): Span[] {
  switch (lang) {
    case "env":
      return keyValue(line, hide);
    case "toml":
      return keyValue(line, false);
    case "html":
      return html(line);
    case "css":
      return css(line);
    case "plain":
    case "markdown":
      return [{ text: line, style: PLAIN }];
    default:
      return code(line, lang);
  }
}

export interface MdLine {
  /// What starts the line, and every line it wraps onto: a bullet, a quote bar.
  lead: string;
  rest: string;
  spans: Span[];
}

/// Markdown as it reads, not as it is typed: headings bold, bullets as dots.
export function markdown(line: string): MdLine {
  const heading = /^(#{1,6})\s+(.*)$/.exec(line);
  if (heading) {
    const style: Style = heading[1].length === 1 ? { bold: true, fg: "accent" } : { bold: true };
    return { lead: "", rest: "", spans: [{ text: heading[2], style }] };
  }
  const bullet = /^\s*[-*]\s+(.*)$/.exec(line);
  if (bullet) return { lead: "• ", rest: "  ", spans: inline(bullet[1], PLAIN) };
  const quote = /^>\s?(.*)$/.exec(line);
  if (quote) return { lead: "│ ", rest: "│ ", spans: inline(quote[1], { fg: "dim" }) };
  return { lead: "", rest: "", spans: inline(line, PLAIN) };
}

function inline(text: string, base: Style): Span[] {
  return text
    .split(/(`[^`]+`)/)
    .filter(Boolean)
    .map((part) => (part.startsWith("`") ? { text: part.slice(1, -1), style: STR } : { text: part, style: base }));
}
