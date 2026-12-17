// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";
import { PageHead } from "./RunShared";

export default function UtilityPage({ path, onToken }: { path: "/setup" | "/states"; onToken: () => void }) {
  const { tr } = useLanguage();
  if (path === "/setup")
    return (
      <div className="j-card mx-auto mt-12 max-w-[720px] p-6">
        <h1 className="text-2xl font-bold">{tr("initialSetup")}</h1>
        <p className="mt-1 text-sm text-[var(--muted)]">{tr("createAnAdministratorAndConfirmTheMaster")}</p>
        <div className="mt-6 grid grid-cols-3 gap-3 max-[820px]:grid-cols-1">
          {[
            ["1", tr("createAdministrator"), tr("setUpALocalAccount")],
            ["2", tr("protectTheMasterKey"), tr("theMasterKeyStaysOnTheServer")],
            ["3", tr("connectToApi"), tr("openTheDashboardWithAToken")],
          ].map(([n, title, detail]) => (
            <div className="rounded-xl border p-4" style={{ borderColor: "var(--line)" }} key={n}>
              <b className="text-[var(--brand)]">{n}</b>
              <h2 className="mt-2 font-semibold">{title}</h2>
              <p className="mt-1 text-xs text-[var(--muted)]">{detail}</p>
            </div>
          ))}
        </div>
        <button className="j-btn j-btn-primary mt-6" onClick={onToken}>
          {tr("startSetup")}
        </button>
      </div>
    );
  return (
    <>
      <PageHead title={tr("statusComponents")} description={tr("previewEmptyLoadingForbiddenErrorOfflineAnd")} />
      <div className="grid grid-cols-3 gap-4 max-[820px]:grid-cols-1">
        {[
          [tr("empty"), tr("noData"), tr("yourFirstResourceWillAppearHere")],
          ["403", tr("accessDenied"), tr("askAnAdministratorForRepositoryOrServer")],
          [tr("offline"), tr("apiUnavailable"), tr("checkServiceStatusAndConnectivityThenRetry")],
        ].map(([label, title, detail]) => (
          <div className="j-card p-5" key={label}>
            <span className="j-chip j-chip-warn">{label}</span>
            <h2 className="mt-3 font-semibold">{title}</h2>
            <p className="mt-1 text-sm text-[var(--muted)]">{detail}</p>
          </div>
        ))}
      </div>
    </>
  );
}
