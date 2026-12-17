// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useLanguage } from "../i18n";
import type { DataState } from "./JewelApp";

function Address({ label, value }: { label: string; value: string }) {
  return (
    <label className="block text-xs font-semibold text-[var(--muted)]">
      {label}
      <input className="j-input mt-2 font-mono text-xs" readOnly value={value} onFocus={(e) => e.target.select()} />
    </label>
  );
}

export default function CloneModal({ data, path, onClose }: { data: DataState; path: string; onClose: () => void }) {
  const { tr } = useLanguage();
  const [owner, name] = decodeURIComponent(path.split("/")[2]).split("~");
  const repo = data.repositories.find((r) => r.owner === owner && r.name === name);
  if (!repo) return null;
  const slug = `${encodeURIComponent(owner)}/${encodeURIComponent(name)}.git`;
  const ssh = data.status?.git_ssh;
  const title = tr("cloneRepository");
  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
      <div
        role="dialog"
        aria-label={title}
        className="j-card max-h-[90dvh] w-full max-w-[520px] overflow-auto"
        onKeyDown={(e) => {
          if (e.key === "Escape") onClose();
        }}
      >
        <div
          className="flex items-center justify-between border-b px-6 py-[18px]"
          style={{ borderColor: "var(--line2)" }}
        >
          <h2 className="text-[17px] font-bold">{title}</h2>
          <button className="text-xl text-[var(--muted)]" onClick={onClose} aria-label={tr("close")} autoFocus>
            ×
          </button>
        </div>
        <div className="space-y-4 p-6">
          <p className="text-sm text-[var(--muted)]">
            {tr("defaultBranchLabel")} · <b className="break-all font-mono text-[var(--text)]">{repo.default_branch}</b>
            <span className="block">{tr(repo.can_push ? "afterTheFirstPushUpdateTheDefault" : "readOnly")}</span>
          </p>
          <Address label="Git Smart HTTP" value={`${location.origin}/git/${slug}`} />
          <p className="text-xs text-[var(--muted)]">
            {tr("gitTokenLogin")}{" "}
            {data.identity && (
              <a href="#/settings" onClick={onClose} className="text-[var(--brand)]">
                {tr("gitTokens")}
              </a>
            )}
          </p>
          {ssh && (
            <div className="space-y-2">
              <Address label="Git SSH" value={`ssh://git@${location.hostname}:${ssh.port}/${slug}`} />
              <p className="break-all text-xs text-[var(--muted)]">
                {tr("hostFingerprint")}
                {ssh.fingerprint}
              </p>
              <a href="#/settings" onClick={onClose} className="text-xs text-[var(--brand)]">
                {tr("manageSshPublicKeys")}
              </a>
            </div>
          )}
        </div>
        <div className="flex justify-end border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
          <button className="j-btn j-btn-primary" onClick={onClose}>
            {tr("done")}
          </button>
        </div>
      </div>
    </div>
  );
}
