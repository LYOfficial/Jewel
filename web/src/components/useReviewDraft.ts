// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, useFeedback } from "../i18n";
import { openReviewDraft, openSummaryDraft, type ReviewDraft, type SummaryDraft } from "./reviewDraft";
import { sessionToken } from "./session";

export type DraftScope = Pick<ReviewDraft, "source" | "target" | "revision"> & { id: string };
type Slot<T> = { read(): Promise<T | null>; save(value: T): Promise<void>; clear(): void };
type Access<T> = { slot: Slot<T>; token: string };
type State<T> =
  | { status: "unavailable" }
  | { status: "none" | "invalid" | "stale" | "uncertain"; access: Access<T> }
  | { status: "ready"; access: Access<T>; value: T };

function check<T>(access: Access<T>) {
  if (sessionToken() !== access.token) throw new MessageError("sessionChanged");
  return access.slot;
}

// The enclosing ReviewDiff is keyed by PR, reviewer, revision, both OIDs and state.
// No storage is opened in run history, team approvals or a closed request.
export function useReviewDraft(scope?: DraftScope) {
  return useDraft<ReviewDraft>(scope?.id, scope, openReviewDraft, (a, b) =>
    a.severity === b.severity && a.suggestion === b.suggestion && a.anchor.path === b.anchor.path &&
    a.anchor.side === b.anchor.side && a.anchor.line === b.anchor.line,
  );
}

// Keep the pending marker across diff refreshes caused by a successful POST.
export function useSummaryDraft(id?: string, scope?: DraftScope) {
  return useDraft<SummaryDraft>(id, scope, openSummaryDraft);
}

function useDraft<T extends SummaryDraft>(
  id: string | undefined,
  scope: DraftScope | undefined,
  open: (pr: string, token: string) => Promise<Slot<T>>,
  sameDetails?: (a: T, b: T) => boolean,
) {
  const [state, setState] = useState<State<T>>();
  const [working, setWorking] = useState(false);
  const [failure, setFailure] = useFeedback();
  const active = useRef(false);
  const version = JSON.stringify([id, scope?.revision, scope?.source, scope?.target]);
  const latest = useRef(version);
  useLayoutEffect(() => {
    latest.current = version;
    return () => { latest.current = ""; };
  }, [version]);
  useEffect(() => {
    setState(undefined);
    if (!id) return;
    active.current = true;
    let stopped = false;
    async function read(pr: string) {
      let access: Access<T> | undefined;
      try {
        const token = sessionToken();
        if (!token) return;
        access = { token, slot: await open(pr, token) };
        const value = await check(access).read();
        check(access);
        if (stopped) return;
        if (!value) setState({ status: "none", access });
        else if (value.pending) setState({ status: "uncertain", access });
        else setState({ status: "ready", access, value });
      } catch {
        if (!stopped) setState(access ? { status: "invalid", access } : { status: "unavailable" });
      }
    }
    void read(id);
    return () => {
      stopped = true;
      active.current = false;
    };
  }, [id, open]);

  const access = state && "access" in state ? state.access : undefined;
  const saved = state?.status === "ready" ? state.value : undefined;
  const matches =
    saved && scope && saved.source === scope.source && saved.target === scope.target && saved.revision === scope.revision;

  function discard() {
    if (!access || working) return false;
    try {
      check(access).clear();
      setState({ status: "none", access });
      setFailure(null);
      return true;
    } catch {
      setFailure("operationFailed");
      return false;
    }
  }

  async function restore(verify: () => Promise<boolean>, apply: (value: T) => void) {
    if (!access || !saved || !matches || working) return;
    setWorking(true);
    setFailure(null);
    try {
      check(access);
      const current = await verify();
      if (!active.current || latest.current !== version) return;
      if (!current) {
        setState({ status: "stale", access });
        return;
      }
      // Recheck expiration and integrity after the network round trip.
      const value = await check(access).read().catch(() => null);
      check(access);
      if (!active.current || latest.current !== version) return;
      if (
        !value || value.pending || value.source !== saved.source || value.target !== saved.target ||
        value.revision !== saved.revision || value.body !== saved.body || (sameDetails && !sameDetails(value, saved))
      ) setState({ status: "invalid", access });
      else apply(saved);
    } catch (error) {
      setFailure(error instanceof ApiError || error instanceof MessageError ? error : "couldNotLoadDataTryAgain");
    } finally {
      setWorking(false);
    }
  }

  async function save(value: T) {
    if (!access || working || state?.status === "uncertain") return false;
    setWorking(true);
    setFailure(null);
    try {
      await check(access).save(value);
      check(access);
      if (!active.current) return false;
      setState({ status: "ready", access, value });
      return true;
    } catch {
      setFailure("reviewDraftFailed");
      return false;
    } finally {
      setWorking(false);
    }
  }

  // Before sending a resumed draft, persist the uncertainty marker. Even a
  // refresh during the POST must not revive it as a sendable draft.
  async function publish(value: T, send: () => Promise<void>) {
    if (!access || !matches || working) return false;
    setWorking(true);
    setFailure(null);
    try {
      try {
        await check(access).save({ ...value, pending: true });
        check(access);
        if (!active.current) return false;
        if (latest.current !== version || location.hash.split("?")[0] !== `#/pr/${encodeURIComponent(id!)}`) {
          setState({ status: "uncertain", access });
          return false;
        }
      } catch {
        setFailure("reviewDraftFailed");
        return false;
      }
      setState({ status: "uncertain", access });
      try {
        await send();
      } catch (error) {
        // writePull has already performed the read-back for ambiguous responses.
        if (error instanceof ApiError && error.status >= 400 && error.status < 500 && error.status !== 408) {
          try {
            await check(access).save(value);
            setState({ status: "ready", access, value });
          } catch {
            setFailure("reviewDraftFailed");
          }
          throw error;
        }
        throw new MessageError("reviewDraftUnconfirmed");
      }
      try {
        check(access).clear();
        setState({ status: "none", access });
      } catch {
        setFailure("operationFailed");
      }
      return true;
    } finally {
      setWorking(false);
    }
  }

  return {
    loading: !!id && !state,
    status: state?.status === "ready" && !matches ? ("stale" as const) : (state?.status ?? "none"),
    saved: matches ? saved : undefined,
    enabled: !!access && state?.status !== "uncertain",
    working,
    failure,
    discard,
    restore,
    save,
    publish,
    resetFeedback: () => setFailure(null),
  };
}
