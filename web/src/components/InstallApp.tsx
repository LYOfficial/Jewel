// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";

type Installation = Event & { prompt: () => Promise<unknown> };

// The prompt can arrive on the login page, well before Settings mounts.
export function useInstallApp() {
  const [offer, setOffer] = useState<Installation>();
  const [installed, setInstalled] = useState(false);
  const [secure, setSecure] = useState(true);
  useEffect(() => {
    if (!window.isSecureContext) {
      setSecure(false);
      return;
    }
    const standalone = matchMedia("(display-mode: standalone)");
    const completed = () => {
      setInstalled(true);
      setOffer(undefined);
    };
    const available = (event: Event) => {
      event.preventDefault();
      setOffer(event as Installation);
    };
    if (standalone.matches || ("standalone" in navigator && navigator.standalone)) completed();
    window.addEventListener("beforeinstallprompt", available);
    window.addEventListener("appinstalled", completed);
    if ("serviceWorker" in navigator) {
      void navigator.serviceWorker.register("/sw.js", { updateViaCache: "none" }).catch(() => {
        // A browser can disable service workers while still allowing home screen shortcuts.
      });
    }
    return () => {
      window.removeEventListener("beforeinstallprompt", available);
      window.removeEventListener("appinstalled", completed);
    };
  }, []);
  const install = async () => {
    if (!offer) return;
    setOffer(undefined);
    // Native prompts are single-use. Only appinstalled confirms installation.
    await offer.prompt().catch(() => {});
  };
  return { secure, installed, available: !!offer, install };
}

export function InstallApp({ secure, installed, available, install }: ReturnType<typeof useInstallApp>) {
  const { tr } = useLanguage();
  return (
    <section className="j-card p-[18px]" aria-labelledby="install-jewel">
      <div className="flex flex-wrap items-center gap-3 rounded-xl border border-dashed border-[var(--line)] p-3.5">
        <img src="/logo.svg" alt="" width={36} height={36} />
        <div className="min-w-36 flex-1">
          <h2 className="text-sm font-semibold" id="install-jewel">
            {tr("installJewel")}
          </h2>
          <p className="j-muted mt-1 text-xs leading-5">
            {tr(!secure ? "appSecure" : installed || available ? "appReady" : "appMenu")}
          </p>
        </div>
        {installed ? (
          <span className="j-chip j-chip-ok">
            <Icon name="check" size={14} />
            {tr("appInstalled")}
          </span>
        ) : (
          available && (
            <button className="j-btn max-[820px]:min-h-11" onClick={install}>
              {tr("installApp")}
            </button>
          )
        )}
      </div>
    </section>
  );
}
