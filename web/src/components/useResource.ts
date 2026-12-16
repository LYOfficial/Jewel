// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { ApiError, asError, useErrorText } from "../i18n";
import type { Api } from "./JewelApp";

export type Resource<T> = { value?: T; error?: string; status?: number };
export function useResource<T>(api: Api, url: string | undefined, revision?: string | number): Resource<T> {
  const errorText = useErrorText();
  const [snapshot, setSnapshot] = useState<{ key: string; value?: T; error?: Error }>({ key: "" });
  const key = JSON.stringify([url, revision]);
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    const { signal } = controller;
    void api<T>(url, { signal })
      .then((value) => {
        if (!signal.aborted) setSnapshot({ key, value });
      })
      .catch((reason) => {
        if (!signal.aborted) setSnapshot({ key, error: asError(reason) });
      });
    return () => controller.abort();
  }, [api, key, url]);
  if (snapshot.key !== key) return {};
  return snapshot.error
    ? {
        error: errorText(snapshot.error),
        status: snapshot.error instanceof ApiError ? snapshot.error.status : undefined,
      }
    : { value: snapshot.value };
}
