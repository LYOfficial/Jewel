// SPDX-License-Identifier: GPL-3.0-or-later
// Jewel uses authenticated fetch rather than EventSource so the token stays out of URLs.
export function subscribe<T extends { sequence: number }>(
  url: string,
  cursor: number,
  receive: (rows: T[]) => void,
): () => void {
  const controller = new AbortController();
  const { signal } = controller;
  let timer: number | undefined;
  let delay = 1000;

  async function connect() {
    const headers = new Headers({ accept: "text/event-stream" });
    const token = localStorage.getItem("jewel_token");
    if (token) headers.set("authorization", `Bearer ${token}`);
    if (cursor >= 0) headers.set("Last-Event-ID", String(cursor));
    try {
      const response = await fetch(url, { headers, signal, cache: "no-store" });
      if ([400, 401, 403, 404].includes(response.status)) return;
      if (!response.ok || !response.body) throw new Error(`HTTP ${response.status}`);
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = "";
      try {
        while (!signal.aborted) {
          const chunk = await reader.read();
          if (chunk.done || signal.aborted) break;
          buffer += chunk.value;
          const frames = buffer.split(/\r?\n\r?\n/);
          buffer = frames.pop() || "";
          const rows: T[] = [];
          for (const frame of frames) {
            const data = frame.split(/\r?\n/).filter(line => line.startsWith("data:")).map(line => line.slice(5)).join("\n");
            if (!data) continue;
            const row = JSON.parse(data) as T;
            if (row.sequence > (rows.at(-1)?.sequence ?? cursor)) rows.push(row);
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
    }
    if (!signal.aborted) {
      timer = window.setTimeout(connect, delay);
      delay = Math.min(30000, delay * 2);
    }
  }
  void connect();
  return () => { controller.abort(); window.clearTimeout(timer); };
}
