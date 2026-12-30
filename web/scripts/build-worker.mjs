// SPDX-License-Identifier: GPL-3.0-or-later
import { readFileSync, writeFileSync } from "node:fs";

// The worker contains only the public fallback. No account-specific HTML, app
// chunks or API responses are needed in Cache Storage, even across upgrades.
const web = new URL("../", import.meta.url);
// Keep both the worker and its JSON-escaped fallback stable on CRLF checkouts.
const read = (name) => readFileSync(new URL(name, web), "utf8").replaceAll("\r\n", "\n");
const translations = {};
for (const locale of ["zh-CN", "zh-TW", "en"]) {
  const { appOffline, appReconnect, language, retry } = JSON.parse(read(`src/i18n/${locale}.json`));
  translations[locale] = { appOffline, appReconnect, language, retry };
}
const palette = read("src/app/globals.css").match(/:root\s*\{[^}]+\}\s*\[data-theme="dark"\]\s*\{[^}]+\}/)?.[0];
if (!palette) throw new Error("Missing Jewel theme variables");
const page = read("scripts/offline.html")
  .replace("/* theme */", () => palette)
  .replace("<!-- logo -->", () => read("public/logo.svg"))
  .replace('"__JEWEL_MESSAGES__"', () => JSON.stringify(translations).replaceAll("<", "\\u003c"));
const worker = read("scripts/worker.js").replace('"__JEWEL_OFFLINE__"', () => JSON.stringify(page));
if (!worker.includes("appReconnect") || worker.includes("__JEWEL_")) throw new Error("Incomplete offline page");
writeFileSync(new URL("dist/sw.js", web), worker);
