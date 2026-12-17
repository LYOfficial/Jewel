// SPDX-License-Identifier: GPL-3.0-or-later
import type { ReactNode } from "react";
import { useLanguage } from "../i18n";
import { Icon, type IconName } from "./Icon";
import type { ReplayState } from "./replay";

export function shortId(value: string) {
  return value ? value.slice(0, 8) : "—";
}
export function statusKind(value: string) {
  if (
    [
      "Succeeded",
      "succeeded",
      "Completed",
      "healthy",
      "online",
      "ready",
      "Merged",
      "Approved",
      "merged",
      "approved",
      "approve",
    ].includes(value)
  )
    return "ok";
  if (["NeedsHuman", "Paused", "Review", "pending", "degraded", "awaiting_approval"].includes(value)) return "warn";
  if (
    [
      "Failed",
      "failed",
      "VerifyFailed",
      "DeployFailed",
      "RolledBack",
      "Cancelled",
      "cancelled",
      "offline",
      "rejected",
      "request_changes",
      "rolled_back",
      "rollback_failed",
      "MergeConflict",
    ].includes(value)
  )
    return "bad";
  return "run";
}

export function Chip({ value, pulse = false }: { value: string; pulse?: boolean }) {
  const { term } = useLanguage();
  const kind = statusKind(value);
  return (
    <span className={`j-chip j-chip-${kind}`}>
      {pulse && <i className="j-pulse h-1.5 w-1.5 rounded-full bg-current" />} {term(value)}
    </span>
  );
}

export function IconBox({ children, kind = "run" }: { children: ReactNode; kind?: string }) {
  return (
    <span
      className={`flex h-[34px] w-[34px] flex-none items-center justify-center rounded-[10px] ${kind === "ok" ? "bg-[var(--ok-soft)] text-[var(--ok)]" : kind === "warn" ? "bg-[var(--warn-soft)] text-[var(--warn)]" : kind === "bad" ? "bg-[var(--bad-soft)] text-[var(--bad)]" : "bg-[var(--brand-soft)] text-[var(--brand)]"}`}
    >
      {children}
    </span>
  );
}

export function Empty({ title, detail, action }: { title: string; detail?: string; action?: ReactNode }) {
  return (
    <div className="px-5 py-11 text-center text-[var(--muted)]">
      <strong className="mb-1 block text-[var(--text)]">{title}</strong>
      {detail && <span>{detail}</span>}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

export function Field({ label, children, full = false }: { label: string; children: ReactNode; full?: boolean }) {
  return (
    <label
      className={`${full ? "col-span-full max-[620px]:col-span-1" : ""} flex flex-col gap-1.5 text-xs font-semibold text-[var(--muted)]`}
    >
      {label}
      {children}
    </label>
  );
}

export function PageHead({ title, description, action }: { title: string; description?: string; action?: ReactNode }) {
  return (
    <div className="mb-[18px] flex flex-wrap items-end justify-between gap-4">
      <div>
        <h1 className="text-[25px] font-bold tracking-tight max-[820px]:text-[23px]">{title}</h1>
        {description && <p className="mt-0.5 text-sm text-[var(--muted)]">{description}</p>}
      </div>
      {action}
    </div>
  );
}

export function CardHead({
  icon,
  title,
  link,
  href,
}: {
  icon?: IconName;
  title: string;
  link?: string;
  href?: string;
}) {
  return (
    <div className="j-card-head">
      <h2 className="flex items-center gap-2 text-sm font-semibold">
        {icon && <Icon name={icon} size={17} />}
        {title}
      </h2>
      {link && !href && <span className="text-xs text-[var(--muted)]">{link}</span>}
      {link && href && (
        <a href={href} className="text-xs font-semibold text-[var(--brand)]">
          {link}
        </a>
      )}
    </div>
  );
}

export function StreamNotice({ state }: { state?: ReplayState }) {
  const { tr } = useLanguage();
  if (!state || state === "live") return null;
  return (
    <p role="status" className="mt-3 text-sm text-[var(--warn)]">
      {tr(state === "retrying" ? "streamRetrying" : "streamStopped")}
    </p>
  );
}
