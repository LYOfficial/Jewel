// SPDX-License-Identifier: GPL-3.0-or-later
import { lazy, Suspense, useEffect, useRef, useState } from "react";
import { asError, MessageError, useFeedback, useLanguage } from "../i18n";
import type { Api, DataState, PullDraft, Repository } from "./JewelApp";
import { type Branches, type TreeEntry, readBlob, readTree, validBranches } from "./repositoryRead";
import { Icon } from "./Icon";
import { CardHead, Empty, shortId } from "./RunShared";

const RepoFile = lazy(() => import("./RepoFile"));
const NewFile = lazy(() => import("./NewFile"));
const CodeSearch = lazy(() => import("./CodeSearch"));

export default function RepoCode({
  propose,
  repo,
  data,
  api,
  owner,
  name,
}: {
  repo: Repository;
  propose?: (draft: PullDraft) => void;
  data: DataState;
  api: Api;
  owner: string;
  name: string;
}) {
  const { tr, term, time } = useLanguage();
  const defaultRef = repo?.default_branch ?? "main";
  const [refName, setRefName] = useState(defaultRef);
  const [currentPath, setCurrentPath] = useState("");
  const [entries, setEntries] = useState<TreeEntry[]>([]);
  const [branchItems, setBranchItems] = useState<Branches["items"]>([]);
  const [initialBranch, setInitialBranch] = useState<string | null>(null);
  const [file, setFile] = useState<import("./RepoFile").SourceFile | null>(null);
  const [adding, setAdding] = useState(false);
  const [searching, setSearching] = useState(false);
  const [editing, setEditing] = useState(false);
  const [head, setHead] = useState("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useFeedback();
  const [committed, setCommitted] = useState("");
  const [reload, refresh] = useState(0);
  const pendingFile = useRef<AbortController | null>(null);
  const editingNow = useRef(false);
  const repositoryUrl = "/api/v1/repositories/" + encodeURIComponent(owner) + "/" + encodeURIComponent(name);
  const protectedRef = refName === defaultRef || refName === "main" || refName.startsWith("agent/");
  const initial = !loading && !error && !head && initialBranch === refName && refName === defaultRef;
  const canAdd = repo.can_push && (!!head || initial);
  const author = data.identity?.user.username ?? "api";
  useEffect(() => {
    editingNow.current = editing;
    if (editing) pendingFile.current?.abort();
  }, [editing]);
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    setLoading(true);
    setError("");
    setEntries([]);
    setHead("");
    setInitialBranch(null);
    void (async () => {
      const list = await api<Branches>(repositoryUrl + "/branches", { signal }, 200);
      signal.throwIfAborted();
      if (!validBranches(list)) throw new MessageError("couldNotLoadDataTryAgain");
      const { items, initial_branch } = list;
      setBranchItems(items);
      setInitialBranch(initial_branch);
      const branch = items.find((b) => b.name === refName);
      if (!branch) {
        if (editingNow.current) return;
        setFile(null);
        setCommitted("");
        setRefName(items[0]?.name ?? defaultRef);
        setCurrentPath("");
        return;
      }
      const tree = await readTree(api, repositoryUrl, branch.object_id, currentPath, controller.signal);
      if (!controller.signal.aborted) {
        setEntries(tree);
        setHead(branch.object_id);
      }
    })()
      .catch((e) => {
        if (!controller.signal.aborted) setError(asError(e));
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => {
      controller.abort();
      pendingFile.current?.abort();
    };
  }, [api, repositoryUrl, refName, defaultRef, currentPath, reload]);
  function goToPath(path: string) {
    if (editing) return false;
    pendingFile.current?.abort();
    setCurrentPath(path);
    setFile(null);
    setEditing(false);
    setCommitted("");
    setError("");
    return true;
  }
  async function open(entry: TreeEntry) {
    const path = currentPath ? currentPath + "/" + entry.name : entry.name;
    if (entry.kind === "tree") {
      goToPath(path);
      return;
    }
    if (!goToPath(currentPath)) return;
    const controller = new AbortController();
    pendingFile.current = controller;
    try {
      const content = await readBlob(api, repositoryUrl, head, path, controller.signal);
      if (!controller.signal.aborted) {
        setFile({ path, content, oid: head, mode: entry.mode });
      }
    } catch (e) {
      if (!controller.signal.aborted) setError(asError(e));
    }
  }
  const parts = currentPath ? currentPath.split("/") : [];
  return (
    <div className={editing ? "" : "grid grid-cols-[minmax(0,1fr)_320px] gap-4 max-[820px]:block"}>
      <div>
        {!editing && (
          <>
            <div className="mb-3 flex flex-wrap items-center gap-3">
              <select
                className="j-input max-w-[220px]"
                value={refName}
                aria-label={tr("currentBranch")}
                onChange={(event) => {
                  if (goToPath("")) setRefName(event.target.value);
                }}
              >
                <option value={defaultRef}>{defaultRef}</option>
                {branchItems
                  .filter((branch) => branch.name !== defaultRef)
                  .map((branch) => (
                    <option value={branch.name} key={branch.name}>
                      {branch.name}
                    </option>
                  ))}
              </select>
              {head && <span className="font-mono text-xs text-[var(--muted)]">{shortId(head)}</span>}
              {head && (
                <button
                  className="j-btn j-btn-sm max-[820px]:min-h-11"
                  aria-haspopup="dialog"
                  onClick={() => {
                    pendingFile.current?.abort();
                    setSearching(true);
                  }}
                >
                  <Icon name="search" size={15} />
                  {tr("codeSearch")}
                </button>
              )}
              {canAdd && (
                <button
                  className={`j-btn j-btn-sm max-[820px]:min-h-11 ${initial ? "j-btn-primary" : ""}`}
                  aria-haspopup="dialog"
                  onClick={() => {
                    pendingFile.current?.abort();
                    setAdding(true);
                  }}
                >
                  <Icon name="plus" size={15} />
                  {tr("newFile")}
                </button>
              )}
              {adding && canAdd && (
                <Suspense fallback={<span role="status">{tr("loadingDetails")}</span>}>
                  <NewFile
                    key={head}
                    api={api}
                    url={repositoryUrl}
                    branch={refName}
                    head={head}
                    directory={currentPath}
                    close={() => setAdding(false)}
                    open={(path) => {
                      setAdding(false);
                      setCommitted("");
                      setError("");
                      setFile({ path, oid: head, content: "", mode: "100644", added: true });
                      setEditing(true);
                    }}
                  />
                </Suspense>
              )}
              {searching && head && (
                <Suspense fallback={<span role="status">{tr("loadingDetails")}</span>}>
                  <CodeSearch
                    key={head}
                    api={api}
                    url={repositoryUrl}
                    branch={refName}
                    head={head}
                    directory={currentPath}
                    close={() => setSearching(false)}
                    open={(hit) => {
                      setSearching(false);
                      setCommitted("");
                      setError("");
                      setFile(hit);
                    }}
                    refresh={() => {
                      setSearching(false);
                      goToPath("");
                      refresh((n) => n + 1);
                    }}
                  />
                </Suspense>
              )}
              {head && !protectedRef && propose && (
                <button className="j-btn j-btn-primary j-btn-sm" onClick={() => propose({ source: refName })}>
                  {tr("newPullRequest")}
                </button>
              )}
              <button
                className="j-btn j-btn-sm"
                disabled={loading}
                onClick={() => {
                  if (goToPath(currentPath)) refresh((n) => n + 1);
                }}
              >
                {tr("refresh")}
              </button>
            </div>
            <div className="mb-3 flex flex-wrap items-center gap-1 text-xs text-[var(--muted)]">
              <button className="font-semibold text-[var(--brand)]" onClick={() => goToPath("")}>
                {owner}/{name}
              </button>
              {parts.map((part, index) => {
                const path = parts.slice(0, index + 1).join("/");
                return (
                  <span key={path} className="min-w-0 break-all">
                    {" "}
                    /{" "}
                    <button className="font-semibold text-[var(--brand)]" onClick={() => goToPath(path)}>
                      {part}
                    </button>
                  </span>
                );
              })}
            </div>
            {!file && committed && (
              <p role="status" className="mb-3 text-sm break-all text-[var(--ok)]">
                {tr("committed")} {committed.slice(0, 8)} {tr("to")} {refName}
              </p>
            )}
            <div className="j-card mb-4 overflow-hidden">
              {error && (
                <p role="alert" className="px-[18px] py-3 text-sm text-[var(--bad)]">
                  {error}
                </p>
              )}
              {loading ? (
                <Empty title={tr("loadingFileTree")} />
              ) : entries.length ? (
                entries.map((entry) => (
                  <button
                    className="flex w-full items-center gap-3 border-b px-[18px] py-3 text-left last:border-0 hover:bg-[var(--bg2)]"
                    style={{ borderColor: "var(--line2)" }}
                    key={entry.name}
                    onClick={() => open(entry)}
                  >
                    <Icon name={entry.kind === "tree" ? "folder" : "file"} size={16} />
                    <span className="min-w-0 font-semibold break-all text-[var(--brand)]">{entry.name}</span>
                    <span className="ml-auto text-xs text-[var(--muted)]">
                      {entry.kind === "tree" ? tr("directory") : tr("view")}
                    </span>
                  </button>
                ))
              ) : (
                <Empty
                  title={
                    error
                      ? tr("cannotReadFileTree")
                      : head
                        ? tr("emptyDirectory")
                        : tr(initial ? "noCommitsYet" : "noBranches")
                  }
                  detail={initial && canAdd ? tr("useTheCloneUrlAboveToPush", refName) : undefined}
                />
              )}
            </div>
          </>
        )}
        {file && (
          <Suspense fallback={<p role="status">{tr("loadingDetails")}</p>}>
            <RepoFile
              key={JSON.stringify([repo.id, refName, file.oid, file.path, author])}
              repository={repo.id}
              file={file}
              api={api}
              url={repositoryUrl}
              branch={refName}
              author={author}
              writable={repo.can_push}
              protectedRef={protectedRef}
              editing={editing}
              loading={loading}
              committed={committed}
              propose={propose}
              toggle={() => {
                if (file.added) setFile(null);
                setEditing(!editing);
              }}
              saved={(branch, updated, commit) => {
                setRefName(branch);
                setFile(updated);
                setCurrentPath(updated?.path.split("/").slice(0, -1).join("/") ?? "");
                setEditing(false);
                setCommitted(commit);
                refresh((n) => n + 1);
              }}
            />
          </Suspense>
        )}
      </div>
      {!editing && (
        <div className="flex flex-col gap-4">
          <div className="j-card">
            <CardHead title={tr("about")} />
            <div className="space-y-3 p-[18px] text-sm">
              <p>
                {term(repo?.visibility ?? "private")} {tr("defaultBranch")} <b>{repo?.default_branch ?? "main"}</b>
              </p>
              <p className="text-xs text-[var(--muted)]">
                {branchItems.length} {tr("branchesCreated")} {time(repo?.created_at)}
              </p>
            </div>
          </div>
          {repo.project_access && (
            <div className="j-card">
              <CardHead title={tr("agent")} />
              <dl className="grid grid-cols-[1fr_auto] gap-2 px-[18px] py-4 text-[13px]">
                <dt className="text-[var(--muted)]">{tr("totalRuns")}</dt>
                <dd className="m-0 font-semibold">
                  {
                    data.runs.filter((run) =>
                      data.tasks.some((task) => task.id === run.task_id && task.repository_name === repo?.name),
                    ).length
                  }
                </dd>
              </dl>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
