import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync, existsSync } from "node:fs";
import { JSDOM } from "jsdom";
import { renderCard } from "../src/render";
import { palettes } from "../src/theme";
import * as f from "../src/fixtures";
import type { Bridge, Data } from "../src/ui";

const srcDir = new URL("../src/", import.meta.url);
const tsFiles = readdirSync(srcDir).filter((name) => name.endsWith(".ts") && !name.endsWith(".d.ts"));
const readSrc = (name: string) => readFileSync(new URL(name, srcDir), "utf8");

function stripComments(code: string): string {
  return code
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/(^|[^:])\/\/.*$/gm, "$1");
}

function relativeLuminance(hex: string): number {
  const clean = hex.replace("#", "");
  const full = clean.length === 3 ? clean.split("").map((c) => c + c).join("") : clean;
  const rgb = [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16) / 255);
  const linear = rgb.map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2];
}

function contrastRatio(fg: string, bg: string): number {
  const [l1, l2] = [relativeLuminance(fg), relativeLuminance(bg)].sort((a, b) => b - a);
  return (l1 + 0.05) / (l2 + 0.05);
}

test("web/src forbids HTML injection, client-side durable storage, and network calls", () => {
  const forbidden: [RegExp, string][] = [
    [/\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/, "HTML injection API"],
    [/\b(?:eval|Function)\s*\(/, "dynamic code execution"],
    [/\b(?:localStorage|sessionStorage|indexedDB|document\.cookie)\b/, "client-side durable state"],
    [/\b(?:fetch|XMLHttpRequest|WebSocket|EventSource)\b/, "network call"],
    [/https?:\/\//i, "external URL"],
    [/createElement\s*\(\s*["']select["']\s*\)/, "<select> element"],
  ];
  for (const name of tsFiles) {
    if (name === "fixtures.ts" || name === "preview.ts") continue;
    const code = stripComments(readSrc(name));
    for (const [pattern, label] of forbidden) {
      assert.equal(pattern.test(code), false, `${name} must not use ${label}`);
    }
  }
});

test("style.css enforces host styling, touch targets, focus visibility, and no floating/scroll/gradient traps", () => {
  const css = readSrc("style.css");
  for (const [pattern, label] of [
    [/(?:linear|radial|conic)-gradient/i, "CSS gradient"],
    [/@font-face/i, "custom font"],
    [/@import/i, "external stylesheet import"],
    [/url\s*\(/i, "external asset URL"],
    [/position\s*:\s*fixed/i, "fixed floating overlay"],
    [/overflow(?:-[xy])?\s*:\s*(?:auto|scroll)/i, "inner scrollbar"],
  ] as [RegExp, string][]) {
    assert.equal(pattern.test(css), false, `style.css must not contain ${label}`);
  }
  assert.match(css, /@media\s*\(pointer:\s*coarse\)[\s\S]*--tap:\s*44px/, "44px touch targets on coarse pointers");
  const linkRule = css.match(/\.link\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(linkRule, /display:\s*block/, ".link uses block display");
  assert.match(linkRule, /min-height:\s*max\(24px,\s*var\(--tap\)\)/, ".link enforces >= 24px and --tap minimum height");
  assert.match(linkRule, /min-width:\s*24px/, ".link enforces >= 24px minimum width");
  assert.match(linkRule, /padding:\s*4px\s+0/, ".link uses compact 4px vertical padding");
  assert.match(linkRule, /white-space:\s*normal/, ".link allows multiline wrapping");
  assert.match(linkRule, /overflow-wrap:\s*anywhere/, ".link breaks long unbroken tokens");
  assert.equal(/min-height:\s*0\b/.test(linkRule), false, ".link must not reset min-height to 0");
  assert.equal(/margin\s*:\s*-/.test(linkRule), false, ".link must not use negative margin");
  assert.match(css, /:focus-visible\s*\{/, "visible keyboard focus style");
  assert.match(css, /--safe-top[\s\S]*--safe-right[\s\S]*--safe-bottom[\s\S]*--safe-left/, "root honors safeAreaInsets");
  assert.match(css, /--sticky-h:\s*0px/, "root defines --sticky-h default");
  assert.match(css, /--composer-clearance:\s*152px/, "root defines fullscreen bottom composer clearance");
  const stickyRule = css.match(/\.sticky\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(stickyRule, /top:\s*var\(--safe-top,\s*0px\)/, ".sticky pins to top safe area, never the bottom composer");
  assert.doesNotMatch(stickyRule, /(?:^|[;{\s])bottom:/, ".sticky must not pin to bottom where host composers float");
  assert.match(css, /main\.full\s*\{[^}]*padding-bottom:\s*calc\(max\(var\(--safe-bottom,\s*0px\),\s*var\(--composer-clearance\)\)\s*\+\s*12px\)/, "fullscreen main reserves bottom clearance above floating host composers");
  assert.match(css, /scroll-padding-top:\s*calc\(var\(--sticky-h,\s*0px\)\s*\+\s*var\(--safe-top,\s*0px\)\s*\+\s*8px\)/, "html reserves top scroll padding for sticky bar");
  assert.match(css, /scroll-margin-top:\s*calc\(var\(--sticky-h,\s*0px\)\s*\+\s*var\(--safe-top,\s*0px\)\s*\+\s*8px\)/, "interactive rows reserve top scroll margin for sticky bar");
  const srOnlyRule = css.match(/\.sr-only\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(srOnlyRule, /position:\s*absolute/, ".sr-only positions off-flow without fixed positioning");
  assert.match(srOnlyRule, /overflow:\s*hidden/, ".sr-only hides overflow");
  assert.match(srOnlyRule, /clip-path:\s*inset\(50%\)/, ".sr-only clips visual rendering");
  assert.match(srOnlyRule, /white-space:\s*nowrap/, ".sr-only prevents line wrapping");
  assert.match(css, /\.subject\s*\{[^}]*white-space:\s*normal[^}]*overflow-wrap:\s*anywhere/, ".subject wraps cleanly without single-line clipping");
  assert.doesNotMatch(css, /\.subject\s*\{[^}]*(?:text-overflow:\s*ellipsis|white-space:\s*nowrap)/, ".subject must not clip with ellipsis or nowrap");
  assert.match(css, /\.row\s*>\s*\.meta\s*\{[^}]*overflow-wrap:\s*anywhere/, ".row > .meta wraps cleanly");
  assert.doesNotMatch(css, /\.row\s*>\s*\.meta\s*\{[^}]*(?:max-width:\s*40%|text-overflow:\s*ellipsis|white-space:\s*nowrap)/, ".row > .meta must not cap at 40% or clip");
  assert.match(css, /\.link\s*\{[^}]*display:\s*block/, ".link uses block layout for target sizing");
  assert.match(css, /\.link\s*\{[^}]*min-width:\s*24px/, ".link enforces 24px minimum target width");
  assert.match(css, /\.link\s*\{[^}]*min-height:\s*max\(24px,\s*var\(--tap\)\)/, ".link enforces >= 24px minimum touch target height");
  assert.match(css, /dl\s*\{[^}]*grid-template-columns:\s*fit-content\(45%\)\s+minmax\(0,\s*1fr\)/, "dl caps dt track at 45% with fit-content on wide viewports");
  assert.match(css, /dt\s*\{[^}]*overflow-wrap:\s*anywhere/, "dt allows wrapping long labels");
  assert.match(css, /@media\s*\(max-width:\s*420px\)[\s\S]*dl\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\)/, "dl stacks to a single column below 420px");
});

test("fallback light and dark palettes meet WCAG AA contrast (>= 4.5:1) and match test snapshots", () => {
  for (const mode of ["light", "dark"] as const) {
    const palette = palettes[mode];
    const snapshot = JSON.parse(readFileSync(new URL(`./${mode}.json`, import.meta.url), "utf8"));
    for (const [key, value] of Object.entries(snapshot)) {
      assert.equal(palette[key as keyof typeof palette], value, `${mode}.${key} drifted from ${mode}.json`);
    }
    for (const fg of ["text", "muted", "accent", "warning", "ok"] as const) {
      const ratio = contrastRatio(palette[fg], palette.surface);
      assert.ok(ratio >= 4.5, `${mode} ${fg} (${palette[fg]}) on surface (${palette.surface}) contrast ${ratio.toFixed(2)} < 4.5`);
    }
    for (const fg of ["text", "accent"] as const) {
      const ratio = contrastRatio(palette[fg], palette.tint);
      assert.ok(ratio >= 4.5, `${mode} ${fg} (${palette[fg]}) on tint (${palette.tint}) contrast ${ratio.toFixed(2)} < 4.5`);
    }
    for (const bg of ["surface", "tint"] as const) {
      const ratio = contrastRatio(palette.edge, palette[bg]);
      assert.ok(ratio >= 3, `${mode} edge (${palette.edge}) on ${bg} (${palette[bg]}) contrast ${ratio.toFixed(2)} < 3`);
    }
    // Active segmented pill uses --strong (fallback --ink / palette.text) and --on-strong (fallback --surface / palette.surface).
    const activeFillRatio = contrastRatio(palette.text, palette.surface);
    assert.ok(activeFillRatio >= 3, `${mode} active segmented fill (${palette.text}) vs surface (${palette.surface}) contrast ${activeFillRatio.toFixed(2)} < 3.0`);
    const activeTextRatio = contrastRatio(palette.surface, palette.text);
    assert.ok(activeTextRatio >= 4.5, `${mode} active segmented text (${palette.surface}) on fill (${palette.text}) contrast ${activeTextRatio.toFixed(2)} < 4.5`);
  }
});

test("segmented active toggles use inverted high-contrast tokens, non-color cues, focus stacking, and forced-colors", () => {
  const css = readSrc("style.css");
  assert.match(css, /\.segmented\s+button\s*\{[^}]*display:\s*inline-flex[^}]*align-items:\s*center[^}]*gap:\s*6px/, "segmented buttons align icon and label with inline-flex");
  assert.match(css, /\.segmented\s+button:focus-visible\s*\{[^}]*position:\s*relative[^}]*z-index:\s*1/, "focused segment elevates above adjacent borders");
  assert.match(
    css,
    /\.segmented\s+\.on\s*,\s*\.segmented\s+button\[aria-pressed="true"\]\s*\{[^}]*--container:\s*var\(--strong\)[^}]*color:\s*var\(--on-strong\)[^}]*border-color:\s*var\(--strong\)[^}]*font-weight:\s*var\(--bold\)/,
    "active segmented toggle fills with --strong through its container, --on-strong, matching border, and --bold weight",
  );
  assert.match(
    css,
    /\.segmented\s+\.on::before\s*,\s*\.segmented\s+button\[aria-pressed="true"\]::before\s*\{[^}]*content:\s*""[^}]*border-right:[^}]*currentColor[^}]*border-bottom:[^}]*currentColor[^}]*rotate\(45deg\)/,
    "active segmented toggle defines a pure CSS ::before geometric checkmark",
  );
  assert.match(
    css,
    /@media\s*\(forced-colors:\s*active\)\s*\{[\s\S]*?\.segmented\s+\.on\s*,\s*\.segmented\s+button\[aria-pressed="true"\]\s*\{[^}]*background:\s*Highlight[^}]*color:\s*HighlightText/,
    "forced-colors mode preserves active segmented toggle with Highlight and HighlightText",
  );
});

test("main.ts declares both inline and fullscreen display modes and registers no app tools", () => {
  const main = stripComments(readSrc("main.ts"));
  assert.match(main, /availableDisplayModes:\s*\[\s*"inline"\s*,\s*"fullscreen"\s*\]/);
  assert.equal(/registerTool|oncalltool/i.test(main), false, "app tools are unused");
});

test("no view renders a search box, text composer, form, or select; model context excludes bodies and tokens", async () => {
  const all = {
    mail: f.mailFixture,
    read: f.readFixture,
    moves: f.moveFixture,
    recent: f.recentFixture,
    pending: f.pendingFixture,
    uncertain: f.uncertainFixture,
    agenda: f.agendaFixture,
    week: f.weekFixture,
    todos: f.todoFixture,
    matter: f.matterFixture,
    deck: f.deckFixture,
    review: f.reviewFixture,
  };
  const dom = new JSDOM("<!doctype html><html><head></head><body><main></main></body></html>");
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.querySelector("main")!;
  const contextPayloads: string[] = [];
  const messages: string[] = [];
  let host: Data = { locale: "en", displayMode: "fullscreen", availableDisplayModes: ["inline", "fullscreen"] };
  const bridge: Bridge = {
    getHostContext: () => host,
    callServerTool: async () => ({ structuredContent: { view: "changes", sets: f.page([]), pending: f.page([]) } }),
    updateModelContext: async (p) => void contextPayloads.push(p.content[0].text),
    sendMessage: async (p) => { messages.push(p.content[0].text); return {}; },
    requestDisplayMode: async (p) => ({ mode: p.mode }),
  };

  for (const mode of ["inline", "fullscreen"] as const) {
    host.displayMode = mode;
    for (const [name, data] of Object.entries(all)) {
      await renderCard(root, structuredClone(data), bridge);
      assert.equal(
        root.querySelectorAll('select, form, input:not([type="checkbox"]), textarea').length,
        0,
        `${name}/${mode} must not render search/composer/select controls`,
      );
    }
  }

  // Trigger selection + reply handoff and verify model-context and sendMessage invariants.
  host.displayMode = "fullscreen";
  await renderCard(root, structuredClone(f.mailFixture), bridge);
  // The status card opens on the deck (nothing to select there); the list is one tap away.
  [...root.querySelectorAll("button")].find((b) => b.textContent === "List")!.click();
  await new Promise((r) => setTimeout(r, 0));
  const box = root.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  box.checked = true;
  box.dispatchEvent(new window.Event("change"));
  await new Promise((r) => setTimeout(r, 0));
  const reply = [...root.querySelectorAll("button")].find((b) => b.textContent === "Reply")!;
  reply.click();
  await new Promise((r) => setTimeout(r, 0));

  assert.ok(contextPayloads.length > 0, "selection updates model context");
  for (const raw of contextPayloads) {
    assert.equal(/"(?:body|body_text|card_token|card_tokens|token)"/i.test(raw), false, `leaked private field in context: ${raw}`);
  }
  assert.ok(messages.length > 0, "reply sends user handoff message");
  for (const msg of messages) {
    assert.ok(msg.length <= 8000, `sendMessage exceeds 8000 chars: ${msg.length}`);
  }
});

test("a missing optional or blank display field leaves no empty placeholder on screen", async () => {
  const wire = readFileSync(new URL("../src/wire.d.ts", import.meta.url), "utf8");
  // A name some row type requires (an event's `end`) is never swept out of the rows that need it,
  // even where another row type may leave it out.
  const required = new Set([...wire.matchAll(/(\w+)":\s*string/g)].map((m) => m[1]));
  const optional = new Set([...wire.matchAll(/(\w+)"\?:\s*string/g)].map((m) => m[1]).filter((name) => !required.has(name)));
  assert.ok(optional.size >= 6, `only ${optional.size} optional string fields found in wire.d.ts`);
  const all: Record<string, Data> = {
    mail: f.mailFixture,
    read: f.readFixture,
    moves: f.moveFixture,
    recent: f.recentFixture,
    pending: f.pendingFixture,
    uncertain: f.uncertainFixture,
    agenda: f.agendaFixture,
    week: f.weekFixture,
    todos: f.todoFixture,
    matter: f.matterFixture,
    deck: f.deckFixture,
    review: f.reviewFixture,
  };
  const dom = new JSDOM("<!doctype html><html><head></head><body><main></main></body></html>");
  Object.assign(globalThis, { window: dom.window, document: dom.window.document });
  const root = document.querySelector("main")!;
  const host: Data = { locale: "en", displayMode: "fullscreen", availableDisplayModes: ["inline", "fullscreen"] };
  const bridge: Bridge = {
    getHostContext: () => host,
    callServerTool: async () => ({ structuredContent: { view: "changes", sets: f.page([]), pending: f.page([]) } }),
    updateModelContext: async () => {},
    sendMessage: async () => ({}),
    requestDisplayMode: async (p) => ({ mode: p.mode }),
  };
  const stringLeaves = (o: unknown, path: string[] = [], out: string[][] = []): string[][] => {
    if (o && typeof o === "object") {
      if (Array.isArray(o)) o.forEach((v, i) => stringLeaves(v, [...path, String(i)], out));
      else for (const [k, v] of Object.entries(o)) stringLeaves(v, [...path, k], out);
    } else if (typeof o === "string") out.push(path);
    return out;
  };
  const blank = new Set(["calendar", "place", "description", "next_step", "label", "folder", "sender", "subject", "title", "status"]);
  const at = (o: Data, path: string[]) => {
    let node = o;
    for (const k of path.slice(0, -1)) node = node[k];
    return [node, path[path.length - 1]] as const;
  };
  const variants = (data: Data) => {
    const out: [string, Data][] = [];
    for (const path of stringLeaves(data)) {
      const field = path[path.length - 1];
      if (optional.has(field) || blank.has(field)) {
        const variant = structuredClone(data);
        const [node, key] = at(variant, path);
        if (optional.has(field)) delete node[key];
        else node[key] = "";
        out.push([path.join("."), variant]);
      }
    }
    return out;
  };
  const artifacts: Record<string, RegExp> = {
    "empty brackets": /\(\s*\)|\[\]|\{\}/,
    "a space just inside brackets": /\(\s|\s\)/,
    "a space before a comma": /\s,/,
    "an empty list item": /,\s*,|^\s*,|,\s*$/,
    "a dangling separator": /·\s*·|^\s*·|·\s*$/,
    "repeated spaces": /[ \t]{2,}/,
  };
  let checked = 0;
  for (const mode of ["inline", "fullscreen"] as const) {
    host.displayMode = mode;
    for (const [name, data] of Object.entries(all)) {
      for (const [field, variant] of variants(data)) {
        await renderCard(root, variant, bridge); // a missing or blank field must not break rendering either
        checked++;
        for (const el of root.querySelectorAll("*")) {
          if (el.closest("pre")) continue; // message bodies keep their own whitespace
          const text = el.textContent ?? "";
          for (const [kind, re] of Object.entries(artifacts)) {
            assert.equal(re.test(text), false, `${name}/${mode} with ${field} missing or blank: ${kind} in "${text.slice(0, 80)}"`);
          }
        }
      }
    }
  }
  assert.ok(checked >= 150, `the sweep covered only ${checked} field variants`);
});

test("built card.html enforces strict CSP and < 128 KiB size budget", () => {
  const distPath = new URL("../dist/card.html", import.meta.url);
  if (!existsSync(distPath)) return;
  const html = readFileSync(distPath, "utf8");
  // The same ceiling web/build.mjs enforces and crates/mcp/tests/registry.rs mirrors.
  assert.ok(Buffer.byteLength(html) < 128 * 1024, "dist/card.html exceeds 128 KiB");
  assert.match(html, /default-src 'none'/);
  assert.match(html, /connect-src 'none'/);
  assert.match(html, /font-src 'none'/);
  const dom = new JSDOM(html);
  const main = dom.window.document.getElementById("app")!;
  assert.equal(main.getAttribute("aria-live"), null, "<main id='app'> must not carry aria-live");
  const status = dom.window.document.getElementById("status")!;
  const alert = dom.window.document.getElementById("alert")!;
  const live = dom.window.document.getElementById("live")!;
  assert.equal(main.contains(status), false, "status live region must be outside <main>");
  assert.equal(main.contains(alert), false, "alert live region must be outside <main>");
  assert.equal(main.contains(live), false, "sr-only live region must be outside <main>");
  assert.equal(status.getAttribute("role"), "status");
  assert.equal(status.getAttribute("aria-live"), "polite");
  assert.equal(status.getAttribute("aria-atomic"), "true");
  assert.equal(alert.getAttribute("role"), "alert");
  assert.equal(alert.getAttribute("aria-live"), "assertive");
  assert.equal(alert.getAttribute("aria-atomic"), "true");
  assert.equal(live.classList.contains("sr-only"), true, "#live must carry sr-only class");
  assert.equal(live.getAttribute("role"), "status");
  assert.equal(live.getAttribute("aria-live"), "polite");
  assert.equal(live.getAttribute("aria-atomic"), "true");
  assert.equal(live.textContent, "", "#live starts empty");
});

test("leaf views obey the unidirectional render.ts -> views -> ui/i18n/wire boundary", () => {
  const allowedLeafImports = new Set(["./ui", "./labels", "./i18n", "./wire"]);
  for (const view of ["mail", "agenda", "changes"]) {
    const code = stripComments(readSrc(`${view}.ts`));
    const specifiers = [...code.matchAll(/from\s+["']([^"']+)["']/g)].map((m) => m[1]);
    for (const spec of specifiers)
      assert.ok(allowedLeafImports.has(spec), `${view}.ts must only import shared primitives/i18n/wire, not ${spec}`);
  }
  // render.ts is the sole module that imports the leaf views.
  for (const name of tsFiles) {
    if (name === "render.ts") continue;
    const code = stripComments(readSrc(name));
    assert.doesNotMatch(code, /from\s+["']\.\/(?:mail|agenda|changes)["']/, `${name} must not import a leaf view directly`);
  }
});

test(".nav top-level tab bar is M3 primary tabs: a rounded 3px accent indicator, tonal count badge, focus-visible and forced-colors support", () => {
  const css = readSrc("style.css");
  const navRule = css.match(/\.nav\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(navRule, /display:\s*flex/);
  assert.match(navRule, /flex-wrap:\s*wrap/);
  assert.match(navRule, /border-bottom:\s*var\(--border-width-regular,\s*1px\)\s+solid\s+var\(--line\)/);
  assert.doesNotMatch(navRule, /background:/, ".nav bar has no pill background fill");
  const buttonRule = css.match(/\.nav\s+button\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(buttonRule, /border:\s*0/, "tabs are text on the bar, not outlined buttons");
  assert.match(buttonRule, /min-height:\s*var\(--tap\)/);
  assert.match(buttonRule, /color:\s*var\(--muted\)/);
  assert.match(css, /@media\s*\(pointer:\s*coarse\)\s*\{\s*\.nav\s+button\s*\{[^}]*min-height:\s*max\(44px,\s*var\(--tap\)\)/, "tabs grow to a 44px target on touch");
  const activeRule = css.match(/\.nav\s+button\[aria-current="page"\][^{]*\{[^}]*\}/)?.[0] ?? "";
  assert.match(activeRule, /color:\s*var\(--ink\)/);
  assert.match(activeRule, /font-weight:\s*var\(--bold\)/);
  assert.match(activeRule, /position:\s*relative/, "the active tab anchors its indicator");
  const indicator = css.match(/\.nav\s+button\[aria-current="page"\]::after\s*,\s*\.nav\s+\.on::after\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(indicator, /position:\s*absolute/);
  assert.match(indicator, /height:\s*3px/);
  assert.match(indicator, /border-radius:\s*3px\s+3px\s+0\s+0/, "the indicator is rounded on top like M3's primary tab");
  assert.match(indicator, /bottom:\s*0/);
  assert.match(indicator, /background:\s*var\(--accent\)/);
  assert.doesNotMatch(css, /\.nav\s+\.on::before/, ".nav active state has no segmented checkmark");
  const countRule = css.match(/\.nav\s+\.count\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(countRule, /border-radius:\s*var\(--border-radius-full,\s*999px\)/, "the count is a pill badge");
  assert.match(countRule, /background:\s*var\(--surface-container\)/, "tonal, from the host's colors");
  assert.match(countRule, /color:\s*inherit/);
  assert.match(
    css,
    /@media\s*\(forced-colors:\s*active\)\s*\{\s*\.nav\s+button\[aria-current="page"\]::after\s*,\s*\.nav\s+\.on::after\s*\{[^}]*background:\s*Highlight/,
    "forced-colors active nav button keeps a visible Highlight indicator",
  );
  assert.match(css, /@media\s*\(forced-colors:\s*active\)\s*\{[^}]*\.nav\s+button[^}]*\}[^}]*\.nav\s+\.count\s*\{[^}]*border:[^}]*CanvasText/, "the count badge keeps an outline in forced colors");
  assert.match(css, /\.nav\s+button:focus-visible[^{]*\{|\.nav[^{]*:focus-visible|:focus-visible\s*\{[^}]*outline:/, "keyboard focus outline remains visible");
});

test("style.css is a Material Design 3 layer in pure CSS: tonal surfaces, state layers, cards, callouts and a four-tier button hierarchy", () => {
  const css = readSrc("style.css");
  const root = css.match(/:root\s*\{[^}]*\}/)?.[0] ?? "";
  // Host colors stay primary: every M3 token is derived from them with color-mix, never a second palette or a gradient.
  assert.match(root, /--surface-low:\s*color-mix\(in srgb,\s*var\(--ink\)\s*3%,\s*var\(--surface\)\)/);
  assert.match(root, /--surface-container:\s*color-mix\(in srgb,\s*var\(--ink\)\s*5%,\s*var\(--surface\)\)/);
  assert.match(root, /--surface-high:\s*color-mix\(in srgb,\s*var\(--ink\)\s*8%,\s*var\(--surface\)\)/);
  assert.match(root, /--state-hover:\s*color-mix\(in srgb,\s*currentColor\s+8%,\s*transparent\)/);
  assert.match(root, /--state-active:\s*color-mix\(in srgb,\s*currentColor\s+12%,\s*transparent\)/);
  assert.match(root, /--color-background-primary/, "the host's background stays the surface");
  assert.match(root, /--color-text-primary/, "the host's text color stays the ink");
  assert.match(css, /--fallback-surface/, "the AA fallback palettes stay");
  const card = css.match(/\.card\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(card, /background:\s*var\(--surface-low\)/);
  assert.match(card, /border:\s*var\(--border-width-regular,\s*1px\)\s+solid\s+var\(--line\)/);
  assert.match(card, /border-radius:\s*var\(--border-radius-lg,\s*12px\)/);
  assert.match(card, /padding:\s*16px/);
  assert.match(card, /margin-top:\s*12px/);
  const callout = css.match(/\.callout\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(callout, /background:\s*var\(--tint\)/);
  assert.match(callout, /color:\s*var\(--ink\)/);
  assert.match(callout, /border-radius:\s*var\(--radius\)/);
  assert.match(callout, /padding:\s*10px\s+12px/);
  assert.match(callout, /margin:\s*10px\s+0/);
  const button = css.match(/\nbutton\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(button, /border-radius:\s*var\(--border-radius-full,\s*999px\)/, "buttons are pills");
  assert.match(button, /background:\s*var\(--container\)/, "a button fills with its container color");
  assert.match(button, /min-height:\s*var\(--tap\)/);
  assert.match(css, /button, textarea, input\[type="text"\]\s*\{[^}]*border:\s*var\(--border-width-regular,\s*1px\)\s+solid\s+var\(--edge\)/, "outlined buttons, textareas and text inputs share one crisp edge");
  const hover = css.match(/button:hover:not\(:disabled\)\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(hover, /background:\s*color-mix\(in srgb,\s*currentColor\s+8%,\s*var\(--container\)\)/, "hover is a state layer mixed into the container, not a gradient");
  const active = css.match(/button:active:not\(:disabled\)\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(active, /background:\s*color-mix\(in srgb,\s*currentColor\s+12%,\s*var\(--container\)\)/);
  const primary = css.match(/\.primary\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(primary, /--container:\s*var\(--strong\)/);
  assert.match(primary, /color:\s*var\(--on-strong\)/);
  assert.match(primary, /border-color:\s*var\(--strong\)/);
  assert.match(primary, /font-weight:\s*var\(--bold\)/);
  const tonal = css.match(/\.tonal\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(tonal, /--container:\s*var\(--tint\)/);
  assert.match(tonal, /color:\s*var\(--accent\)/);
  assert.match(tonal, /border-color:\s*transparent/);
  assert.match(css, /@media\s*\(forced-colors:\s*active\)\s*\{[^@]*?\.tonal[^}]*\{[^}]*border-color:\s*ButtonText/, "tonal buttons regain a border in forced colors");
  const text = css.match(/\.text\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(text, /border-color:\s*transparent/);
  assert.match(text, /padding:\s*4px\s+10px/, "text buttons keep minimal padding");
  const chip = css.match(/\.chip\s*\{[^}]*\}/)?.[0] ?? "";
  assert.match(chip, /border-radius:\s*var\(--radius\)/, "chips are 8px, not pills");
  assert.match(chip, /padding:\s*2px\s+10px/, "chips are compact");
  assert.match(css, /\.segmented\s+button\s*\{[^}]*border-radius:\s*0/, "segmented buttons keep their joined shape");
  assert.match(css, /\.nav\s+button\s*\{[^}]*border:\s*0/, "tabs keep their own shape");
  assert.match(css, /\.link\s*\{[^}]*border:\s*0/, "links keep their own shape");
  const input = css.match(/textarea, input\[type="text"\]\s*\{[^}]*\}/g) ?? [];
  assert.ok(input.some((r) => /padding:\s*8px\s+10px/.test(r)), "text inputs share the textarea's padding");
  assert.ok(input.some((r) => /width:\s*100%/.test(r)), "text inputs are full width");
  assert.match(css, /input\[type="text"\]\s*\{[^}]*min-height:\s*var\(--tap\)/);
  assert.match(css, /\.field-label\s+\+\s*textarea,\s*\.field-label\s+\+\s*input\s*\{[^}]*margin-top:\s*4px/);
  assert.doesNotMatch(css, /--container:[^;]*gradient/, "containers are colors, never gradients");
});
