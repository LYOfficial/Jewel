// SPDX-License-Identifier: GPL-3.0-or-later
import { useState, type FormEvent } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import type { Resource } from "./useResource";

export type AutoMergeReceipt = { run_id: string; configuration: { command: string[]; held: boolean } | null };
const bytes = (s: string) => new TextEncoder().encode(s).length;

function validCommand(args: string[]) {
  return (
    Array.isArray(args) &&
    args.length > 0 &&
    args.length <= 64 &&
    args.every((a) => typeof a === "string" && !a.includes("\0") && bytes(a) <= 4096) &&
    !!args[0].trim() &&
    !args[0].startsWith("__jewel_")
  );
}

export function validConfig(value: AutoMergeReceipt, run: string) {
  const cfg = value?.configuration;
  return value?.run_id === run && (cfg === null || (typeof cfg?.held === "boolean" && validCommand(cfg.command)));
}

type Props = {
  url: string;
  run: string;
  api: Api;
  config: Resource<AutoMergeReceipt>;
  locked: boolean;
  reload: () => void;
};

export default function AutoMergeSetup({ url, run, api, config, locked, reload }: Props) {
  const { tr } = useLanguage();
  const [command, setCommand] = useState("");
  const [held, setHeld] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useFeedback();
  const saved = config.value?.configuration;
  const disabled = locked || saving || saved !== null;
  async function confirm(e: FormEvent) {
    e.preventDefault();
    if (disabled) return;
    const args = command.trim().split(/\r?\n/);
    const body = JSON.stringify({ command: args, held, confirm: true });
    if (!validCommand(args) || args.some((a) => !a.trim()) || bytes(body) > 32768) {
      setError("enterAProgramAndArgumentsOnePer");
      return;
    }
    if (
      !window.confirm(
        tr(
          "confirmAutoMerge",
          JSON.stringify(args),
          held ? tr("putOnHoldUntilReleasedInThe") : tr("mergeAutomaticallyWhenChecksPass"),
        ),
      )
    )
      return;
    setSaving(true);
    setError(null);
    try {
      const result = await api<AutoMergeReceipt>(
        url,
        { method: "POST", body, signal: AbortSignal.timeout(15000) },
        201,
      );
      if (
        !validConfig(result, run) ||
        result.configuration?.held !== held ||
        JSON.stringify(result.configuration.command) !== JSON.stringify(args)
      )
        setError("autoMergeUnconfirmed");
      reload();
    } catch (e) {
      if (e instanceof ApiError && (e.status < 400 || e.status === 408 || e.status === 409 || e.status >= 500)) {
        setError("autoMergeUnconfirmed");
        reload();
      } else {
        setError(asError(e));
        if (e instanceof ApiError && e.status === 403) reload();
      }
    } finally {
      setSaving(false);
    }
  }
  return (
    <section
      className="mt-4 min-w-0 space-y-3 border-t border-[var(--line)] pt-4 text-sm [overflow-wrap:anywhere]"
      aria-label={tr("confirmAutomaticMerging")}
    >
      {error && (
        <p role="alert" className="text-[var(--warn)]">
          {error}
        </p>
      )}
      {config.error ? (
        <p role="alert">
          {config.error}{" "}
          <button className="j-btn j-btn-sm max-[821px]:min-h-11" onClick={reload}>
            {tr("retry")}
          </button>
        </p>
      ) : saved ? (
        <div className="space-y-2">
          <b>
            {tr("automaticMergingConfirmed")} {saved.held ? tr("onHold") : tr("queueAutomatically")}
          </b>
          <p className="j-muted text-xs">{tr("requiredTest")}</p>
          <code className="block rounded-lg bg-[var(--bg2)] p-3 text-xs">{JSON.stringify(saved.command)}</code>
        </div>
      ) : saved === null ? (
        <form className="space-y-3" onSubmit={confirm}>
          <b>{tr("confirmAutomaticMerging")}</b>
          <p className="j-muted text-xs leading-5">{tr("setTheRequiredTestOnTheWorker")}</p>
          <textarea
            required
            disabled={disabled}
            aria-label={tr("requiredTestCommand")}
            className="j-input min-h-20 py-2 font-mono"
            placeholder={"python3\ntest_health.py"}
            value={command}
            onChange={(e) => setCommand(e.target.value)}
          />
          <label className="flex items-center gap-2 max-[821px]:min-h-11">
            <input type="checkbox" disabled={disabled} checked={held} onChange={(e) => setHeld(e.target.checked)} />
            {tr("holdTestingAndMergingUntilAnAdministrator")}
          </label>
          <button className="j-btn j-btn-sm max-[821px]:min-h-11" disabled={disabled || !command.trim()}>
            {tr("lockCommandAndConfirm")}
          </button>
        </form>
      ) : (
        <p role="status">{tr("loadingMergeSettings")}</p>
      )}
    </section>
  );
}
