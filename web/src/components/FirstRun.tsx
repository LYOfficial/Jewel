// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { asError, MessageError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import { agentWorker, type Api, type DataState, type Repository } from "./JewelApp";
import { type Bindings, type CodingOption, validBindings, validCodingOptions } from "./modelBindings";
import { type Branches, validBranches } from "./repositoryRead";
import { readServers } from "./serverRead";

type Props = {
  api: Api;
  identity: NonNullable<DataState["identity"]>;
  projects: Repository[];
  create: () => void;
  start: (id: string) => void;
};
type Setup = {
  branch: "exists" | "initial" | "missing";
  coder: "bound" | "select" | "missing";
  worker: boolean;
};

const button = "j-btn min-h-11 min-w-11 !h-auto !whitespace-normal";
const link = "inline-flex min-h-11 min-w-11 items-center font-semibold text-[var(--brand)] hover:underline";

export function FirstRun({ api, identity, projects, create, start }: Props) {
  const { tr } = useLanguage();
  const [selected, choose] = useState<string>();
  const repo = projects.find((r) => r.id === selected) ?? projects[0];
  return (
    <section data-first-run aria-labelledby="first-run-heading" className="j-card mb-4 space-y-3 p-4 [overflow-wrap:anywhere]">
      <h2 id="first-run-heading" className="flex items-center gap-2 text-sm font-semibold">
        <Icon name={repo ? "sparkle" : "book"} size={18} />
        {tr(repo ? "firstRunTitle" : "firstRepoTitle")}
      </h2>
      <p className="text-sm leading-6 text-[var(--muted)]">{tr(repo ? "firstRunHint" : "firstRepoHint")}</p>
      {repo ? (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-sm">
          <select
            aria-label={tr("repository")}
            className="j-input min-h-11 min-w-0 max-w-full flex-[1_1_16rem] max-[820px]:text-base"
            value={repo.id}
            onChange={(event) => choose(event.target.value)}
          >
            {projects.map((r) => <option key={r.id} value={r.id}>{r.owner}/{r.name}</option>)}
          </select>
          <CheckProject
            key={JSON.stringify([repo.id, repo.owner, repo.name, repo.default_branch, repo.can_push, identity.is_superadmin])}
            api={api}
            repo={repo}
            identity={identity}
            start={start}
          />
        </div>
      ) : (
        <div className="flex flex-wrap gap-2">
          <button type="button" className={button + " j-btn-primary"} onClick={create}>
            <Icon name="plus" size={16} /> {tr("newRepository")}
          </button>
          <a className={button} href="#/imports">{tr("importRepositories")}</a>
        </div>
      )}
    </section>
  );
}

function CheckProject({ api, repo, identity, start }: Pick<Props, "api" | "identity" | "start"> & { repo: Repository }) {
  const { tr } = useLanguage();
  const [result, setResult] = useState<Setup>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const request = useRef<AbortController | null>(null);
  const target = "#/r/" + encodeURIComponent(repo.owner + "~" + repo.name);
  const admin = identity.is_superadmin;
  useLayoutEffect(() => () => request.current?.abort(), []);

  // No requests until the user asks. Changing the selected project unmounts
  // this component and invalidates the whole check, including partial results.
  async function check() {
    if (request.current) return;
    const operation = new AbortController();
    request.current = operation;
    setBusy(true);
    setError(null);
    setResult(undefined);
    try {
      const base = "/api/v1/repositories/" + encodeURIComponent(repo.owner) + "/" + encodeURIComponent(repo.name);
      const signal = AbortSignal.any([operation.signal, AbortSignal.timeout(15000)]);
      const read = <T,>(path: string) => api<T>(base + path, { signal, cache: "no-store", redirect: "error" }, 200);
      const [branches, bindings, options, servers] = await Promise.all([
        read<Branches>("/branches"),
        read<Bindings>("/models"),
        read<{ items: CodingOption[] }>("/coding-options"),
        readServers(api, signal),
      ]);
      signal.throwIfAborted();
      if (!validBranches(branches) || !validBindings(bindings, repo.id) || !validCodingOptions(options?.items))
        throw new MessageError("couldNotLoadDataTryAgain");
      const head = branches.items.some((branch) => branch.name === repo.default_branch);
      const initial = repo.can_push && branches.initial_branch === repo.default_branch;
      setResult({
        branch: head ? "exists" : initial ? "initial" : "missing",
        coder: bindings.items.length ? "bound" : options.items.length ? "select" : "missing",
        worker: servers.some((s) => agentWorker(s) && !s.node_upload &&
          (admin || (s.permissions?.user_id === identity.user.id && s.permissions.can_use))),
      });
    } catch (reason) {
      if (!operation.signal.aborted) setError(asError(reason));
    } finally {
      if (!operation.signal.aborted) setBusy(false);
      operation.abort();
      request.current = null;
    }
  }

  const initialized = result?.branch === "exists";
  const configured = !!result && result.coder !== "missing";
  const available = initialized && configured && result?.worker;
  return (
    <>
      <button type="button" aria-disabled={busy} className={button + (result ? "" : " j-btn-primary")} onClick={check}>
        {tr(busy ? "loadingDetails" : result ? "firstRecheck" : "firstCheck")}
      </button>
      <a className={link} href={target}>{tr("viewRepositoryLabel")}</a>
      {error && <p role="alert" className="basis-full text-[var(--bad)]">{error}</p>}
      {result && (
        <div className="min-w-0 basis-full" role="status" data-first-results>
          <ul className="divide-y divide-[var(--line2)]">
            <Step ok={initialized} text={tr(initialized ? "firstBranchReady" : result.branch === "initial"
              ? "firstCommitNeeded" : "firstBranchMissing", repo.default_branch)} />
            <Step ok={configured} text={tr(result.coder === "bound" ? "firstBound" : configured
              ? "firstChooseCoder" : admin ? "firstNoCoder" : "firstAskCoder")}
              action={!configured && admin ? <a className={link} href="#/models">{tr("models")}</a> : null} />
            <Step ok={result.worker} text={tr(result.worker ? "firstWorkerReady" : admin ? "firstWorkerMissing" : "firstAskWorker")}
              action={!result.worker && admin ? <a className={link} href="#/servers">{tr("openServers")}</a> : null} />
          </ul>
          {available && (
            <div className="mt-2 flex flex-wrap items-center gap-3">
              <button type="button" className={button + " j-btn-primary"} onClick={() => start(repo.id)}>
                {tr("firstWriteTask")}
              </button>
              <span className="text-xs text-[var(--muted)]">{tr("firstDispatchLater")}</span>
            </div>
          )}
        </div>
      )}
    </>
  );
}

function Step({ ok, text, action }: { ok: boolean; text: string; action?: React.ReactNode }) {
  return (
    <li className="flex flex-wrap items-center gap-x-3 py-1.5">
      <span className={ok ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
        <Icon name={ok ? "check" : "alert"} size={17} />
      </span>
      <span className="min-w-0 flex-[1_1_12rem] py-1 leading-5">{text}</span>
      {action}
    </li>
  );
}
