// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, useFeedback } from "../i18n";
import { openCodeDraft, type CodeDraft } from "./codeDraft";
import { validRepositories } from "./dashboardRead";
import type { Api, Repository } from "./JewelApp";
import { validBranches, type Branches } from "./repositoryRead";
import type { SourceFile } from "./RepoFile";
import { sessionToken } from "./session";

type Access = {
  token: string;
  slot: Awaited<ReturnType<typeof openCodeDraft>>;
  attached?: CodeDraft;
};
type State =
  | { status: "unavailable" }
  | { status: "none" | "stale" | "invalid" | "uncertain"; access: Access }
  | { status: "ready"; access: Access; value: CodeDraft };

// RepoCode keys the editor on repository, branch, path, base OID and author.
export function useCodeDraft(api: Api, repository: string, url: string, branch: string, files: SourceFile[], current: SourceFile) {
  const [states, setStates] = useState(new Map<string, State>());
  const [feedback, setFeedback] = useFeedback();
  const [working, setWorking] = useState(false);
  const [observed, setObserved] = useState("");
  // Only the original path identifies a tab. A close followed by an immediate
  // reopen must invalidate any decrypt or save still finishing for the old tab.
  const active = useRef(new Map<string, { access?: Access }>());
  const uncertain = files.find((f) => f.path === current.path && states.get(f.path)?.status === "uncertain") ??
    files.find((f) => states.get(f.path)?.status === "uncertain");
  const blocked = !!uncertain || files.some((f) => !states.has(f.path));
  const file = uncertain ?? current;
  const { path, oid, mode } = file;
  const state = states.get(path);
  const access = state && "access" in state ? state.access : undefined;

  function setState(next: State, key = path) {
    setStates((prev) => new Map(prev).set(key, next));
  }

  function check(handle: Access, key = path) {
    if (active.current.get(key)?.access !== handle || sessionToken() !== handle.token) throw new MessageError("sessionChanged");
    return handle.slot;
  }

  useLayoutEffect(() => () => active.current.clear(), []);
  useLayoutEffect(() => {
    setFeedback(null);
  }, [path]);

  useLayoutEffect(() => {
    async function load({ path, oid, mode }: SourceFile) {
      const entry: { access?: Access } = {};
      active.current.set(path, entry);
      let handle: Access | undefined;
      try {
        const token = sessionToken();
        if (!token) throw new MessageError("sessionChanged");
        const slot = await openCodeDraft(repository, branch, path, token);
        if (active.current.get(path) !== entry) return;
        entry.access = handle = { token, slot };
        const value = await check(handle, path).read();
        check(handle, path);
        if (!value) setState({ status: "none", access: handle }, path);
        else if (value.pending) setState({ status: "uncertain", access: handle }, path);
        else if (value.oid !== oid || value.mode !== mode) setState({ status: "stale", access: handle }, path);
        else setState({ status: "ready", value, access: handle }, path);
      } catch {
        if (active.current.get(path) === entry)
          setState(handle ? { status: "invalid", access: handle } : { status: "unavailable" }, path);
      }
    }
    for (const key of active.current.keys()) {
      if (files.some((f) => f.path === key)) continue;
      active.current.delete(key);
      setStates((prev) => {
        const next = new Map(prev);
        next.delete(key);
        return next;
      });
    }
    for (const f of files) if (!active.current.has(f.path)) void load(f);
  }, [files, repository, branch]);

  async function head(name: string, signal: AbortSignal) {
    const list = await api<Branches>(url + "/branches", { signal, cache: "no-store" }, 200);
    if (!validBranches(list)) throw new MessageError("couldNotLoadDataTryAgain");
    return list.items.find((b) => b.name === name)?.object_id;
  }

  async function edit(text: string, restore?: (text: string) => void) {
    if (!access || working || (state?.status !== "ready" && state?.status !== "none")) return;
    if (restore && (state.status !== "ready" || text !== file.content)) return;
    setWorking(true);
    setFeedback(null);
    try {
      check(access);
      const signal = AbortSignal.timeout(15000);
      const [base, list] = await Promise.all([
        head(branch, signal),
        api<{ items: Repository[] }>("/api/v1/repositories", { signal, cache: "no-store" }, 200),
      ]);
      check(access);
      signal.throwIfAborted();
      if (!validRepositories(list?.items)) throw new MessageError("couldNotLoadDataTryAgain");
      const repo = list.items.find((r) => r.id === repository);
      if (!repo?.can_push || url !== `/api/v1/repositories/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}`)
        throw new MessageError("accessDenied");
      if (base !== oid) {
        if (state.status === "ready") setState({ status: "stale", access });
        else setFeedback("codeDraftStale");
        return;
      }
      if (restore && state.status === "ready") {
        const value = await check(access).read().catch(() => null);
        check(access);
        if (!value || value.pending || value.oid !== oid || value.mode !== mode || value.text !== state.value.text) {
          setState({ status: value?.pending ? "uncertain" : "invalid", access });
          return;
        }
        restore(value.text);
        access.attached = value;
        setFeedback("codeDraftRestored");
      } else {
        const value = { oid, mode, text };
        await check(access).save(value);
        check(access);
        access.attached = value;
        setState({ status: "ready", access, value });
        setFeedback("codeDraftSaved");
      }
    } catch (error) {
      if (active.current.get(path)?.access === access)
        setFeedback(error instanceof ApiError || error instanceof MessageError ? error : "codeDraftFailed");
    } finally {
      setWorking(false);
    }
  }

  function discard() {
    if (!access || working) return;
    try {
      check(access).clear();
      access.attached = undefined;
      setState({ status: "none", access });
      if (![...states.values()].some((s) => s !== state && s.status === "uncertain")) setObserved("");
      setFeedback(null);
    } catch {
      setFeedback("codeDraftFailed");
    }
  }

  // Only consume saved copies that this editor explicitly saved or restored.
  // Finish every pending write before dispatching the single Git request.
  async function commit<T>(paths: string[], target: string, send: () => Promise<T>): Promise<T> {
    if (blocked) throw new MessageError("codeDraftUnconfirmed");
    const marked: { key: string; access: Access; value: CodeDraft }[] = [];
    async function undo() {
      let failed = false;
      for (const { key, access, value } of marked) {
        try {
          await check(access, key).save(value);
        } catch {
          failed = true;
          setState({ status: "uncertain", access }, key);
        }
      }
      if (failed) throw new UnconfirmedDraft();
    }
    try {
      for (const key of paths) {
        const access = active.current.get(key)?.access;
        const value = access?.attached;
        if (!access || !value) continue;
        await check(access, key).save({ ...value, pending: true });
        marked.push({ key, access, value });
        check(access, key);
      }
    } catch {
      await undo();
      throw new MessageError("codeDraftFailed");
    }
    if (!marked.length) return send();
    setFeedback(null);
    let result: T;
    try {
      result = await send();
    } catch (error) {
      if (error instanceof ApiError && error.code && error.status >= 400 && error.status < 500 && error.status !== 408) {
        await undo();
        throw error;
      }
      // The observed tip alone cannot prove authorship of this commit.
      for (const { key, access } of marked) setState({ status: "uncertain", access }, key);
      const tip = await head(target, AbortSignal.timeout(10000)).catch(() => undefined);
      setObserved(tip ? `${target} · ${tip}` : target);
      throw new UnconfirmedDraft();
    }
    for (const { key, access } of marked) {
      try {
        check(access, key).clear();
        access.attached = undefined;
      } catch {
        // A leftover pending record remains protected. Never retry a confirmed POST.
      }
    }
    return result;
  }

  return { path, blocked, status: state?.status, working, feedback, observed, edit, discard, commit, reset: () => setFeedback(null) };
}

export class UnconfirmedDraft extends Error {}
