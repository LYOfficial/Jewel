// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";

// Count each external script once, including preloads and legacy fallbacks.
// Do not count chunks that are loaded only after navigating to another view.
const root = new URL("../dist/", import.meta.url);
const html = readFileSync(new URL("index.html", root), "utf8");
const chunks = new Set();
for (const [tag] of html.matchAll(/<(?:script|link)\b[^>]*>/gi)) {
  const url = tag.match(/\b(?:src|href)=["']\/?([^"'?#]+\.js)(?:[?#][^"']*)?["']/i)?.[1];
  if (url) chunks.add(url);
}
assert.ok(chunks.size > 0, "No JavaScript found in the exported landing page");
let bytes = 0;
for (const chunk of chunks) bytes += gzipSync(readFileSync(new URL(chunk, root))).byteLength;
console.log(`Initial JavaScript: ${chunks.size} files, ${bytes} bytes gzip (budget < 300000)`);
assert.ok(bytes < 300_000, "Initial JavaScript exceeded the 300 KB budget");
