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

// Store each key once. Follow the reference keys even if a translator reordered a file.
function pack(values) {
  if (typeof values[0] === "string") return values;
  return Object.fromEntries(Object.keys(values[0]).map((key) => [key, pack(values.map((value) => value[key]))]));
}
if (process.argv.includes("--pack")) {
  writeFileSync(new URL("../src/i18n/catalog.generated.json", import.meta.url), JSON.stringify(pack(translations)));
}
