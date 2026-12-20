// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";
import { teamName, type PathApproval } from "./pathApprovals";

export default function ApprovalList({ items }: { items: PathApproval[] }) {
  const { tr, term } = useLanguage();
  return (
    <ul className="space-y-2 [overflow-wrap:anywhere]">
      {items.map((r) => (
        <li key={`${r.platform}:${r.pattern}:${r.username}`}>
          <span className={r.approved ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
            {r.approved ? term("approved") : tr("awaitingSignature")}
          </span>{" "}
          @{r.username} ·{" "}
          <code>
            <bdi>{r.pattern}</bdi>
          </code>
          <div className="text-xs text-[var(--muted)]">
            <span>{r.platform ? tr("platformRule") : ".jewel/owners"}</span>
            {teamName(r.username) && (
              <>
                {" · "}
                <span>{tr("teamOneSigner")}</span>
              </>
            )}
          </div>
          {r.signed_by && <p className="text-[var(--ok)]">{tr("teamSignedBy", r.signed_by)}</p>}
        </li>
      ))}
    </ul>
  );
}
