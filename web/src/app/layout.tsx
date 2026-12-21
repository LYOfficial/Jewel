// SPDX-License-Identifier: GPL-3.0-or-later
import type { Metadata, Viewport } from "next";
import { BOOTSTRAP_TIMEOUT_MS } from "../bootstrap";
import "./globals.css";

export const metadata: Metadata = {
  title: "Jewel",
  description: "集智能体编辑、审校、合并与部署于一体的代码托管平台",
  manifest: "/manifest.webmanifest",
  icons: { icon: "/logo.svg", apple: "/assets/jewel-180.png" },
  appleWebApp: { capable: true, title: "Jewel" },
};
export const viewport: Viewport = { themeColor: "#2f6bff" };

export default function RootLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  return (
    <html lang="zh-CN" suppressHydrationWarning>
      <head>
        <script
          dangerouslySetInnerHTML={{
            __html: `
          (() => {
            try {
              const html = document.documentElement;
              const locale = localStorage.getItem('jewel_locale');
              if (locale === 'zh-TW' || locale === 'en') html.lang = locale;
              if (localStorage.jewel_theme === 'dark') html.dataset.theme = 'dark';
              const token = localStorage.getItem('jewel_token');
              if (!token || location.pathname !== '/') return;
              const signal = AbortSignal.timeout(${BOOTSTRAP_TIMEOUT_MS});
              const pending = fetch('/api/v1/bootstrap', {
                headers: {authorization: 'Bearer ' + token}, signal
              }).catch(() => null);
              window.jewelBootstrap = current => current === token ? {pending, signal} : null;
            } catch {}
          })();`,
          }}
        />
      </head>
      <body>{children}</body>
    </html>
  );
}
