// SPDX-License-Identifier: GPL-3.0-or-later
import { MessageError } from "../i18n";
import type { Api } from "./JewelApp";

export const oauthBrowserKey = "jewel_oauth_browser";
export const oauthSecret = (v: unknown): v is string => typeof v === "string" && /^[\w-]{43}$/.test(v);

// The user can decline a storage-triggered reload to copy an unsaved draft.
// Never run that document's requests with a different tab's new identity.
let bound: string | null | undefined;

export function sessionToken() {
  const stored = localStorage.getItem("jewel_token");
  if (bound === undefined) bound = stored;
  if (bound !== stored) throw new MessageError("sessionChanged");
  return bound;
}

export function saveSession(token: string | null) {
  sessionToken();
  if (token === null) localStorage.removeItem("jewel_token");
  else localStorage.setItem("jewel_token", token);
  bound = token;
}

// Remove authorization codes before rendering, even if the optional provider
// panel cannot load. Linking requires both this tab's secret and its session.
export function finishOAuth(api: Api) {
  const provider = location.pathname.match(/^\/oauth\/(github|gitee)\/callback$/)?.[1];
  if (!provider) return null;
  const params = new URLSearchParams(location.search);
  const code = params.get("code"),
    state = params.get("state"),
    browser = sessionStorage.getItem(oauthBrowserKey);
  const linking = !!sessionToken();
  const destination = linking ? "/#/settings" : "/#/login";
  history.replaceState(null, "", destination);
  sessionStorage.removeItem(oauthBrowserKey);
  if (
    !oauthSecret(browser) ||
    !code ||
    !oauthSecret(state) ||
    params.has("error") ||
    params.getAll("state").length !== 1 ||
    params.getAll("code").length !== 1
  )
    return Promise.reject(new MessageError("authorizationWasCancelledOrExpiredTryAgain"));
  return api<{ token: string | null }>(
    "/api/v1/oauth/finish",
    {
      method: "POST",
      body: JSON.stringify({ provider, code, state, browser }),
      signal: AbortSignal.timeout(35000),
    },
    200,
  ).then((receipt) => {
    const token = receipt?.token;
    if (linking ? token !== null : !oauthSecret(token)) throw new MessageError("authorizationFailed");
    if (token) saveSession(token);
    history.replaceState(null, "", token ? "/#/" : "/#/settings");
    location.reload();
  });
}
