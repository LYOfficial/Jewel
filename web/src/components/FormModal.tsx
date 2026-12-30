// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { type FormEvent, lazy, type ReactNode, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, MessageError, useErrorText, useLanguage } from "../i18n";
import type { Api, DataState, FormModalName, FormPayload } from "./JewelApp";
import { modelProtocols } from "./modelBindings";
import { PageBoundary } from "./PageBoundary";
import { Field } from "./RunShared";
import { sshFingerprint } from "./sshFingerprint";
import { useResource } from "./useResource";

const loadKeys = () => import("./PersonalKeys").then((m) => ({ default: m.PersonalKeys }));
const PersonalKeys = lazy(loadKeys);

// Keep scrolling on a normal flex item. A fieldset's anonymous content box
// can otherwise scroll the entire dialog and overlap the action buttons.
function ScrollableFields({ disabled, children }: { disabled: boolean; children: ReactNode }) {
  return (
    <div className="min-h-0 overflow-y-auto overscroll-contain">
      <fieldset
        disabled={disabled}
        className="grid min-w-0 grid-cols-2 gap-4 p-5 max-[620px]:grid-cols-1 max-[620px]:p-4 max-[620px]:[&_.j-input]:h-11 max-[620px]:[&_.j-input]:text-base"
      >
        {children}
      </fieldset>
    </div>
  );
}

export default function FormModal({
  type,
  api,
  data,
  error,
  clearError,
  saving,
  onClose,
  onSubmit,
}: {
  type: FormModalName;
  api: Api;
  error: Error | null;
  clearError: () => void;
  saving: boolean;
  data: DataState;
  onClose: () => void;
  onSubmit: (payload: FormPayload) => void;
}) {
  const { tr, term } = useLanguage();
  const errorText = useErrorText();
  const form = useRef<HTMLFormElement>(null);
  const lookup = useRef<AbortController | null>(null);
  useEffect(() => {
    const el = form.current;
    if (el && el.closest("dialog")?.contains(document.activeElement) && !el.contains(document.activeElement)) {
      el.querySelector<HTMLInputElement>("input:not([readonly])")?.focus();
    }
    return () => lookup.current?.abort();
  }, []);
  const recipients = useResource<{ items: DataState["users"] }>(
    api,
    type === "model" && data.identity?.is_superadmin ? "/api/v1/admin/model-recipients" : undefined,
    data.identity?.user.id,
    12000,
  );
  const [values, setValues] = useState<Record<string, string | number | boolean>>({
    owner: data.identity?.user.username ?? "",
    name: "",
    host: "",
    port: 22,
    user: "",
    role: "worker",
    region: "",
    host_key_confirmed: false,
    host_key_fingerprint: "",
    base_url: "",
    model: "",
    protocol: "openai_compatible",
    scope: "instance",
    harness: "jewel-native@1",
    api_key: "",
  });
  const [checking, setChecking] = useState(false);
  const [identityError, setIdentityError] = useState<Error | null>(null);
  const [method, setMethod] = useState("password");
  const [keyId, setKeyId] = useState("");
  const [vaultVersion, reloadVault] = useState(0);
  const missingKey = type === "server" && error instanceof ApiError && error.code === "ssh_key_missing";
  useLayoutEffect(() => {
    if (missingKey) {
      setKeyId("");
      reloadVault((n) => n + 1);
    }
  }, [missingKey]);
  useEffect(() => {
    if (type === "server") void loadKeys().catch(() => {});
  }, [type]);
  const set = (key: string, value: string | number | boolean) => {
    const reset = type === "server" && ["name", "host", "port", "user", "role"].includes(key);
    if (type === "model" && ["protocol", "model", "base_url"].includes(key) && error) clearError();
    if (reset) {
      setIdentityError(null);
      clearError();
    }
    setValues((current) => ({
      ...current,
      [key]: value,
      ...(reset ? { host_key_confirmed: false, host_key_fingerprint: "" } : {}),
    }));
  };
  const identify = type === "server" && !values.host_key_fingerprint;
  const failure = identityError ?? error;
  const nameConflict = type === "server" && failure instanceof ApiError && failure.code === "server_name_taken";
  const uncertain = type === "server" && error instanceof ApiError && error.code === "server_registration_unknown";
  useLayoutEffect(() => {
    if (nameConflict) form.current?.querySelector<HTMLInputElement>("#server-name")?.focus();
  }, [nameConflict]);
  useLayoutEffect(() => {
    if (type !== "server" || identify) return;
    const identity = form.current?.querySelector<HTMLElement>("#server-identity");
    identity?.focus({ preventScroll: true });
    identity?.scrollIntoView({ block: "start" });
  }, [identify, type]);
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (checking || saving || uncertain || (type === "server" && method === "private_key" && !keyId)) return;
    if (identify) {
      setIdentityError(null);
      clearError();
      setChecking(true);
      const controller = new AbortController();
      lookup.current = controller;
      try {
        const response = await api<{ fingerprint: string }>("/api/v1/servers/identity", {
          method: "POST",
          signal: AbortSignal.any([controller.signal, AbortSignal.timeout(20000)]),
          body: JSON.stringify({ name: values.name, host: values.host, port: values.port }),
        });
        if (!sshFingerprint(response?.fingerprint)) {
          setIdentityError(new MessageError("cannotReadServerIdentity"));
          return;
        }
        set("host_key_fingerprint", response.fingerprint);
      } catch (e) {
        if (!controller.signal.aborted) setIdentityError(asError(e, "cannotReadServerIdentity"));
      } finally {
        lookup.current = null;
        setChecking(false);
      }
      return;
    }
    if (type === "server") {
      if (!window.isSecureContext || !values.host_key_confirmed) return;
      const form = new FormData(event.currentTarget);
      const login =
        method === "password"
          ? { method, password: String(form.get("password") ?? "") }
          : { method: "saved_key", key_id: keyId };
      for (const input of event.currentTarget.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("[name]")) {
        input.value = "";
      }
      const labels = [
        ...new Set(
          String(values.labels ?? "")
            .split(/[,，]/)
            .map((s) => s.trim())
            .filter(Boolean),
        ),
      ];
      onSubmit({ ...values, login, labels, capacity: values.role === "deploy" ? 1 : (values.capacity ?? 1) });
      return;
    }
    onSubmit(values);
  };
  return (
    <form ref={form} onSubmit={submit} className="flex min-h-0 flex-col">
      <ScrollableFields disabled={saving || checking || uncertain}>
        {type === "repo" && (
          <>
            <Field label={tr("owner")}>
              <input
                className="j-input"
                required
                value={String(values.owner)}
                readOnly={data.identity?.is_superadmin === false}
                pattern="[A-Za-z0-9_.\-]{1,100}"
                title={tr("useOnlyLettersNumbersUnderscoresDotsAnd")}
                onChange={(event) => set("owner", event.target.value)}
              />
            </Field>
            <Field label={tr("repositoryName")}>
              <input
                className="j-input"
                required
                value={String(values.name)}
                onChange={(event) => set("name", event.target.value)}
              />
            </Field>
            <Field label={tr("defaultBranchLabel")}>
              <input
                className="j-input font-mono"
                required
                autoCapitalize="none"
                spellCheck={false}
                maxLength={128}
                value={String(values.default_branch ?? "main")}
                onChange={(event) => set("default_branch", event.target.value)}
              />
            </Field>
            <Field label={tr("visibility")}>
              <select
                className="j-input"
                value={String(values.visibility || "private")}
                onChange={(event) => set("visibility", event.target.value)}
              >
                <option value="private">{tr("privateVisibility")}</option>
                <option value="internal">{tr("internalVisibility")}</option>
                <option value="public">{tr("publicVisibility")}</option>
              </select>
              {values.visibility && values.visibility !== "private" ? <span>{tr("visibilityShared")}</span> : null}
            </Field>
          </>
        )}
        {type === "server" && (
          <>
            <Field label={tr("name")}>
              <input
                id="server-name"
                aria-invalid={nameConflict}
                aria-describedby={nameConflict ? "create-error" : undefined}
                autoCapitalize="none"
                spellCheck={false}
                className="j-input"
                required
                value={String(values.name)}
                onChange={(event) => set("name", event.target.value)}
                placeholder="worker-a"
                pattern="(?!\.{1,2}$)[A-Za-z0-9_.\-]{1,100}"
                title={tr("useOnlyLettersNumbersUnderscoresDotsAnd")}
              />
            </Field>
            <Field label={tr("host")}>
              <input
                className="j-input"
                required
                value={String(values.host)}
                disabled={checking || saving}
                onChange={(event) => set("host", event.target.value)}
                placeholder="10.0.0.11"
              />
            </Field>
            <Field label={tr("sshPort")}>
              <input
                className="j-input"
                type="number"
                min="1"
                max="65535"
                value={String(values.port)}
                disabled={checking || saving}
                required
                onChange={(event) => set("port", Number(event.target.value))}
              />
            </Field>
            <Field label={tr("users")}>
              <input
                className="j-input"
                required
                value={String(values.user)}
                disabled={checking || saving}
                onChange={(event) => set("user", event.target.value)}
                placeholder="jewel"
              />
            </Field>
            <Field label={tr("role")}>
              <select
                className="j-input"
                value={String(values.role)}
                disabled={checking || saving}
                onChange={(event) => set("role", event.target.value)}
              >
                <option value="worker">{tr("agentWorker")}</option>
                <option value="trusted">{tr("trustedWorker")}</option>
                <option value="deploy">{tr("deploymentTarget")}</option>
              </select>
            </Field>
            <Field label={tr("region")}>
              <input
                className="j-input"
                value={String(values.region)}
                onChange={(event) => set("region", event.target.value)}
                placeholder="production"
              />
            </Field>
            {values.role === "trusted" && (
              <p className="col-span-full text-xs text-[var(--warn)]">{tr("trustedWorkerHint")}</p>
            )}
            {values.role !== "deploy" && (
              <Field label={tr("concurrencyLabel")}>
                <input
                  className="j-input"
                  type="number"
                  min="1"
                  max="1024"
                  required
                  value={String(values.capacity ?? 1)}
                  onChange={(e) => set("capacity", Number(e.target.value))}
                />
              </Field>
            )}
            <Field label={tr("serverLabels")} full={values.role === "deploy"}>
              <input
                className="j-input"
                autoCapitalize="none"
                spellCheck={false}
                maxLength={512}
                placeholder="linux, x86_64"
                value={String(values.labels ?? "")}
                onChange={(e) => set("labels", e.target.value)}
              />
            </Field>
            {values.role === "deploy" && (
              <p className="col-span-full text-xs text-[var(--warn)]">{tr("membershipInTheDockerGroupGrantsRoot")}</p>
            )}
            <Field label={tr("sshSignInMethod")} full>
              <select
                className="j-input"
                value={method}
                onChange={(e) => {
                  setMethod(e.target.value);
                  setKeyId("");
                  if (missingKey) clearError();
                }}
                disabled={saving || checking}
              >
                <option value="password">{tr("passwordLabel")}</option>
                <option value="private_key">{tr("privateKey")}</option>
              </select>
            </Field>
            {method === "private_key" && (
              <PageBoundary inline>
                <Suspense fallback={<span role="status">{tr("loadingDetails")}</span>}>
                  <PersonalKeys
                    key={vaultVersion}
                    api={api}
                    selection={{
                      value: keyId,
                      change: (id) => {
                        if (missingKey) clearError();
                        setKeyId(id);
                      },
                      disabled: saving || checking,
                    }}
                  />
                </Suspense>
              </PageBoundary>
            )}
            {identify ? (
              <p className="col-span-full text-xs text-[var(--muted)]">
                {tr("checkTheServerIdentityBeforeEnteringCredentials")}
              </p>
            ) : (
              <>
                <div
                  id="server-identity"
                  tabIndex={-1}
                  className="col-span-full space-y-2 rounded-lg bg-[var(--bg2)] p-3 text-xs"
                >
                  <b>{tr("serverIdentitySshHostFingerprint")}</b>
                  <p>{tr("compareThisFingerprintWithTheServerConsole")}</p>
                  <code className="block break-all">{values.host_key_fingerprint}</code>
                  <button
                    type="button"
                    disabled={saving}
                    className="underline"
                    onClick={() => {
                      clearError();
                      setValues((v) => ({ ...v, host_key_confirmed: false, host_key_fingerprint: "" }));
                    }}
                  >
                    {tr("readAgain")}
                  </button>
                </div>
                <label className="col-span-full flex items-center gap-2 text-sm">
                  <input
                    type="checkbox"
                    checked={Boolean(values.host_key_confirmed)}
                    required
                    onChange={(event) => set("host_key_confirmed", event.target.checked)}
                  />{" "}
                  {tr("iVerifiedTheHostFingerprint")}
                </label>
                {method === "password" && window.isSecureContext && (
                  <Field full label={tr("sshPassword")}>
                    <input className="j-input" required type="password" autoComplete="off" name="password" />
                  </Field>
                )}
                <p className="col-span-full text-xs text-[var(--muted)]">{tr("credentialsAreUsedOnlyForTheFirst")}</p>
                {method === "password" && !window.isSecureContext && (
                  <p role="alert" className="col-span-full text-xs text-[var(--bad)]">
                    {tr("thisConnectionIsNotEncryptedOpenJewel")}
                  </p>
                )}
              </>
            )}
          </>
        )}
        {type === "model" && (
          <>
            <Field label={tr("name")}>
              <input
                className="j-input"
                required
                value={String(values.name)}
                onChange={(event) => set("name", event.target.value)}
                placeholder="primary"
                pattern="[A-Za-z0-9_.\-]{1,100}"
                title={tr("useOnlyLettersNumbersUnderscoresDotsAnd")}
              />
            </Field>
            <Field label={tr("model")}>
              <input
                className="j-input"
                required
                value={String(values.model)}
                onChange={(event) => set("model", event.target.value)}
                placeholder="gpt-4.1"
              />
            </Field>
            <Field label={tr("baseUrl")} full>
              <input
                className="j-input"
                required
                value={String(values.base_url)}
                type="url"
                onChange={(event) => set("base_url", event.target.value)}
                placeholder="https://api.example.com/v1"
              />
            </Field>
            <Field label={tr("protocol")}>
              <select
                name="protocol"
                className="j-input"
                aria-describedby={values.protocol === "openai_responses" ? "responses-hint" : undefined}
                value={String(values.protocol)}
                onChange={(event) => set("protocol", event.target.value)}
              >
                {modelProtocols.map((protocol) => (
                  <option key={protocol} value={protocol}>
                    {term(protocol)}
                  </option>
                ))}
              </select>
            </Field>
            <Field label={tr("apiKey")}>
              <input
                className="j-input"
                type="password"
                value={String(values.api_key)}
                onChange={(event) => set("api_key", event.target.value)}
                placeholder={tr("encryptedOnTheServer")}
              />
            </Field>
            {values.protocol === "openai_responses" && (
              <p id="responses-hint" className="col-span-full text-xs text-[var(--muted)]" role="status">
                {tr("responsesHint")}
              </p>
            )}
            <Field label={tr("scope")} full>
              <select
                name="scope"
                className="j-input"
                value={String(values.scope)}
                onChange={(e) => set("scope", e.target.value)}
              >
                <option value="instance">{tr("entireInstance")}</option>
                {recipients.value?.items.map((u) => (
                  <option key={u.id} value={`personal:${u.id}`}>
                    {term(`personal:${u.username}`)}
                  </option>
                ))}
                {data.organizations.map((o) => (
                  <option key={o.id} value={`organization:${o.slug}`}>
                    {tr("organization")} {o.name}
                  </option>
                ))}
                {data.repositories
                  .filter((r) => r.project_access)
                  .map((r) => (
                    <option key={r.id} value={`repository:${r.owner}/${r.name}`}>
                      {tr("repository")} · {r.owner}/{r.name}
                    </option>
                  ))}
              </select>
              {recipients.error && <small role="alert">{recipients.error}</small>}
            </Field>
          </>
        )}
      </ScrollableFields>
      {failure && (
        <p
          id="create-error"
          role="alert"
          className="max-h-24 shrink-0 overflow-auto px-4 pb-3 text-sm text-[var(--bad)]"
        >
          {errorText(failure)}
        </p>
      )}
      <div
        className="flex shrink-0 flex-wrap justify-end gap-2 border-t px-4 py-3 max-[820px]:[&_.j-btn]:min-h-11 max-[820px]:[&_.j-btn]:min-w-11"
        style={{ borderColor: "var(--line2)" }}
      >
        <button type="button" disabled={saving} className="j-btn" onClick={onClose}>
          {tr("cancel")}
        </button>
        <button
          disabled={
            saving ||
            uncertain ||
            checking ||
            (type === "server" && ((!identify && !window.isSecureContext) || (method === "private_key" && !keyId)))
          }
          className="j-btn j-btn-primary max-[420px]:h-auto max-[420px]:whitespace-normal"
          type="submit"
        >
          {checking
            ? tr("connecting")
            : identify
              ? tr("readServerIdentity")
              : saving
                ? tr("creating")
                : type === "server"
                  ? tr("signInAndAdd")
                  : type === "model" && data.identity?.is_superadmin
                    ? tr("saveAndChooseAnEvaluationPlan")
                    : tr("create")}
        </button>
      </div>
    </form>
  );
}
