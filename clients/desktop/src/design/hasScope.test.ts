// The rule of index.css that squares the panes' top corners under a banner
// (PERSO-95). Chromium restyles every descendant of a non-subject `:has()`
// anchor whenever an element that could match its argument is inserted or
// removed below the anchor; anchored on the inset, that was all of `<main>`
// (about 10 000 elements, 50 ms at 1 000 rows) on each reader change.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

const css = readFileSync(resolve(process.cwd(), "src/index.css"), "utf8");
const rule = /([^{}]+)\{\s*border-top-left-radius: 0;\s*border-top-right-radius: 0;\s*\}/.exec(css);
const selector = (rule?.[1] ?? "").replace(/\/\*[\s\S]*?\*\//g, "").trim().replace(/::after$/, "");

function inset(above: string): HTMLElement {
  const root = document.createElement("div");
  root.innerHTML = `<main data-slot="sidebar-inset">${above}<div data-panes=""><div><section data-pane="list"></section></div></div></main>`;
  return root;
}

describe("the banner rule of the pane corners", () => {
  it("anchors no :has() on an ancestor of the panes", () => {
    expect(selector).not.toBe("");
    expect(css).not.toMatch(/\[data-slot="sidebar-inset"\]:has\(/);
  });

  it.each([
    ["a status banner", `<div role="status"><div data-banner="reconnecting"></div></div>`],
    ["a draft in the editor", `<div role="status" data-slot="editing-banner"><div data-editing=""></div></div>`],
    ["an alert", `<div role="alert"></div>`],
    ["the narrow bar", `<div data-slot="narrow-bar"></div>`],
  ])("squares the top corners under %s", (_, above) => {
    expect(inset(above).querySelector(selector)).not.toBeNull();
  });

  it.each([
    ["nothing", ""],
    ["an empty status region", `<div role="status"></div>`],
    ["an editing banner without drafts", `<div role="status" data-slot="editing-banner"></div>`],
    ["a status banner outside the inset's own children", `<div><div role="status"><div data-banner="x"></div></div></div>`],
  ])("keeps them rounded under %s", (_, above) => {
    expect(inset(above).querySelector(selector)).toBeNull();
  });
});
