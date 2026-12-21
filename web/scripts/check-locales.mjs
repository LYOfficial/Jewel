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

// Give gzip separate columns for the base text and repeated-character masks.
// All positions follow the reference keys, regardless of source file order.
function pack(values) {
  const keys = Object.keys(values[0]);
  const [zh, tw, en] = values.map((column) => keys.map((key) => column[key]));
  assert.ok([...zh, ...tw, ...en].every((text) => typeof text === "string"));
  // Keep the catalog compact without restricting punctuation in translations.
  const fields = [...keys, ...zh, ...tw, ...en];
  const [separator, repeat] = ["|", "^", "~", "\x1f", "\x1e"].filter((s) => fields.every((field) => !field.includes(s)));
  assert.ok(separator && repeat, "No unambiguous locale delimiters");
  // Mark characters shared by paired translations. Use code point indices on
  // both ends, including when strings contain emoji or supplementary Han.
  const paired = tw.map((text, i) => {
    const base = Array.from(zh[i]);
    return Array.from(text, (c, j) => (base[j] === c ? repeat : c)).join("");
  });
  return { separator, repeat, keys: keys.join(separator), zh: zh.join(separator), tw: paired.join(separator), en: en.join(separator) };
}
if (process.argv.includes("--pack")) {
  const groups = {
    messages: pack(translations.map(({ terms, errors, ...messages }) => messages)),
    terms: pack(translations.map((t) => t.terms)),
    errors: pack(translations.map((t) => t.errors)),
  };
  // Keep each language's UI strings, terms and errors adjacent in the gzip window.
  const packed = Object.fromEntries(Object.keys(groups.messages).map((key) => [
    key, Object.fromEntries(Object.entries(groups).map(([name, fields]) => [name, fields[key]])),
  ]));
  writeFileSync(new URL("../src/i18n/catalog.generated.json", import.meta.url), JSON.stringify(packed));
}
