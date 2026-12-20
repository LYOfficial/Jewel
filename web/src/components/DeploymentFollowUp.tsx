// SPDX-License-Identifier: GPL-3.0-or-later
import { useId, useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, useLanguage, type Message } from "../i18n";
import { Icon } from "./Icon";
import type { Api, Deployment } from "./JewelApp";

type FollowUp = {
  deployment_id: string;
  run_id: string;
  server_id: string;
  revision: string;
  rollback_revision: string | null;
  task_id: string;
  repository_owner: string;
  repository_name: string;
  result: "Failed" | "RolledBack" | "RollbackFailed";
  investigation_run_id: string | null;
};

const explanation = {
  Failed: "followUpFailed",
  RolledBack: "followUpRolledBack",
  RollbackFailed: "followUpRollbackFailed",
} as const;

function valid(next: FollowUp, item: Deployment, expected?: FollowUp) {
  const text = (s: unknown) => typeof s === "string" && s.length > 0 && s === s.trim() && !/[\uD800-\uDFFF]/u.test(s);
  return (
    next?.deployment_id === item.id &&
    text(next.run_id) &&
    next.run_id === item.run_id &&
    next.server_id === item.server_id &&
    next.revision === item.revision &&
    next.rollback_revision === (item.rollback_revision ?? null) &&
    item.health === "failed" &&
    (item.state === "rolled_back"
      ? next.result === "RolledBack"
      : item.state === "failed" && (next.result === "Failed" || next.result === "RollbackFailed")) &&
    [next.task_id, next.repository_owner, next.repository_name].every(text) &&
    (next.investigation_run_id === null ||
      (text(next.investigation_run_id) && next.investigation_run_id !== next.run_id)) &&
    (!expected ||
      (next.task_id === expected.task_id &&
        next.repository_owner === expected.repository_owner &&
        next.repository_name === expected.repository_name &&
        next.result === expected.result))
  );
}

function denied(error: unknown) {
  return (
    (error instanceof MessageError && error.key === "sessionChanged") ||
    (error instanceof ApiError && [401, 403, 404].includes(error.status))
  );
}

type Panel =
  | { stage: "pending"; message: Message }
  | { stage: "error"; message: Message; expected?: FollowUp }
  | { stage: "ready" | "confirm"; data: FollowUp };

export default function DeploymentFollowUp({ api, item }: { api: Api; item: Deployment }) {
  const { tr } = useLanguage();
  const section = useId();
  const [panel, setPanel] = useState<Panel>();
  const active = useRef<AbortController | null>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const { id, run_id, server_id, revision, rollback_revision, state, health } = item;

  useLayoutEffect(() => {
    setPanel(undefined);
    return () => {
      active.current?.abort();
      active.current = null;
    };
  }, [api, id, run_id, server_id, revision, rollback_revision, state, health]);

  function close() {
    active.current?.abort();
    active.current = null;
    setPanel(undefined);
  }

  async function load(create?: FollowUp) {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    toggle.current?.focus({ preventScroll: true });
    setPanel({ stage: "pending", message: create ? "working" : "loadingDetails" });
    const expected = create ?? (panel?.stage === "error" ? panel.expected : undefined);

    async function request(submit?: FollowUp) {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
      signal.throwIfAborted();
      const next = await api<FollowUp>(
        `/api/v1/deployments/${encodeURIComponent(id)}/follow-up`,
        submit
          ? {
              method: "POST",
              signal,
              body: JSON.stringify({ run_id, server_id, revision, task_id: submit.task_id, confirm: true }),
            }
          : { signal, cache: "no-store" },
        200,
      );
      signal.throwIfAborted();
      if (!valid(next, item, expected) || (submit && !next.investigation_run_id))
        throw new MessageError("couldNotLoadDataTryAgain");
      return next;
    }

    try {
      let data: FollowUp;
      try {
        data = await request(create);
      } catch (error) {
        if (!create || denied(error) || controller.signal.aborted) throw error;
        // A lost receipt may hide a successful creation. Reconcile once by GET only.
        setPanel({ stage: "pending", message: "loadingDetails" });
        data = await request();
        if (!data.investigation_run_id) throw new MessageError("runUnconfirmed");
      }
      if (!controller.signal.aborted) setPanel({ stage: "ready", data });
    } catch (error) {
      if (controller.signal.aborted) return;
      if (denied(error)) setPanel({ stage: "error", message: "inboxExpired" });
      else setPanel({ stage: "error", message: expected ? "runUnconfirmed" : "couldNotLoadDataTryAgain", expected });
    } finally {
      if (active.current === controller) active.current = null;
    }
  }

  const data = panel && "data" in panel ? panel.data : undefined;
  return (
    <section data-follow-up className="border-b border-[var(--line2)] text-sm wrap-anywhere">
      <button
        type="button"
        ref={toggle}
        data-follow-up-toggle
        aria-expanded={!!panel}
        aria-controls={section}
        className="flex min-h-11 w-full items-center gap-2 px-4 py-2 text-left font-semibold hover:bg-[var(--bg2)]"
        onClick={() => (panel ? close() : void load())}
      >
        <Icon name="chevron" size={16} className={panel ? "rotate-90" : ""} />
        {tr("followUpToggle")}
      </button>
      <div id={section} hidden={!panel} className="space-y-3 px-5 pb-4">
        {panel?.stage === "pending" && <p role="status">{tr(panel.message)}</p>}
        {panel?.stage === "error" && (
          <>
            <p role="alert">{tr(panel.message)}</p>
            <button type="button" data-follow-up-retry className="j-btn min-h-11" onClick={() => void load()}>
              {tr("refresh")}
            </button>
          </>
        )}
        {data && (
          <>
            <p role="status">{tr(explanation[data.result])}</p>
            <dl className="space-y-1 [&_dt]:text-[var(--muted)]">
              <dt>{tr("repository")}</dt>
              <dd>
                {data.repository_owner}/{data.repository_name}
              </dd>
              <dt>{tr("followUpTask")}</dt>
              <dd className="font-mono">{data.task_id}</dd>
            </dl>
            {data.investigation_run_id ? (
              <a
                data-follow-up-open
                className="j-btn min-h-11"
                href={`#/run/${encodeURIComponent(data.investigation_run_id)}`}
              >
                {tr("followUpOpen")}
              </a>
            ) : (
              <>
                <p id={`${section}-hint`}>{tr("followUpHint")}</p>
                <div className="flex flex-col items-start gap-2">
                  {panel?.stage === "confirm" ? (
                    <button
                      type="button"
                      data-follow-up-cancel
                      className="j-btn min-h-11"
                      onClick={() => setPanel({ stage: "ready", data })}
                    >
                      {tr("cancel")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      data-follow-up-start
                      aria-describedby={`${section}-hint`}
                      className="j-btn min-h-11"
                      onClick={() => setPanel({ stage: "confirm", data })}
                    >
                      {tr("followUpStart")}
                    </button>
                  )}
                  {panel?.stage === "confirm" && (
                    <button
                      type="button"
                      data-follow-up-confirm
                      aria-describedby={`${section}-hint`}
                      className="j-btn j-btn-primary min-h-11"
                      onClick={() => void load(data)}
                    >
                      {tr("followUpConfirm")}
                    </button>
                  )}
                </div>
              </>
            )}
          </>
        )}
      </div>
    </section>
  );
}
