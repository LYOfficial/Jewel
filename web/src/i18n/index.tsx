// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { createContext, useContext, useLayoutEffect, useMemo, useState, type ReactNode } from "react";
import simplified from "./zh-CN.json";
import traditional from "./zh-TW.json";
import english from "./en.json";

const catalogs = { "zh-CN": simplified, "zh-TW": traditional, en: english } satisfies Record<string, typeof simplified>;
type Locale = keyof typeof catalogs;
export type Message = Exclude<keyof typeof simplified, "terms" | "errors">;
export type Translator = {
  tr: (id: Message, ...values: (string | number | null | undefined)[]) => string;
  term: (code?: string | null) => string;
};
type Language = Translator & {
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

function translateDiagnostic(locale: Locale, code: string) {
  const { errors } = catalogs[locale];
  return Object.hasOwn(errors, code) ? errors[code as keyof typeof errors] : code;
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
    const messages = catalogs[locale];
    const dates = new Intl.DateTimeFormat(locale, {
      month: "numeric",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
    return {
      locale,
      diagnostic: (code) => translateDiagnostic(locale, code),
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
        return messages[id].replace(/\{(\d+)\}/g, (_, i) => String(values[Number(i)] ?? "—"));
      },
      term(code) {
        if (!code || typeof code !== "string") return "—";
        // Only translate known codes. Leave resource names, user text and logs intact.
        const [key, ...rest] = /^(repository|organization|personal):/.test(code) ? code.split(":") : [code];
        const normalized = key.toLowerCase();
        if (!Object.hasOwn(messages.terms, normalized)) return code;
        const label = messages.terms[normalized as keyof typeof messages.terms];
        return rest.length ? `${label} · ${rest.join(":")}` : label;
      },
      time(input) {
        if (!input) return "—";
        const date = parseDate(input);
        return Number.isNaN(date.getTime()) ? input : dates.format(date);
      },
    };
  }, [locale]);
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
  constructor(
    readonly code: unknown,
    readonly status: number,
    readonly details?: unknown,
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
