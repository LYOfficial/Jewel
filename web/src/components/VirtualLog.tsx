// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, type ReactNode, type RefObject } from "react";
import { measureElement, useVirtualizer } from "@tanstack/react-virtual";
import { useLanguage } from "../i18n";

export function VirtualLog<T extends { sequence: number }>({
  ref,
  rows,
  height,
  follow,
  onBrowse,
  jump,
  render,
}: {
  ref?: RefObject<HTMLDivElement | null>;
  rows: T[];
  height: string;
  follow?: boolean;
  onBrowse?: () => void;
  jump?: { index: number };
  render: (row: T) => ReactNode;
}) {
  const { tr, locale } = useLanguage();
  const internal = useRef<HTMLDivElement>(null);
  const view = ref ?? internal;
  const list = useVirtualizer({
    count: rows.length,
    getScrollElement: () => view.current,
    estimateSize: () => 24,
    // A hidden phone tab reports zero for every row. Never collapse the entire
    // virtual range while ResizeObserver is still processing the tab change.
    measureElement: (node, entry, instance) => Math.max(24, measureElement(node, entry, instance)),
    overscan: 8,
    paddingStart: 12,
    paddingEnd: 12,
  });
  const width = list.scrollRect?.width;
  useLayoutEffect(() => {
    if (width) list.measure();
  }, [width, locale, list]);
  useLayoutEffect(() => {
    if (width && follow && rows.length) list.scrollToEnd();
  }, [list, width, follow, rows.length, locale]);
  const target = jump?.index;
  useLayoutEffect(() => {
    if (!follow && target !== undefined) list.scrollToIndex(target, { align: "start" });
  }, [target, list, follow]);
  const browse = () => {
    const el = view.current;
    if (follow && el && el.scrollHeight > el.clientHeight) onBrowse?.();
  };
  return (
    <div
      role="region"
      aria-label={tr("logs")}
      tabIndex={0}
      ref={view}
      onWheel={(event) => event.deltaY < 0 && browse()}
      onTouchMove={browse}
      onKeyDown={(event) => ["Home", "ArrowUp", "PageUp"].includes(event.key) && browse()}
      className={`j-scrollbar overflow-auto bg-[var(--term)] font-mono text-xs leading-6 text-[var(--term-text)] [overflow-anchor:none] ${height}`}
    >
      <div className="relative" style={{ height: list.getTotalSize() }}>
        {list.getVirtualItems().map(({ index, start }) => (
          <div
            key={rows[index].sequence}
            ref={list.measureElement}
            data-index={index}
            data-sequence={rows[index].sequence}
            className={`absolute inset-x-0 top-0 whitespace-pre-wrap px-4 [overflow-wrap:anywhere] ${!follow && jump?.index === index ? "bg-blue-500/25" : ""}`}
            style={{ transform: `translateY(${start}px)` }}
          >
            {render(rows[index])}
          </div>
        ))}
      </div>
    </div>
  );
}
