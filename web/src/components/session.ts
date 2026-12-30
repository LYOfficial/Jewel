// SPDX-License-Identifier: GPL-3.0-or-later
import { MessageError } from "../i18n";
import type { Api } from "./JewelApp";
import { clearArtifactCheckpoints } from "./artifactCheckpoint";

export const oauthBrowserKey = "jewel_oauth_browser";
export const oauthSecret = (v: unknown): v is string => typeof v === "string" && /^[\w-]{43}$/.test(v);
export type ImportGrant = {
  id: string;
  external_id: string;
  provider: "github" | "gitee";
  history: boolean;
  expires: number;
};
export function validGrant(g: ImportGrant) {
  return (
    (g?.provider === "github" || g?.provider === "gitee") &&
    typeof g.id === "string" &&
    /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(g.id) &&
    typeof g.external_id === "string" &&
    /^[1-9]\d*$/.test(g.external_id) &&
    typeof g.history === "boolean" &&
    Number.isSafeInteger(g.expires) &&
    g.expires > 0 &&
    g.expires <= 8640000000000
  );
}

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
  if (sessionToken() !== token) clearArtifactCheckpoints();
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
    saved = sessionStorage.getItem(oauthBrowserKey);
  const [browser, source, account, scope, ...extra] = saved?.split(":") ?? [];
  const linking = !!sessionToken();
  const importing = source !== undefined;
  const destination = linking ? (importing ? `/#/imports?provider=${provider}` : "/#/settings") : "/#/login";
  history.replaceState(null, "", destination);
  sessionStorage.removeItem(oauthBrowserKey);
  if (
    !oauthSecret(browser) ||
    (importing &&
      (!linking || source !== provider || !/^[1-9]\d*$/.test(account) || !/^[01]$/.test(scope) || extra.length)) ||
    !code ||
    !oauthSecret(state) ||
    params.has("error") ||
    params.getAll("state").length !== 1 ||
    params.getAll("code").length !== 1
  )
    return Promise.reject(new MessageError("authorizationWasCancelledOrExpiredTryAgain"));
  return api<{ token: string | null; authorization?: ImportGrant }>(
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
    const grant = receipt.authorization;
    if (
      importing
        ? !grant ||
          !validGrant(grant) ||
          grant.expires * 1000 <= Date.now() ||
          grant.provider !== provider ||
          grant.external_id !== account ||
          grant.history !== (scope === "1")
        : grant !== undefined
    )
      throw new MessageError("authorizationFailed");
    if (token) saveSession(token);
    history.replaceState(null, "", token ? "/#/" : destination);
    location.reload();
  });
}
