// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { Component, type ReactNode, Suspense } from "react";
import { useLanguage } from "../i18n";
import { Empty } from "./RunShared";

// An already-open tab may request a retired chunk after a server upgrade.
// Keep navigation usable and let the user decide when to reload the page.
export class PageBoundary extends Component<{ children: ReactNode; inline?: boolean }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    if (this.state.failed) return <PageFailure />;
    return <Suspense fallback={this.props.inline ? null : <PageSkeleton />}>{this.props.children}</Suspense>;
  }
}

function PageFailure() {
  const { tr } = useLanguage();
  return (
    <div role="alert" className="j-card">
      <Empty
        title={tr("pageLoadFailed")}
        action={
          <button type="button" className="j-btn" onClick={() => window.location.reload()}>
            {tr("refresh")}
          </button>
        }
      />
    </div>
  );
}

export function PageSkeleton() {
  return (
    <div aria-busy="true" className="space-y-4 motion-safe:animate-pulse">
      <div className="h-8 w-36 rounded-lg bg-[var(--line)]" />
      <div className="h-4 w-1/2 rounded bg-[var(--line)]" />
      <div className="grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2">
        {[0, 1, 2, 3].map((i) => (
          <div key={i} className="j-card h-24" />
        ))}
      </div>
      <div className="grid grid-cols-2 gap-4 max-[820px]:grid-cols-1">
        {[0, 1].map((i) => (
          <div key={i} className="j-card space-y-6 p-5">
            {[1, 2, 3, 4].map((j) => (
              <div className="h-4 rounded bg-[var(--bg2)] last:w-2/3" key={j} />
            ))}
          </div>
        ))}
      </div>
    </div>
  );
}
