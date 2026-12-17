// SPDX-License-Identifier: GPL-3.0-or-later
import { useState } from "react";
import { ApiError, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { useResource } from "./useResource";

const fields = [
  ["input_cents_per_million", "gatewayInput"],
  ["output_cents_per_million", "gatewayOutput"],
  ["run_max_cents", "gatewayCap"],
] as const;
type Rates = Record<(typeof fields)[number][0], number>;
type Policy = { revision: string; rates: Rates | null };
type Props = { api: Api; url: string };
const valid = (n: number) => Number.isInteger(n) && n >= 0 && n <= 10_000_000;
function validPolicy(value?: Policy): value is Policy {
  return (
    !!value &&
    /^(0|[A-F0-9]{32})$/.test(value.revision) &&
    (value.rates === null ||
      (!!value.rates &&
        fields.every(([name]) => valid(value.rates![name])) &&
        value.rates.input_cents_per_million + value.rates.output_cents_per_million > 0))
  );
}

export default function GatewayBudget({ api, url }: Props) {
  const { tr } = useLanguage();
  const [open, setOpen] = useState(false);
  const [version, refresh] = useState(0);
  const { value, error, status } = useResource<Policy>(api, open ? url : undefined, version, 12000);
  const reload = () => refresh((v) => v + 1);
  return (
    <details
      className="rounded-lg border border-[var(--line2)] px-3 py-2 leading-5"
      onToggle={(e) => {
        setOpen(e.currentTarget.open);
        if (!e.currentTarget.open) reload();
      }}
    >
      <summary className="cursor-pointer py-1 font-semibold">{tr("gatewayBudget")}</summary>
      {open &&
        (validPolicy(value) ? (
          <PolicyForm key={value.revision} api={api} url={url} initial={value} reload={reload} />
        ) : error || value ? (
          <div role="alert">
            {tr(status === 403 ? "superAdministratorAccessRequired" : "couldNotLoadDataTryAgain")}{" "}
            <button className="j-btn j-btn-sm" onClick={reload}>
              {tr("refresh")}
            </button>
          </div>
        ) : (
          <p role="status">{tr("loadingDetails")}</p>
        ))}
    </details>
  );
}

function PolicyForm({ api, url, initial, reload }: Props & { initial: Policy; reload: () => void }) {
  const { tr } = useLanguage();
  const [policy, setPolicy] = useState(initial);
  const [enabled, setEnabled] = useState(!!initial.rates);
  const [draft, setDraft] = useState(() => fields.map(([key]) => String(initial.rates?.[key] ?? "")));
  const [state, setState] = useState<"idle" | "busy" | "saved" | "uncertain" | "denied">("idle");
  const [input, output, cap] = draft.map(Number);
  const rates = enabled
    ? { input_cents_per_million: input, output_cents_per_million: output, run_max_cents: cap }
    : null;
  const invalid = enabled && (!draft.every((v) => /^\d+$/.test(v) && valid(Number(v))) || input + output === 0);
  const changed = enabled !== !!policy.rates || fields.some(([key]) => rates?.[key] !== policy.rates?.[key]);
  const locked = state === "busy" || state === "uncertain";
  async function save() {
    if (locked || invalid || !changed) return;
    setState("busy");
    try {
      const next = await api<Policy>(url, {
        method: "PUT",
        body: JSON.stringify({ expected_revision: policy.revision, enabled, rates }),
        signal: AbortSignal.timeout(12000),
      });
      if (
        !validPolicy(next) ||
        next.revision === "0" ||
        next.revision === policy.revision ||
        fields.some(([key]) => next.rates?.[key] !== rates?.[key])
      ) {
        setState("uncertain");
        return;
      }
      setPolicy(next);
      setState("saved");
    } catch (error) {
      setState(error instanceof ApiError && [401, 403].includes(error.status) ? "denied" : "uncertain");
    }
  }
  if (state === "denied") return <p role="alert">{tr("superAdministratorAccessRequired")}</p>;
  return (
    <form
      aria-label={tr("gatewayBudget")}
      className="mt-2 space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <fieldset disabled={locked} className="min-w-0 space-y-2" onChange={() => setState("idle")}>
        <label className="flex items-center gap-2 font-medium">
          <input type="checkbox" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} />
          {tr("gatewayEnable")}
        </label>
        {enabled &&
          fields.map(([key, label], i) => (
            <label key={key} className="block">
              {tr(label)}
              <input
                className="j-input mt-1 w-full tabular-nums"
                type="number"
                min={0}
                max={10000000}
                required
                inputMode="numeric"
                value={draft[i]}
                onChange={(e) => setDraft(draft.map((v, j) => (j === i ? e.target.value : v)))}
              />
            </label>
          ))}
      </fieldset>
      <p className="text-[var(--muted)]">{tr("gatewayHint")}</p>
      {enabled && input === 0 && output === 0 && draft[0] && draft[1] && (
        <p role="alert">{tr("gatewayPriceRequired")}</p>
      )}
      {state === "uncertain" && (
        <p className="text-[var(--warn)]" role="alert">
          {tr("gatewayRefresh")}
        </p>
      )}
      {state === "saved" && (
        <p className="text-[var(--ok)]" role="status">
          {tr("gatewaySaved")}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <button className="j-btn j-btn-sm j-btn-primary" disabled={locked || !changed || invalid}>
          {!enabled && policy.rates ? tr("confirmAction", tr("disable")) : tr("saveChanges")}
        </button>
        <button className="j-btn j-btn-sm" type="button" disabled={state === "busy"} onClick={reload}>
          {tr("refresh")}
        </button>
      </div>
    </form>
  );
}
