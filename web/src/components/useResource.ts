// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { ApiError, asError, MessageError, useErrorText } from "../i18n";
import type { Api } from "./JewelApp";

export type Resource<T> = { value?: T; error?: string; status?: number };
export function useResource<T>(
  api: Api,
  url: string | undefined,
  revision?: string | number,
  timeoutMs?: number,
  validate?: (value: T) => boolean | Promise<boolean>,
): Resource<T> {
  const errorText = useErrorText();
  const [snapshot, setSnapshot] = useState<{ key: string; value?: T; error?: Error }>({ key: "" });
  const key = JSON.stringify([url, revision]);
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    const signal = timeoutMs ? AbortSignal.any([controller.signal, AbortSignal.timeout(timeoutMs)]) : controller.signal;
    void api<T>(url, { signal }, 200)
      .then(async (value) => {
        if (validate && !(await validate(value))) throw new MessageError("couldNotLoadDataTryAgain");
        signal.throwIfAborted();
        setSnapshot({ key, value });
      })
      .catch((reason) => {
        if (!controller.signal.aborted) setSnapshot({ key, error: asError(reason) });
      });
    return () => controller.abort();
  }, [api, key, url, timeoutMs, validate]);
  if (snapshot.key !== key) return {};
  return snapshot.error
    ? {
        error: errorText(snapshot.error),
        status: snapshot.error instanceof ApiError ? snapshot.error.status : undefined,
      }
    : { value: snapshot.value };
}
