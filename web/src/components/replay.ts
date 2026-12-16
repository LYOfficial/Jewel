// SPDX-License-Identifier: GPL-3.0-or-later
import { sessionToken } from "./session";

export type ReplayState = "live" | "retrying" | "stopped";

// Jewel uses authenticated fetch rather than EventSource so the token stays out of URLs.
export function subscribe<T extends { sequence: number }>(
  url: string,
  cursor: number,
  receive: (rows: T[]) => void,
  report?: (state: ReplayState) => void,
  isBoundary?: (row: T) => boolean,
): () => void {
  let closed = false;
  let active: AbortController | undefined;
  let timer: number | undefined;
  let delay = 1000;
  let token: string | null;
  try {
    token = sessionToken();
  } catch {
    report?.("stopped");
    return stop;
  }

  function changed() {
    if (token !== localStorage.getItem("jewel_token")) {
      stop();
      report?.("stopped");
    }
    return closed;
  }

  function offline() {
    active?.abort();
    report?.("retrying");
  }
  function online() {
    delay = 1000;
    if (!active || active.signal.aborted) void connect();
  }
  function stop() {
    closed = true;
    active?.abort();
    window.clearTimeout(timer);
    window.removeEventListener("offline", offline);
    window.removeEventListener("online", online);
    window.removeEventListener("storage", changed);
  }

  async function connect() {
    if (closed || changed()) return;
    window.clearTimeout(timer);
    const connection = new AbortController();
    active = connection;
    const { signal } = connection;
    // Axum sends a keep-alive every 15s. Recover even if a dead link never sends EOF.
    let watchdog: number | undefined;
    function heartbeat() {
      window.clearTimeout(watchdog);
      watchdog = window.setTimeout(() => connection.abort(), 45000);
    }
    heartbeat();
    const headers = new Headers({ accept: "text/event-stream" });
    if (token) headers.set("authorization", `Bearer ${token}`);
    if (cursor >= 0) headers.set("Last-Event-ID", String(cursor));
    try {
      const response = await fetch(url, { headers, signal, cache: "no-store" });
      if (signal.aborted) return;
      if ([400, 401, 403, 404].includes(response.status)) {
        stop();
        report?.("stopped");
        return;
      }
      if (
        !response.ok ||
        !response.body ||
        !/^text\/event-stream(?:;|$)/i.test(response.headers.get("content-type") || "")
      )
        throw new Error(`HTTP ${response.status}`);
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = "";
      report?.("live");
      try {
        while (!signal.aborted) {
          const chunk = await reader.read();
          if (chunk.done || signal.aborted) break;
          heartbeat();
          buffer += chunk.value;
          const frames = buffer.split(/\r?\n\r?\n/);
          buffer = frames.pop() || "";
          const rows: T[] = [];
          for (const frame of frames) {
            const data = frame
              .split(/\r?\n/)
              .filter((line) => line.startsWith("data:"))
              .map((line) => line.slice(5))
              .join("\n");
            if (!data) continue;
            const row = JSON.parse(data) as T;
            const previous = rows.at(-1)?.sequence ?? cursor;
            if (!Number.isSafeInteger(row.sequence) || row.sequence < 0) throw new Error("Invalid sequence");
            if (row.sequence <= previous) continue;
            if (row.sequence !== previous + 1 && !isBoundary?.(row)) throw new Error("Missing event");
            rows.push(row);
          }
          if (rows.length) {
            receive(rows);
            cursor = rows[rows.length - 1].sequence;
            delay = 1000;
          }
        }
      } finally {
        await reader.cancel().catch(() => {});
      }
    } catch {
      // Only complete frames advance the cursor, including after a truncated response.
    } finally {
      window.clearTimeout(watchdog);
      connection.abort();
      if (!closed && active === connection) {
        active = undefined;
        report?.("retrying");
        timer = window.setTimeout(connect, delay);
        delay = Math.min(30000, delay * 2);
      }
    }
  }
  window.addEventListener("offline", offline);
  window.addEventListener("online", online);
  window.addEventListener("storage", changed);
  void connect();
  return stop;
}
