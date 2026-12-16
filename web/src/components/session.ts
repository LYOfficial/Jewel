// SPDX-License-Identifier: GPL-3.0-or-later
import { MessageError } from "../i18n";
import type { Api } from "./JewelApp";

export const oauthBrowserKey = "jewel_oauth_browser";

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
  const destination = sessionToken() ? "/#/settings" : "/#/login";
  history.replaceState(null, "", destination);
  sessionStorage.removeItem(oauthBrowserKey);
  if (!browser || !code || !state)
    return Promise.reject(new MessageError("authorizationWasCancelledOrExpiredTryAgain"));
  return api<{ token: string | null }>("/api/v1/oauth/finish", {
    method: "POST",
    body: JSON.stringify({ provider, code, state, browser }),
  }).then(({ token }) => {
    if (token) saveSession(token);
    history.replaceState(null, "", token ? "/#/" : "/#/settings");
    location.reload();
  });
}
