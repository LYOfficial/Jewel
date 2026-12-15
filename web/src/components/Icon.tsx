// SPDX-License-Identifier: GPL-3.0-or-later
import type { ReactNode } from "react";

export type IconName =
  | "alert"
  | "bell"
  | "book"
  | "branch"
  | "bot"
  | "check"
  | "chip"
  | "cloud"
  | "cpu"
  | "dollar"
  | "eye"
  | "file"
  | "folder"
  | "gear"
  | "git"
  | "hand"
  | "home"
  | "key"
  | "lock"
  | "moon"
  | "more"
  | "pause"
  | "play"
  | "plus"
  | "pr"
  | "rotate"
  | "resume"
  | "search"
  | "send"
  | "server"
  | "shield"
  | "sparkle"
  | "sun"
  | "terminal"
  | "users"
  | "x"
  | "clock"
  | "chevron";

// 统一使用原型中的线性图标，保证导航、卡片和按钮的视觉语义一致。
const iconPaths: Record<IconName, ReactNode> = {
  home: <><path d="M3 11l9-8 9 8" /><path d="M5 10v10h14V10" /></>,
  book: <><path d="M4 4h12a3 3 0 013 3v13H7a3 3 0 01-3-3z" /><path d="M4 17a3 3 0 013-3h12" /></>,
  play: <><circle cx="12" cy="12" r="9" /><path d="M10 8.5l6 3.5-6 3.5z" /></>,
  server: <><rect x="3" y="4" width="18" height="6" rx="2" /><rect x="3" y="14" width="18" height="6" rx="2" /><path d="M7 7h.01M7 17h.01" /></>,
  cpu: <><rect x="7" y="7" width="10" height="10" rx="2" /><path d="M9 3v4M15 3v4M9 17v4M15 17v4M3 9h4M3 15h4M17 9h4M17 15h4" /></>,
  cloud: <><path d="M7 18a4.5 4.5 0 01-.5-9A6 6 0 0118 8.5 4 4 0 0117.5 18H15" /><path d="M12 12v8M9 15l3-3 3 3" /></>,
  shield: <><path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z" /><path d="M9 12l2 2 4-4" /></>,
  search: <><circle cx="11" cy="11" r="7" /><path d="M20 20l-3.5-3.5" /></>,
  plus: <path d="M12 5v14M5 12h14" />,
  bell: <><path d="M6 16v-5a6 6 0 1112 0v5l2 2H4z" /><path d="M10 21h4" /></>,
  check: <path d="M5 12.5l4.5 4.5L19 7" />,
  x: <path d="M6 6l12 12M18 6L6 18" />,
  alert: <><path d="M12 4l9 16H3z" /><path d="M12 10v4M12 17h.01" /></>,
  pause: <path d="M8 5v14M16 5v14" />,
  hand: <path d="M8 12V6.5a1.5 1.5 0 013 0V11M11 11V4.5a1.5 1.5 0 013 0V11M14 11V6.5a1.5 1.5 0 013 0V14c0 4-2 7-6 7-3 0-4.5-1.5-6-4l-2-3a1.5 1.5 0 012.5-1.5L8 14" />,
  file: <><path d="M6 3h8l5 5v13H6z" /><path d="M14 3v5h5" /></>,
  folder: <path d="M3 6h6l2 2h10v11H3z" />,
  terminal: <><rect x="3" y="4" width="18" height="16" rx="3" /><path d="M7 10l3 2-3 2M12 15h5" /></>,
  pr: <><circle cx="6" cy="6" r="2.5" /><circle cx="6" cy="18" r="2.5" /><circle cx="18" cy="18" r="2.5" /><path d="M6 8.5v7M18 15.5V10a3 3 0 00-3-3h-3M13.5 4.5L11 7l2.5 2.5" /></>,
  branch: <><circle cx="6" cy="5" r="2.5" /><circle cx="6" cy="19" r="2.5" /><circle cx="18" cy="9" r="2.5" /><path d="M6 7.5v9M18 11.5c0 4-6 3-12 5" /></>,
  bot: <><rect x="4" y="8" width="16" height="11" rx="3" /><path d="M12 8V4M9 13.5h.01M15 13.5h.01M9 17h6" /></>,
  chip: <><path d="M4 7h16M4 12h16M4 17h10" /></>,
  sun: <><circle cx="12" cy="12" r="4" /><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" /></>,
  moon: <path d="M20 14.5A8 8 0 019.5 4 8 8 0 1020 14.5z" />,
  chevron: <path d="M9 6l6 6-6 6" />,
  clock: <><circle cx="12" cy="12" r="9" /><path d="M12 7v5l3 2" /></>,
  dollar: <><path d="M12 3v18" /><path d="M16 7.5c0-1.7-1.8-3-4-3s-4 1.3-4 3 1.8 2.5 4 3 4 1.3 4 3-1.8 3-4 3-4-1.3-4-3" /></>,
  users: <><circle cx="9" cy="8" r="3.5" /><path d="M2.5 20c.5-3.5 3-5.5 6.5-5.5s6 2 6.5 5.5" /><path d="M16 5a3.5 3.5 0 010 7M18 14.5c2 .5 3.3 2.3 3.5 5" /></>,
  rotate: <><path d="M4 12a8 8 0 108-8H7" /><path d="M10 1L7 4l3 3" /></>,
  key: <><circle cx="8" cy="15" r="4" /><path d="M11 12l9-9M16 7l3 3" /></>,
  more: <path d="M5 12h.01M12 12h.01M19 12h.01" />,
  send: <path d="M4 12L20 4l-6 16-3-7z" />,
  lock: <><rect x="5" y="11" width="14" height="9" rx="2" /><path d="M8 11V8a4 4 0 018 0v3" /></>,
  eye: <><path d="M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z" /><circle cx="12" cy="12" r="3" /></>,
  sparkle: <path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8z" />,
  gear: <><circle cx="12" cy="12" r="3" /><path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M4.9 19.1L7 17M17 7l2.1-2.1" /></>,
  git: <><path d="M7 4v10a4 4 0 004 4h6" /><circle cx="7" cy="4" r="1.5" /><circle cx="18" cy="18" r="1.5" /></>,
  resume: <path d="M7 5l12 7-12 7z" />,
};

export function Icon({ name, size = 18, className = "" }: { name: IconName; size?: number; className?: string }) {
  return <svg aria-hidden="true" className={`inline-block shrink-0 ${className}`} width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">{iconPaths[name]}</svg>;
}
