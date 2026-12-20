// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, useFeedback } from "../i18n";
import { openCodeDraft, type CodeDraft } from "./codeDraft";
import { validRepositories } from "./dashboardRead";
import type { Api, Repository } from "./JewelApp";
import { validBranches, type Branches } from "./repositoryRead";
import type { SourceFile } from "./RepoFile";
import { sessionToken } from "./session";

type Access = { token: string; slot: Awaited<ReturnType<typeof openCodeDraft>> };
type State =
  | { status: "unavailable" }
  | { status: "none" | "stale" | "invalid" | "uncertain"; access: Access }
  | { status: "ready"; access: Access; value: CodeDraft };

// RepoCode keys the editor on repository, branch, path, base OID and author.
export function useCodeDraft(api: Api, repository: string, url: string, branch: string, file: SourceFile, enabled: boolean) {
  const { path, oid, mode } = file;
  const [state, setState] = useState<State>();
  const [feedback, setFeedback] = useFeedback();
  const [working, setWorking] = useState(false);
  const [observed, setObserved] = useState("");
  const active = useRef<Access | null>(null);
  // A saved copy discovered on entry may belong to a different edit. Only
  // consume it if this editor actually saved or restored that copy.
  const attached = useRef<CodeDraft | null>(null);
  const access = state && "access" in state ? state.access : undefined;

  function check(handle: Access) {
    if (active.current !== handle || sessionToken() !== handle.token) throw new MessageError("sessionChanged");
    return handle.slot;
  }

  useLayoutEffect(() => {
    setState(undefined);
    setFeedback(null);
    setObserved("");
    attached.current = null;
    if (!enabled) return;
    let closed = false;
    async function load() {
      let handle: Access | undefined;
      try {
        const token = sessionToken();
        if (!token) throw new MessageError("sessionChanged");
        const slot = await openCodeDraft(repository, branch, path, token);
        if (closed) return;
        active.current = handle = { token, slot };
        const value = await check(handle).read();
        check(handle);
        if (!value) setState({ status: "none", access: handle });
        else if (value.pending) setState({ status: "uncertain", access: handle });
        else if (value.oid !== oid || value.mode !== mode) setState({ status: "stale", access: handle });
        else setState({ status: "ready", value, access: handle });
      } catch {
        if (!closed) setState(handle ? { status: "invalid", access: handle } : { status: "unavailable" });
      }
    }
    void load();
    return () => {
      closed = true;
      active.current = null;
    };
  }, [repository, branch, path, oid, mode, enabled]);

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
        attached.current = value;
        setFeedback("codeDraftRestored");
      } else {
        const value = { oid, mode, text };
        await check(access).save(value);
        check(access);
        attached.current = value;
        setState({ status: "ready", access, value });
        setFeedback("codeDraftSaved");
      }
    } catch (error) {
      if (active.current === access)
        setFeedback(error instanceof ApiError || error instanceof MessageError ? error : "codeDraftFailed");
    } finally {
      setWorking(false);
    }
  }

  function discard() {
    if (!access || working) return;
    try {
      check(access).clear();
      attached.current = null;
      setState({ status: "none", access });
      setObserved("");
      setFeedback(null);
    } catch {
      setFeedback("codeDraftFailed");
    }
  }

  // Mark the saved snapshot before dispatch. A lost response, including a
  // reload during the POST, must never make that snapshot sendable again.
  async function commit<T>(includesFile: boolean, target: string, send: () => Promise<T>): Promise<T> {
    if (enabled && (!state || state.status === "uncertain")) throw new MessageError("codeDraftUnconfirmed");
    const value = attached.current;
    if (!includesFile || !value || !access) return send();
    try {
      await check(access).save({ ...value, pending: true });
      check(access);
    } catch {
      throw new MessageError("codeDraftFailed");
    }
    setFeedback(null);
    let result: T;
    try {
      result = await send();
    } catch (error) {
      if (error instanceof ApiError && error.code && error.status >= 400 && error.status < 500 && error.status !== 408) {
        try {
          await check(access).save(value);
          check(access);
        } catch {
          setState({ status: "uncertain", access });
          throw new UnconfirmedDraft();
        }
        throw error;
      }
      // The observed tip alone cannot prove authorship of this commit.
      if (active.current === access) {
        setState({ status: "uncertain", access });
        const tip = await head(target, AbortSignal.timeout(10000)).catch(() => undefined);
        if (active.current === access) setObserved(tip ? `${target} · ${tip}` : target);
      }
      throw new UnconfirmedDraft();
    }
    discard();
    return result;
  }

  function detach() {
    attached.current = null;
    setFeedback(null);
  }
  return { status: state?.status, working, feedback, observed, edit, discard, commit, detach, reset: () => setFeedback(null) };
}

export class UnconfirmedDraft extends Error {}
