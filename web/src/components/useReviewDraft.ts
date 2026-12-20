// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useRef, useState } from "react";
import { ApiError, MessageError, useFeedback } from "../i18n";
import { openReviewDraft, type ReviewDraft } from "./reviewDraft";
import { sessionToken } from "./session";

export type DraftScope = Pick<ReviewDraft, "source" | "target" | "revision"> & { id: string };
type Slot = Awaited<ReturnType<typeof openReviewDraft>>;
type Access = { slot: Slot; token: string };
type State =
  | { status: "unavailable" }
  | { status: "none" | "invalid" | "stale" | "uncertain"; access: Access }
  | { status: "ready"; access: Access; value: ReviewDraft };

function check(access: Access) {
  if (sessionToken() !== access.token) throw new MessageError("sessionChanged");
  return access.slot;
}

// The enclosing ReviewDiff is keyed by PR, reviewer, revision, both OIDs and state.
// No storage is opened in run history, team approvals or a closed request.
export function useReviewDraft(scope?: DraftScope) {
  const [state, setState] = useState<State>();
  const [working, setWorking] = useState(false);
  const [failure, setFailure] = useFeedback();
  const active = useRef(false);
  const id = scope?.id;
  useEffect(() => {
    if (!id) return;
    active.current = true;
    let stopped = false;
    async function read(pr: string) {
      let access: Access | undefined;
      try {
        const token = sessionToken();
        if (!token) return;
        access = { token, slot: await openReviewDraft(pr, token) };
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
  }, [id]);

  const access = state && "access" in state ? state.access : undefined;
  const saved = state?.status === "ready" ? state.value : undefined;
  const matches =
    saved && scope && saved.source === scope.source && saved.target === scope.target && saved.revision === scope.revision;

  function discard() {
    if (!access || working) return;
    try {
      check(access).clear();
      setState({ status: "none", access });
      setFailure(null);
    } catch {
      setFailure("operationFailed");
    }
  }

  async function restore(verify: () => Promise<boolean>, apply: (value: ReviewDraft) => void) {
    if (!access || !saved || !matches || working) return;
    setWorking(true);
    setFailure(null);
    try {
      check(access);
      const current = await verify();
      if (!active.current) return;
      if (!current) {
        setState({ status: "stale", access });
        return;
      }
      // Recheck expiration and integrity after the network round trip.
      const value = await check(access).read().catch(() => null);
      check(access);
      if (!active.current) return;
      if (
        !value || value.pending || value.source !== saved.source || value.target !== saved.target ||
        value.revision !== saved.revision || value.body !== saved.body || value.severity !== saved.severity ||
        value.suggestion !== saved.suggestion || value.anchor.path !== saved.anchor.path ||
        value.anchor.side !== saved.anchor.side || value.anchor.line !== saved.anchor.line
      ) setState({ status: "invalid", access });
      else apply(saved);
    } catch (error) {
      setFailure(error instanceof ApiError || error instanceof MessageError ? error : "couldNotLoadDataTryAgain");
    } finally {
      setWorking(false);
    }
  }

  async function save(value: ReviewDraft) {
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
  async function publish(value: ReviewDraft, send: () => Promise<void>) {
    if (!access || !matches || working) return false;
    setWorking(true);
    setFailure(null);
    try {
      try {
        await check(access).save({ ...value, pending: true });
        check(access);
        if (!active.current) return false;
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
