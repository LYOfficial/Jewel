// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { createContext, useCallback, useContext, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import catalog from "./login.generated.json";
import { unpackGroup } from "./unpack";
import type reference from "./zh-CN.json";

const columns = { "zh-CN": 0, "zh-TW": 1, en: 2 };
type Locale = keyof typeof columns;
export type Message = Exclude<keyof typeof reference, "terms" | "errors">;
const login = unpackGroup(catalog, "messages");
const errors = unpackGroup(catalog, "errors");
type Workspace = typeof import("./workspace");
export type Translator = {
  tr: (id: Message, ...values: (string | number | null | undefined)[]) => string;
  term: (code?: string | null) => string;
};
type Language = Translator & {
  workspace: "pending" | "ready" | "failed";
  loadWorkspace: () => void;
  locale: Locale;
  change: (next: Locale) => void;
  time: (value?: string) => string;
  diagnostic: (code: string) => string;
};

function valid(value: string | null): value is Locale {
  return value === "zh-CN" || value === "zh-TW" || value === "en";
}

function current(): Locale {
  const value = document.documentElement.lang;
  return valid(value) ? value : "zh-CN";
}

export function parseDate(value: string) {
  return new Date(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(value) ? value.replace(" ", "T") + "Z" : value);
}

const Context = createContext<Language | null>(null);
export function useLanguage() {
  const language = useContext(Context);
  if (!language) throw new Error("Missing LanguageProvider");
  return language;
}

export function LanguageProvider({ children }: { children: ReactNode }) {
  // Match the exported HTML during hydration, then apply the saved preference before painting.
  const [locale, setLocale] = useState<Locale>("zh-CN");
  const [workspace, setWorkspace] = useState<Workspace | "failed">();
  const requested = useRef(false);
  // All three locales share this public module. A reload can fetch a new
  // build after an upgrade retires a chunk; never replay a login to retry it.
  const loadWorkspace = useCallback(() => {
    if (requested.current) return;
    requested.current = true;
    const timer = window.setTimeout(() => setWorkspace("failed"), 30000);
    void import("./workspace").then(
      (module) => {
        window.clearTimeout(timer);
        setWorkspace((previous) => previous ?? module);
      },
      () => {
        window.clearTimeout(timer);
        setWorkspace("failed");
      },
    );
  }, []);
  useLayoutEffect(() => {
    setLocale(current());
    const sync = (event: StorageEvent) => {
      if (event.key !== "jewel_locale") return;
      const next = valid(event.newValue) ? event.newValue : "zh-CN";
      document.documentElement.lang = next;
      setLocale(next);
    };
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }, []);

  const value = useMemo<Language>(() => {
    const ready = workspace && workspace !== "failed" ? workspace : undefined;
    const column = columns[locale];
    const dates = new Intl.DateTimeFormat(locale, {
      month: "numeric",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
    return {
      workspace: ready ? "ready" : workspace === "failed" ? "failed" : "pending",
      loadWorkspace,
      locale,
      diagnostic: (code) => (Object.hasOwn(errors, code) ? errors[code][column] : code),
      change(next) {
        if (!valid(next)) return;
        document.documentElement.lang = next;
        setLocale(next);
        try {
          localStorage.setItem("jewel_locale", next);
        } catch {
          /* Storage may be disabled. */
        }
      },
      tr(id, ...values) {
        const message = login[id] ?? ready?.messages[id];
        return (message ?? login.workspaceCatalogFailed)[column].replace(/\{(\d+)\}/g, (_, i) => String(values[Number(i)] ?? "—"));
      },
      term(code) {
        if (!code || typeof code !== "string") return "—";
        // Only translate known codes. Leave resource names, user text and logs intact.
        const [key, ...rest] = /^(repository|organization|personal):/.test(code) ? code.split(":") : [code];
        const normalized = key.toLowerCase();
        if (!ready || !Object.hasOwn(ready.terms, normalized)) return code;
        const label = ready.terms[normalized][column];
        return rest.length ? `${label} · ${rest.join(":")}` : label;
      },
      time(input) {
        if (!input) return "—";
        const date = parseDate(input);
        return Number.isNaN(date.getTime()) ? input : dates.format(date);
      },
    };
  }, [locale, workspace, loadWorkspace]);
  return <Context.Provider value={value}>{children}</Context.Provider>;
}

export function LanguagePicker() {
  const { locale, change, tr } = useLanguage();
  return (
    <select
      className="h-9 cursor-pointer rounded-[10px] border border-[var(--line)] bg-[var(--card)] px-2 text-xs font-medium text-[var(--text)] focus-visible:outline-2 focus-visible:outline-[var(--brand)]"
      aria-label={tr("language")}
      value={locale}
      onChange={(e) => {
        if (valid(e.target.value)) change(e.target.value);
      }}
    >
      <option lang="zh-CN" value="zh-CN">
        简体中文
      </option>
      <option lang="zh-TW" value="zh-TW">
        繁體中文
      </option>
      <option lang="en" value="en">
        English
      </option>
    </select>
  );
}

export class ApiError extends Error {
  static fromResponse(status: number, body: unknown) {
    if (!body || typeof body !== "object" || !("error" in body) || typeof body.error !== "string" || !body.error)
      return new ApiError(undefined, status);
    const snapshot = status === 409 ? body : undefined;
    // A cached UI may talk to an older server during a rollback.
    if (!("code" in body)) return new ApiError(body.error, status, snapshot);
    if (
      typeof body.code !== "string" ||
      !/^[a-z][a-z0-9_]{0,95}$/.test(body.code) ||
      !("message" in body) ||
      typeof body.message !== "string" ||
      !body.message ||
      !("details" in body) ||
      !body.details ||
      typeof body.details !== "object" ||
      !("http_status" in body.details) ||
      body.details.http_status !== status
    )
      return new ApiError(undefined, status);
    return new ApiError(body.error, status, snapshot, body.code);
  }

  constructor(
    // Legacy diagnostic and authorized conflict body are used by existing editors.
    readonly code: unknown,
    readonly status: number,
    readonly details?: unknown,
    readonly identifier?: string,
  ) {
    super(typeof code === "string" ? code : `HTTP ${status}`);
  }
}

export class MessageError extends Error {
  constructor(readonly key: Message) {
    super(key);
  }
}

export function asError(reason: unknown, fallback: Message = "operationFailed"): Error {
  return reason instanceof Error ? reason : new MessageError(fallback);
}

// Keep the original error or a typed message until render. In particular,
// requests can finish after the user has selected a different language.
export function useErrorText() {
  const { tr, diagnostic } = useLanguage();
  return (failure: Error | Message | null | "" | undefined) => {
    if (!failure) return "";
    if (failure instanceof MessageError) return tr(failure.key);
    if (failure instanceof ApiError && failure.identifier && !Object.hasOwn(errors, failure.message)) {
      return diagnostic(Object.hasOwn(errors, failure.identifier) ? failure.identifier : "request_failed");
    }
    return failure instanceof Error ? diagnostic(failure.message) : tr(failure);
  };
}

export function useFeedback() {
  const render = useErrorText();
  const [failure, setFailure] = useState<Error | Message | null | "">(null);
  return [render(failure), setFailure] as const;
}

export type Notice = (tr: Translator["tr"]) => string;
export function useNotice() {
  const { tr } = useLanguage();
  const [notice, setNotice] = useState<Notice | null>(null);
  return [notice?.(tr), (next: Notice | "") => setNotice(() => next || null)] as const;
}
