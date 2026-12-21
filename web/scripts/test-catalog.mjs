// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { unpack, unpackGroup } from "../src/i18n/unpack.ts";

const read = (name) => JSON.parse(readFileSync(new URL(`../src/i18n/${name}.json`, import.meta.url), "utf8"));

function generated(file, groups) {
  const catalog = read(file);
  assert.deepEqual(Object.keys(catalog).sort(), ["en", "keys", "repeat", "separator", "tw", "zh"], file);
  for (const [field, values] of Object.entries(catalog)) {
    assert.deepEqual(Object.keys(values).sort(), groups, `${file}: ${field}`);
  }
  for (const group of groups) {
    // Check the packed rows before Object.fromEntries can hide duplicates.
    const separator = catalog.separator[group];
    const keys = catalog.keys[group].split(separator);
    assert.equal(new Set(keys).size, keys.length, `${file}: duplicate ${group} key`);
    for (const field of ["zh", "tw", "en"]) {
      assert.equal(catalog[field][group].split(separator).length, keys.length, `${file}: ${field}.${group}`);
    }
  }
  return catalog;
}

const login = generated("login.generated", ["errors", "messages"]);
const workspace = generated("catalog.generated", ["messages", "terms"]);
const initial = unpackGroup(login, "messages");
const deferred = unpackGroup(workspace, "messages");
// Pin the full pre-workspace surface independently of the generator. A merged
// round trip alone would miss a login string moved into the lazy module.
assert.deepEqual(Object.keys(initial).sort(), [
  "apiRequestFailed", "appOffline", "appReconnect", "authorizationFailed", "authorizationWasCancelledOrExpiredTryAgain",
  "cancel", "close", "connectToJewelApi", "couldNotLoadDataTryAgain", "deploymentToken",
  "enterTheBearerTokenGeneratedDuringDeployment", "language", "loginOffline", "logoutUnconfirmed", "operationFailed",
  "pageLoadFailed", "password", "providerLogin", "providerRegister", "refresh", "registrationHelp", "retry",
  "saveAndConnect", "sessionChanged", "signIn", "signInFailed", "signInToJewel", "signInWithAnAdministratorAccountOr",
  "startAuthorizationFromTheJewelAddressConfigured", "streamStopped", "tokenAccessIsIntendedForAutomationAnd",
  "useADeploymentToken", "useYourLocalAdministratorAccountChangeYour", "username", "workspaceCatalogFailed",
]);
for (const key of Object.keys(initial)) assert.ok(!Object.hasOwn(deferred, key), `Duplicate message: ${key}`);

const groups = {
  messages: { ...initial, ...deferred },
  terms: unpackGroup(workspace, "terms"),
  errors: unpackGroup(login, "errors"),
};
for (const [column, locale] of ["zh-CN", "zh-TW", "en"].entries()) {
  const { terms, errors, ...messages } = read(locale);
  for (const [name, expected] of Object.entries({ messages, terms, errors })) {
    const values = Object.entries(groups[name]).map(([k, v]) => [k, v[column]]);
    assert.deepEqual(Object.fromEntries(values), expected, `${locale}: ${name}`);
  }
}
assert.deepEqual(unpack({ keys: "key|next", zh: "🌍a字|二", tw: "^b^|^三", en: "word|more", separator: "|", repeat: "^" }), {
  key: ["🌍a字", "🌍b字", "word"],
  next: ["二", "二三", "more"],
});
console.log("Login and workspace catalogs are disjoint and match all three source catalogs");
