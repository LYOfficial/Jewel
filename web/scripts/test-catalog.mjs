// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { unpack, unpackGroup } from "../src/i18n/unpack.ts";

const read = (name) => JSON.parse(readFileSync(new URL(`../src/i18n/${name}.json`, import.meta.url), "utf8"));
const catalog = read("catalog.generated");
for (const [column, locale] of ["zh-CN", "zh-TW", "en"].entries()) {
  const { terms, errors, ...messages } = read(locale);
  for (const [name, expected] of Object.entries({ messages, terms, errors })) {
    const values = Object.entries(unpackGroup(catalog, name)).map(([k, v]) => [k, v[column]]);
    assert.deepEqual(Object.fromEntries(values), expected, `${locale}: ${name}`);
  }
}
assert.deepEqual(unpack({ keys: "key|next", zh: "🌍a字|二", tw: "^b^|^三", en: "word|more", separator: "|", repeat: "^" }), {
  key: ["🌍a字", "🌍b字", "word"],
  next: ["二", "二三", "more"],
});
console.log("All generated messages, terms and errors match the three source catalogs");
