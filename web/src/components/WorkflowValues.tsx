// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState } from "react";
import { ApiError, useFeedback, useLanguage } from "../i18n";
import type { Api, Repository } from "./JewelApp";

type Entry = { name: string; kind: "secret" | "variable"; revision: string; updated_at: string };
type Props = { api: Api; repositories: Repository[]; organizations: { id: string; slug: string }[] };

export default function WorkflowValues({ api, repositories, organizations }: Props) {
  const { tr, term } = useLanguage();
  const [scope, setScope] = useState("");
  const [busy, setBusy] = useState(false);
  const choices = [
    ...repositories.map((r) => [`repository:${r.id}`, term(`repository:${r.owner}/${r.name}`)]),
    ...organizations.map((o) => [`organization:${o.id}`, term(`organization:${o.slug}`)]),
    ["instance", term("instance")],
  ];
  const selection = choices.find(([id]) => id === scope);
  return (
    <section
      className="j-card mb-4 grid min-w-0 gap-3 p-4 text-sm [overflow-wrap:anywhere]"
      aria-label={tr("workflowValues")}
    >
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-3">
        <h2 className="font-bold">{tr("workflowValues")}</h2>
        <select
          className="j-input min-h-11 min-w-0 max-w-full sm:max-w-[55%]"
          aria-label={tr("scope")}
          disabled={busy}
          value={selection?.[0] ?? ""}
          onChange={(e) => setScope(e.target.value)}
        >
          <option value="">{tr("valueScope")}</option>
          {choices.map(([id, label]) => (
            <option value={id} key={id}>
              {label}
            </option>
          ))}
        </select>
      </div>
      <p className="text-xs leading-5 text-[var(--muted)]">{tr("valuePolicy")}</p>
      {selection && <Entries key={scope} api={api} scope={scope} label={selection[1]} busy={busy} setBusy={setBusy} />}
    </section>
  );
}

function Entries({
  api,
  scope,
  label,
  busy,
  setBusy,
}: {
  api: Api;
  scope: string;
  label: string;
  busy: boolean;
  setBusy: (value: boolean) => void;
}) {
  const { tr, time } = useLanguage();
  const [rows, setRows] = useState<Entry[]>();
  const [editing, setEditing] = useState<Entry | "new">();
  const [version, reload] = useState(0);
  const [error, setError] = useFeedback();
  const [notice, setNotice] = useFeedback();
  const url = `/api/v1/admin/workflow-values/${encodeURIComponent(scope)}`;
  const kindLabel = (kind: Entry["kind"]) => tr(kind === "secret" ? "workflowSecret" : "workflowVariable");
  useEffect(() => {
    const controller = new AbortController();
    api<{ items: Entry[] }>(url, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]) })
      .then(({ items }) => {
        if (!controller.signal.aborted) setRows(items);
      })
      .catch(() => {
        if (!controller.signal.aborted) setError("operationFailed");
      });
    return () => controller.abort();
  }, [url, api, version, setError]);

  function refresh() {
    setError("");
    setNotice("");
    setEditing(undefined);
    setRows(undefined);
    reload((n) => n + 1);
  }
  async function change(entry: Entry | "new", form?: HTMLFormElement) {
    if (busy || !rows || !window.isSecureContext) return;
    if (!form && entry !== "new" && !confirm(tr("removeWorkflowValue", label, kindLabel(entry.kind), entry.name)))
      return;
    const data = form && new FormData(form);
    const body =
      data &&
      JSON.stringify({
        kind: entry === "new" ? data.get("kind") : entry.kind,
        name: entry === "new" ? data.get("name") : entry.name,
        value: data.get("value"),
        expected_revision: entry === "new" ? undefined : entry.revision,
      });
    form?.reset();
    setBusy(true);
    setError("");
    setNotice("");
    setEditing(undefined);
    try {
      const result = await api<Entry>(form || entry === "new" ? url : `${url}/${entry.revision}/remove`, {
        method: "POST",
        body: body ?? "{}",
        signal: AbortSignal.timeout(15000),
      });
      const next = rows.filter((r) => entry === "new" || r.revision !== entry.revision);
      setRows(form ? [result, ...next] : next);
      setNotice(form ? "workflowValueSaved" : "workflowValueRemoved");
    } catch (e) {
      setRows(undefined);
      setError(
        e instanceof ApiError && e.status === 409
          ? "workflowValueChanged"
          : e instanceof ApiError && e.status === 400
            ? "valueFormat"
            : "workflowValueUnknown",
      );
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <b className="mr-auto min-w-0">{label}</b>
        {!editing && (
          <button className="j-btn min-h-11" disabled={busy} onClick={refresh}>
            {tr("refresh")}
          </button>
        )}
        {!editing && window.isSecureContext && (
          <button
            className="j-btn j-btn-primary min-h-11"
            disabled={!rows || busy || rows.length >= 128}
            onClick={() => {
              setNotice("");
              setEditing("new");
            }}
          >
            {tr("addWorkflowValue")}
          </button>
        )}
      </div>
      {!window.isSecureContext && <p>{tr("workflowHttps")}</p>}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
      {notice && (
        <p role="status" className="text-[var(--ok)]">
          {notice}
        </p>
      )}
      {editing && (
        <form
          autoComplete="off"
          className="grid min-w-0 gap-3 rounded-xl bg-[var(--bg2)] p-3"
          onSubmit={(e) => {
            e.preventDefault();
            void change(editing, e.currentTarget);
          }}
        >
          {editing === "new" ? (
            <div className="grid min-w-0 gap-2 sm:grid-cols-[auto_1fr]">
              <select name="kind" className="j-input min-h-11" aria-label={tr("valueKind")}>
                <option value="secret">{kindLabel("secret")}</option>
                <option value="variable">{kindLabel("variable")}</option>
              </select>
              <input
                className="j-input min-h-11 min-w-0 font-mono"
                name="name"
                aria-label={tr("name")}
                placeholder="RELEASE_TOKEN"
                required
                maxLength={64}
                pattern="(?!JEWEL_)[A-Z_][A-Z0-9_]*"
                spellCheck={false}
              />
            </div>
          ) : (
            <b>
              {kindLabel(editing.kind)} · {editing.name}
            </b>
          )}
          <input
            className="j-input min-h-11 min-w-0"
            name="value"
            aria-label={tr("workflowValueInput")}
            placeholder={tr("workflowValueInput")}
            type="password"
            autoComplete="new-password"
            required
            maxLength={4096}
          />
          <p className="text-xs text-[var(--muted)]">{tr("valueFormat")}</p>
          <div className="flex flex-wrap justify-end gap-2">
            <button type="button" className="j-btn min-h-11" onClick={() => setEditing(undefined)}>
              {tr("cancel")}
            </button>
            <button className="j-btn j-btn-primary min-h-11">{tr(editing === "new" ? "create" : "saveChanges")}</button>
          </div>
        </form>
      )}
      {!rows && !error && <p role="status">{tr("loadingDetails")}</p>}
      {rows?.length === 0 && !editing && <p className="text-[var(--muted)]">{tr("workflowValuesEmpty")}</p>}
      {rows?.map((row) => (
        <div
          key={row.revision}
          className="flex min-w-0 flex-wrap items-center gap-2 border-t border-[var(--line2)] pt-3"
        >
          <div className="mr-auto min-w-0">
            <code className="break-all font-bold">{row.name}</code>
            <p className="text-xs text-[var(--muted)]">
              {kindLabel(row.kind)} {tr("updated")} {time(row.updated_at)}
            </p>
          </div>
          {!editing && window.isSecureContext && (
            <>
              <button
                className="j-btn min-h-11"
                disabled={busy}
                onClick={() => {
                  setNotice("");
                  setEditing(row);
                }}
              >
                {tr("replaceWorkflowValue")}
              </button>
              <button className="j-btn min-h-11 text-[var(--bad)]" disabled={busy} onClick={() => void change(row)}>
                {tr("remove")}
              </button>
            </>
          )}
        </div>
      ))}
    </>
  );
}
