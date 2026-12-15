// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import "./run-panels.css";

const tabs = ["live", "logs", "changes", "checkpointsTab"] as const;
export type RunTab = (typeof tabs)[number];
type Side = "timeline" | "info";
const defaults = { timeline: 272, info: 304 };
const key = "jewel_run_panels";
const min = 208;

function preferences() {
  try {
    const saved = JSON.parse(localStorage.getItem(key) || "null");
    const width = (side: Side): number =>
      Number.isInteger(saved?.[side]) && saved[side] >= min && saved[side] <= 420 ? saved[side] : defaults[side];
    return {
      timeline: width("timeline"),
      info: width("info"),
      hideTimeline: saved?.hideTimeline === true,
      hideInfo: saved?.hideInfo === true,
    };
  } catch {
    return { ...defaults, hideTimeline: false, hideInfo: false };
  }
}

function viewport() {
  return matchMedia("(width < 820px)").matches ? "phone" : matchMedia("(width < 1180px)").matches ? "tablet" : "wide";
}

export function RunPanels({
  ref: grid,
  side,
  onSide: setSide,
  timeline,
  info,
  tab,
  onTab,
  children,
}: {
  ref: RefObject<HTMLDivElement | null>;
  side?: Side;
  onSide: (value?: Side) => void;
  timeline: ReactNode;
  info: ReactNode;
  tab: RunTab;
  onTab: (tab: RunTab) => void;
  children: ReactNode;
}) {
  const { tr } = useLanguage();
  const [prefs, setPrefs] = useState(preferences);
  const [mode, setMode] = useState(viewport);
  const [space, setSpace] = useState(0);
  const drawer = useRef<HTMLDialogElement>(null);
  const drag = useRef<{ id: number; x: number; width: number } | null>(null);
  const phone = mode === "phone";
  const tablet = mode === "tablet";
  const left = phone ? side === "timeline" : !prefs.hideTimeline;
  const right = phone ? side === "info" : !tablet && !prefs.hideInfo;
  useEffect(() => {
    const observer = new ResizeObserver(([entry]) => {
      setSpace(Math.floor(entry.contentRect.width));
      setMode(viewport());
    });
    observer.observe(grid.current!);
    return () => observer.disconnect();
  }, [grid]);
  useEffect(() => {
    setSide(undefined);
  }, [mode, setSide]);
  useEffect(() => {
    if (tablet && side === "info") drawer.current?.showModal();
    else drawer.current?.close();
  }, [tablet, side]);
  useEffect(() => {
    const save = () => {
      try {
        localStorage.setItem(key, JSON.stringify(prefs));
      } catch {
        // Preferences still apply to the open view when storage is disabled.
      }
    };
    if (!drag.current) save();
    else {
      const timer = setTimeout(save, 100);
      return () => clearTimeout(timer);
    }
  }, [prefs]);

  // Keep at least 400px for the active view, even after restoring on a smaller display.
  const count = Number(left) + Number(right);
  const max = space && count ? Math.max(min, Math.min(420, Math.floor((space - 400) / count) - 16)) : 420;
  const width = (panel: Side) => Math.min(max, prefs[panel]);
  function separator(panel: Side) {
    const direction = panel === "timeline" ? 1 : -1;
    const title = tr("resizeRunPanel", tr(panel === "timeline" ? "taskTimeline" : "runDetails"));
    const resize = (value: number) =>
      setPrefs((p) => ({ ...p, [panel]: Math.round(Math.max(min, Math.min(max, value))) }));
    return (
      <div
        className="j-run-grip"
        role="separator"
        tabIndex={0}
        aria-orientation="vertical"
        aria-label={title}
        title={title}
        aria-controls={`run-${panel}`}
        aria-valuemin={min}
        aria-valuemax={max}
        aria-valuenow={width(panel)}
        onDoubleClick={() => resize(defaults[panel])}
        onKeyDown={(event) => {
          const positions: Record<string, number> = {
            ArrowLeft: width(panel) - direction * 16,
            ArrowRight: width(panel) + direction * 16,
            Home: min,
            End: max,
            Enter: defaults[panel],
          };
          if (!Object.hasOwn(positions, event.key)) return;
          event.preventDefault();
          resize(positions[event.key]);
        }}
        onPointerDown={(event) => {
          if (event.button !== 0 || !event.isPrimary) return;
          drag.current = { id: event.pointerId, x: event.clientX, width: width(panel) };
          event.currentTarget.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          const start = drag.current;
          if (start?.id === event.pointerId) resize(start.width + direction * (event.clientX - start.x));
        }}
        onLostPointerCapture={() => {
          drag.current = null;
          setPrefs((p) => ({ ...p }));
        }}
      />
    );
  }
  function toggle(panel: Side) {
    const isLeft = panel === "timeline";
    const open = isLeft ? left : right || (tablet && side === "info");
    const label = tr(isLeft ? "taskTimeline" : "runDetails");
    const title = tr(open ? "hideRunPanel" : "showRunPanel", label);
    const flag = isLeft ? "hideTimeline" : "hideInfo";
    return (
      <button
        className="j-run-toggle"
        aria-label={phone ? label : title}
        title={phone ? label : title}
        aria-expanded={open}
        aria-controls={`run-${panel}`}
        onClick={() => {
          if (phone || (tablet && !isLeft)) setSide(panel);
          else setPrefs((p) => ({ ...p, [flag]: !p[flag] }));
        }}
      >
        {phone ? (
          tr(isLeft ? "shortTimeline" : "details")
        ) : (
          <svg
            width="18"
            height="18"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.7"
            aria-hidden="true"
          >
            <rect x="2.5" y="4" width="19" height="16" rx="3" />
            <path d={isLeft ? "M9 4v16" : "M15 4v16"} />
            {open && (
              <rect x={isLeft ? 5 : 17} y="6.5" width="2" height="11" rx="1" fill="currentColor" stroke="none" />
            )}
          </svg>
        )}
      </button>
    );
  }
  return (
    <div
      ref={grid}
      className="j-run-panels mb-4"
      style={{
        gridTemplateColumns: phone
          ? undefined
          : `${left ? `${width("timeline")}px 16px` : ""} minmax(0,1fr) ${right ? `16px ${width("info")}px` : ""}`,
      }}
    >
      <div id="run-timeline" hidden={!left}>
        {timeline}
      </div>
      {left && !phone && separator("timeline")}
      <div className="j-run-center j-card">
        <div className="j-run-tabs">
          {toggle("timeline")}
          {tabs.map((name) => (
            <button
              key={name}
              aria-label={tr(name)}
              aria-pressed={(!phone || !side) && tab === name}
              onClick={() => {
                setSide(undefined);
                onTab(name);
              }}
            >
              {tr(phone && name === "checkpointsTab" ? "checkpointLabel" : name)}
            </button>
          ))}
          {toggle("info")}
        </div>
        <div className="j-run-body" hidden={phone && !!side}>
          {children}
        </div>
      </div>
      {right && !phone && separator("info")}
      {tablet ? (
        <dialog
          id="run-info"
          className="j-run-drawer"
          aria-label={tr("runDetails")}
          ref={drawer}
          onClose={() => setSide(undefined)}
        >
          <button
            className="absolute right-2 top-1 grid size-11 place-items-center"
            aria-label={tr("close")}
            onClick={() => drawer.current?.close()}
          >
            <Icon name="x" />
          </button>
          {info}
        </dialog>
      ) : (
        <div id="run-info" hidden={!right}>
          {info}
        </div>
      )}
    </div>
  );
}
