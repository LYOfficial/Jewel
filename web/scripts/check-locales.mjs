// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";

function catalog(locale) {
  const messages = JSON.parse(readFileSync(new URL(`../src/i18n/${locale}.json`, import.meta.url), "utf8"));
  const signature = {};
  for (const code of Object.keys(messages.terms)) {
    assert.equal(code, code.toLowerCase(), `${locale}: term lookup uses lowercase keys: ${code}`);
  }
  function check(key, value) {
    if (typeof value === "object") {
      for (const [name, child] of Object.entries(value)) check(`${key}.${name}`, child);
      return;
    }
    assert.ok(value.trim(), `${locale}${key}: empty translation`);
    if (locale === "en") assert.doesNotMatch(value, /\p{Script=Han}/u, key);
    else assert.doesNotMatch(value, /\b(?:Runs?|Tasks?|Issues?|Jobs?|PRs?|Agents?|Pull requests?)\b/i, key);
    signature[key] = [...value.matchAll(/\{(\d+)\}/g)].map((m) => m[1]).sort();
  }
  check("", messages);
  return { messages, signature };
}

const reference = catalog("zh-CN");
const translations = [reference.messages];
for (const locale of ["zh-TW", "en"]) {
  const { signature, messages } = catalog(locale);
  assert.deepEqual(signature, reference.signature, locale);
  translations.push(messages);
}
console.log(`Verified ${Object.keys(reference.signature).length} messages and placeholders in all three languages`);

// Group strings by language for compression. Derive every column from the
// same key order, including when a translator reordered the source file.
function pack(values) {
  const keys = Object.keys(values[0]);
  const columns = values.map((messages) => keys.map((key) => messages[key]));
  for (const column of columns) assert.ok(column.every((text) => typeof text === "string"));
  return { keys, columns };
}
if (process.argv.includes("--pack")) {
  const packed = {
    messages: pack(translations.map(({ terms, errors, ...messages }) => messages)),
    terms: pack(translations.map((t) => t.terms)),
    errors: pack(translations.map((t) => t.errors)),
  };
  writeFileSync(new URL("../src/i18n/catalog.generated.json", import.meta.url), JSON.stringify(packed));
}
