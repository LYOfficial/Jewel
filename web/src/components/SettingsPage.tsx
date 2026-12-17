// SPDX-License-Identifier: GPL-3.0-or-later
import { lazy, useState, type FormEvent } from "react";
import { ApiError, useLanguage } from "../i18n";
import { InstallApp, type useInstallApp } from "./InstallApp";
import type { Api, Repository } from "./JewelApp";
import { PageBoundary } from "./PageBoundary";
import { CardHead, Field, PageHead } from "./RunShared";
import { saveSession, sessionToken } from "./session";

const PersonalKeys = lazy(() => import("./PersonalKeys").then((m) => ({ default: m.PersonalKeys })));
const GitKeys = lazy(() => import("./GitKeys"));
const GitTokens = lazy(() => import("./GitTokens"));
const OAuthButtons = lazy(() => import("./OAuthPanel").then((m) => ({ default: m.OAuthButtons })));

export default function SettingsPage({
  installation,
  repositories,
  member,
  api,
  sshEnabled,
  theme,
  onTheme,
  onToken,
  username: account,
  mustChangePassword,
  onChangePassword,
}: {
  installation: ReturnType<typeof useInstallApp>;
  repositories: Repository[];
  member: boolean;
  api?: Api;
  sshEnabled: boolean;
  theme: "light" | "dark";
  onTheme: () => void;
  onToken: () => void;
  username: string;
  mustChangePassword: boolean;
  onChangePassword: (username: string, password: string) => void;
}) {
  const { tr } = useLanguage();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [signingOut, setSigningOut] = useState(false);
  const signOut = async () => {
    let current: string | null | undefined;
    setSigningOut(true);
    try {
      current = sessionToken();
      if (api && current) await api("/api/v1/auth/logout", { method: "POST", signal: AbortSignal.timeout(5000) }, 204);
    } catch (error) {
      if (current && !(error instanceof ApiError && error.status === 401))
        sessionStorage.setItem("jewel_logout_pending", "1");
    } finally {
      if (current && localStorage.getItem("jewel_token") === current) saveSession(null);
      location.hash = "/login";
      location.reload();
    }
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    onChangePassword(member ? account : username, password);
  };
  return (
    <>
      <PageHead title={tr("personalSettings")} description={tr("manageThisBrowserSConnectionAndAppearance")} />
      {mustChangePassword && (
        <form className="j-card mb-4 border-2 p-5" style={{ borderColor: "var(--warn)" }} onSubmit={submit}>
          <h2 className="text-lg font-bold">
            {tr(member ? "firstSignIn" : "changeYourUsernameAndPasswordToContinue")}
          </h2>
          <p className="mt-1 text-sm text-[var(--muted)]">
            {tr(member ? "memberChangePassword" : "chooseANewAdministratorUsernameAndA")}
          </p>
          <div className="mt-4 grid grid-cols-2 gap-3 max-[620px]:grid-cols-1">
            <Field label={tr(member ? "username" : "newUsername")}>
              <input
                className="j-input"
                required
                minLength={3}
                autoComplete="username"
                readOnly={member}
                value={member ? account : username}
                onChange={(event) => setUsername(event.target.value)}
                placeholder={tr("exampleLy")}
              />
            </Field>
            <Field label={tr("newPassword")}>
              <input
                className="j-input"
                required
                minLength={12}
                type="password"
                autoComplete="new-password"
                value={password}
                onChange={(event) => setPassword(event.target.value)}
                placeholder={tr("atLeastCharacters")}
              />
            </Field>
          </div>
          <button className="j-btn j-btn-primary mt-4" type="submit">
            {tr("saveNewCredentials")}
          </button>
        </form>
      )}
      <div className="grid grid-cols-[190px_minmax(0,1fr)] gap-4 max-[820px]:grid-cols-1">
        <div className="j-card space-y-3 p-4 text-sm">
          <b>{mustChangePassword ? tr("firstSignIn") : account}</b>
          <button className="j-btn j-btn-sm w-full" disabled={signingOut} onClick={signOut}>
            {tr("signOutOfThisBrowser")}
          </button>
        </div>
        <div className="space-y-4">
          <div className="j-card">
            <CardHead title={tr("accessToken")} />
            <div className="flex items-center gap-3 p-[18px] text-sm">
              <span className="flex-1">{tr("useADeploymentTokenInstead")}</span>
              <button className="j-btn j-btn-sm" onClick={onToken}>
                {tr("updateToken")}
              </button>
            </div>
          </div>
          {api && !mustChangePassword && (
            <>
              <PageBoundary inline>
                <OAuthButtons api={api} link />
              </PageBoundary>
              <PageBoundary inline>
                <GitTokens api={api} repositories={repositories} identity={{ username: account }} />
              </PageBoundary>
              <PageBoundary inline>
                <PersonalKeys api={api} />
              </PageBoundary>
              <PageBoundary inline>
                <GitKeys api={api} enabled={sshEnabled} />
              </PageBoundary>
            </>
          )}
          <InstallApp {...installation} />
          <div className="j-card">
            <CardHead title={tr("appearance")} />
            <div className="flex items-center gap-3 p-[18px] text-sm">
              <span className="flex-1">{tr("theme")}</span>
              <button className="j-btn j-btn-sm" onClick={onTheme}>
                {theme === "dark" ? tr("dark") : tr("light")} {tr("switch")}
              </button>
            </div>
          </div>
        </div>
      </div>
    </>
  );
}
