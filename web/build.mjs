import { build, transform } from "esbuild";
import { readFile, mkdir, writeFile } from "node:fs/promises";
const css = (
  await transform(await readFile("src/style.css", "utf8"), {
    loader: "css",
    minify: true,
  })
).code.trim();
await mkdir("dist", { recursive: true });
const html = (title, js) =>
  `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; font-src 'none'; base-uri 'none'; form-action 'none'"><title>${title}</title><style>${css}</style></head><body><div class="notices"><p id="status" class="notice" role="status" aria-live="polite" aria-atomic="true"></p><p id="alert" class="notice warning" role="alert" aria-live="assertive" aria-atomic="true"></p><p id="live" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></p></div><main id="app">Loading…</main><script>${js.replaceAll("</script", "<\\/script")}</script></body></html>`;
{
  const card = "card";
  const r = await build({
    entryPoints: ["src/main.ts"],
    bundle: true,
    write: false,
    minify: true,
    format: "iife",
    legalComments: "none",
  });
  const output = html(`Stagecoach ${card}`, r.outputFiles[0].text);
  // A regression ceiling with room to grow, mirrored in web/tests/invariants.test.ts and
  // crates/mcp/tests/registry.rs; the strict CSP above is what keeps the card safe, not its size.
  if (Buffer.byteLength(output) >= 128 * 1024) throw Error(`${card} exceeds 128 KiB`);
  console.log(`${card}: ${Buffer.byteLength(output)} bytes`);
  await writeFile(`dist/${card}.html`, output);
}
const preview = await build({
  entryPoints: ["src/preview.ts"],
  bundle: true,
  write: false,
  format: "iife",
  minify: true,
});
await writeFile(
  "preview.html",
  html("Stagecoach card preview", preview.outputFiles[0].text),
);
