// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";

// Count each external script once, including preloads and legacy fallbacks.
// Do not count chunks that are loaded only after navigating to another view.
const root = new URL("../dist/", import.meta.url);
const html = readFileSync(new URL("index.html", root), "utf8");
const chunks = new Set();
for (const [tag] of html.matchAll(/<(?:script|link)\b[^>]*>/gi)) {
  const url = tag.match(/\b(?:src|href)\s*=\s*["']\/?([^"'?#]+\.js)(?:[?#][^"']*)?["']/i)?.[1];
  if (url) chunks.add(new URL(url, root).href);
}
assert.ok(chunks.size > 0, "No JavaScript found in the exported landing page");

// Adjacent keys identify the packed columns independently of translation
// calls in views. Reject either column in the initial document or scripts.
const signatures = {
  messages: "filterRuns|taskStatusOrRunId|noMatchingRuns",
  terms: "created|queued|planning|working|prcreated",
};
function checkInitial(source, name) {
  for (const [group, signature] of Object.entries(signatures)) {
    assert.ok(!source.includes(signature), `Workspace ${group} found in initial ${name}`);
  }
}
checkInitial(html, "index.html");
let bytes = 0;
for (const chunk of chunks) {
  const source = readFileSync(new URL(chunk));
  bytes += gzipSync(source).byteLength;
  checkInitial(source, chunk);
}
const budget = 240_000;
console.log(`Initial JavaScript: ${chunks.size} files, ${bytes} bytes gzip (budget < ${budget})`);
assert.ok(bytes < budget, `Initial JavaScript must be below ${budget} bytes gzip`);

// Require positive evidence of a single deferred catalog. Missing or stale
// markers must not turn the absence check above into a silent pass.
const directory = new URL("_next/static/chunks/", root);
const catalogs = [];
for (const name of readdirSync(directory, { recursive: true }).sort()) {
  if (!name.endsWith(".js")) continue;
  const url = new URL(name, directory);
  if (chunks.has(url.href)) continue;
  const source = readFileSync(url);
  const matches = Object.values(signatures).map((signature) => source.includes(signature));
  if (!matches.some(Boolean)) continue;
  assert.ok(matches.every(Boolean), `Incomplete workspace catalog in ${name}`);
  const filename = url.pathname.split("/").at(-1);
  assert.ok(!html.includes(filename), `Workspace catalog referenced in index.html: ${filename}`);
  catalogs.push({ filename, bytes: gzipSync(source).byteLength });
}
assert.equal(catalogs.length, 1, `Expected one deferred workspace catalog, found ${JSON.stringify(catalogs)}`);
const [catalog] = catalogs;
console.log(`Workspace catalog: ${catalog.filename}, ${catalog.bytes} bytes gzip (messages + terms), 0 initial, 1 deferred`);
