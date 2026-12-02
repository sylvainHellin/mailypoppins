/// <reference types="node" />
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import ts from "typescript";
import { describe, expect, it } from "vitest";

// Vitest runs from clients/desktop (jsdom's URL cannot resolve file: URLs).
const SRC = resolve(process.cwd(), "src") + "/";
// shadcn's `components/ui` is named on its own so that no change to the walk
// can quietly exempt it; the set drops the files `components` already found.
const GUARDED = ["components", "components/ui", "app"];

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) return files(p);
    return /\.(tsx?|css)$/.test(name) && !/\.test\.tsx?$/.test(name) ? [p] : [];
  });
}

// A hex colour (#abc, #aabbcc, #aabbccdd) or an arbitrary Tailwind colour class.
const HEX = /(?<![\w&/])#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})\b/;
const ARBITRARY = /\b(?:bg|text|border|ring|outline|fill|stroke|from|to|via|shadow|decoration|caret|accent)-\[#/;
const FUNCTIONAL = /\b(?:rgba?|hsla?|oklch|oklab|lab|lch)\(\s*[\d.]/;
// A Tailwind palette class (`bg-black/10`, `text-slate-400`), which bypasses the tokens.
const PALETTE =
  /\b(?:bg|text|border|ring|fill|stroke|outline|from|to|via|shadow|decoration|divide|placeholder|caret|accent)-(?:black|white|slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)(?:-\d+)?(?:\/\d+)?\b/;

// In Tailwind 4, `outline-none` and `outline-hidden` set `--tw-outline-style:
// none`, which a width utility (`focus-visible:outline-2`) reads back as its
// style, so the focus ring a class string asks for never draws unless it also
// names the style (`focus-visible:outline-solid`). A class string is a string
// or template literal, however many lines it spans, or every string argument
// of one `cn(...)` call; its classes are compared as whole tokens.
function classStrings(source: string): { line: number; classes: Set<string> }[] {
  const file = ts.createSourceFile("guard.tsx", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const found: { line: number; classes: Set<string> }[] = [];
  const text = (node: ts.Node): string[] => {
    if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) return [node.text];
    if (ts.isTemplateExpression(node)) return [node.head.text, ...node.templateSpans.map((s) => s.literal.text)];
    return [];
  };
  const add = (node: ts.Node, parts: string[]) => {
    if (parts.length === 0) return;
    const line = file.getLineAndCharacterOfPosition(node.getStart(file)).line + 1;
    found.push({ line, classes: new Set(parts.join(" ").split(/\s+/).filter(Boolean)) });
  };
  const visit = (node: ts.Node) => {
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === "cn") {
      // Every string in the arguments, a conditional one (`on && "..."`) included, is that one class string.
      const strings = (n: ts.Node): string[] => {
        const own = text(n);
        const nested: string[] = [];
        ts.forEachChild(n, (c) => void nested.push(...strings(c)));
        return [...own, ...nested];
      };
      add(node, node.arguments.flatMap(strings));
      return;
    }
    add(node, text(node));
    ts.forEachChild(node, visit);
  };
  visit(file);
  return found;
}

function silentRings(source: string): number[] {
  return classStrings(source)
    .filter(
      ({ classes }) =>
        (classes.has("outline-none") || classes.has("outline-hidden")) &&
        [...classes].some((c) => /^focus-visible:outline-\d+$/.test(c)) &&
        !classes.has("focus-visible:outline-solid"),
    )
    .map(({ line }) => line);
}

describe("the colour guard", () => {
  it("finds no palette value in src/components, src/components/ui or src/app", () => {
    const offenders: string[] = [];
    const scanned = new Set(GUARDED.flatMap((dir) => files(join(SRC, dir))));
    expect([...scanned].some((f) => f.includes("/components/ui/"))).toBe(true);
    for (const file of scanned) {
      readFileSync(file, "utf8")
        .split("\n")
        .forEach((line, i) => {
          if (HEX.test(line) || ARBITRARY.test(line) || FUNCTIONAL.test(line) || PALETTE.test(line)) {
            offenders.push(`${file.slice(SRC.length)}:${i + 1}: ${line.trim()}`);
          }
        });
    }
    expect(offenders).toEqual([]);
  });

  it("finds no focus ring that `outline-none` silences", () => {
    const offenders = [...new Set(GUARDED.flatMap((dir) => files(join(SRC, dir))))]
      .filter((file) => /\.tsx?$/.test(file))
      .flatMap((file) => silentRings(readFileSync(file, "utf8")).map((line) => `${file.slice(SRC.length)}:${line}`));
    expect(offenders).toEqual([]);
  });

  it("finds a silenced focus ring in a whole class string, by whole classes", () => {
    const ring = "focus-visible:outline-2 focus-visible:outline-ring";
    expect(silentRings(`<div className="outline-none ${ring}" />`)).toEqual([1]);
    expect(silentRings(`<div className="outline-hidden ${ring}" />`)).toEqual([1]);
    expect(silentRings(`const a = 1;\nconst c = \`p-1 outline-none\n  ${ring} \${x}\`;`)).toEqual([2]);
    expect(silentRings(`<div\n  className="outline-none\n    ${ring}"\n/>`)).toEqual([2]);
    expect(silentRings(`cn("outline-none", "${ring}", className)`)).toEqual([1]);
    expect(silentRings(`cn("outline-none", on && "${ring}")`)).toEqual([1]);
    expect(silentRings(`cn("outline-none ${ring}", on ? "focus-visible:outline-solid" : "")`)).toEqual([]);
    expect(silentRings(`<div className="outline-none ${ring} dark:focus-visible:outline-solid" />`)).toEqual([1]);
    expect(silentRings(`const c = \`outline-none ${ring}\n  focus-visible:outline-solid\`;`)).toEqual([]);
    expect(silentRings(`cn("outline-none ${ring}", "focus-visible:outline-solid")`)).toEqual([]);
    expect(silentRings(`<div className="outline-none focus-visible:ring-3" />`)).toEqual([]);
    expect(silentRings(`<div className="focus:outline-none ${ring}" />`)).toEqual([]);
  });

  it("catches what it is meant to catch", () => {
    expect(HEX.test('className="text-[#FF6700]"')).toBe(true);
    expect(ARBITRARY.test('className="bg-[#0C1B33]"')).toBe(true);
    expect(FUNCTIONAL.test("color: rgb(12, 27, 51)")).toBe(true);
    expect(HEX.test('href="#top"')).toBe(false);
    expect(PALETTE.test('className="fixed inset-0 bg-black/10"')).toBe(true);
    expect(PALETTE.test('className="text-slate-400"')).toBe(true);
    expect(PALETTE.test('className="ring-white"')).toBe(true);
    expect(PALETTE.test('className="bg-overlay text-muted-foreground"')).toBe(false);
  });
});
