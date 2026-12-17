// SPDX-License-Identifier: GPL-3.0-or-later
import { sessionToken } from "./session";
import type { Api, LeaseState, Run } from "./JewelApp";

function validRecord(run: Run, id: string) {
  return (
    run?.id === id &&
    [run.task_id, run.state, run.created_at, run.updated_at].every((value) => typeof value === "string" && value) &&
    [run.state_version, run.rework_count].every((value) => Number.isSafeInteger(value) && value >= 0)
  );
}

export function validRun(run: Run, id: string) {
  const preview = run?.takeover_preview;
  return (
    validRecord(run, id) &&
    typeof run.can_control === "boolean" &&
    (preview === undefined ||
      (preview?.state === run.state &&
        preview.state_version === run.state_version &&
        preview.rework_count === run.rework_count &&
        [preview.attempt, preview.previous_lease].every((v) => v === null || (typeof v === "string" && v)) &&
        ["Queued", "Reviewing", "NeedsHuman", "Working"].includes(preview.return_state))) &&
    (run.state !== "Paused" || typeof run.can_resume === "boolean")
  );
}

export function validLease(value: LeaseState, run: string) {
  const lease = value?.takeover;
  const workspace = value?.workspace;
  if (lease === null) return workspace === undefined;
  return (
    lease?.run_id === run &&
    [lease.id, lease.holder, lease.acquired_at, lease.expires_at].every((v) => typeof v === "string" && v) &&
    ["active", "expired", "returned", "released"].includes(lease.status) &&
    [lease.note, lease.diff_summary, lease.commit_id].every((v) => v === null || typeof v === "string") &&
    (lease.status === "released" || lease.status === "returned"
      ? typeof lease.returned_at === "string" && !!lease.returned_at
      : lease.returned_at === null) &&
    (lease.workspace_attempt === undefined ||
      (typeof lease.workspace_attempt === "string" &&
        !!lease.workspace_attempt &&
        lease.status === "returned" &&
        /^[a-f0-9]{40}$/.test(lease.commit_id ?? ""))) &&
    (workspace === undefined ||
      (lease.status === "active" &&
        workspace?.takeover_id === lease.id &&
        typeof workspace.attempt === "string" &&
        !!workspace.attempt &&
        typeof workspace.base === "string" &&
        /^[a-f0-9]{40}$/.test(workspace.base)))
  );
}

export async function changeRun(api: Api, run: Run, state: string) {
  const receipt = await api<Run>(
    `/api/v1/runs/${encodeURIComponent(run.id)}/transition`,
    {
      method: "POST",
      signal: AbortSignal.timeout(15000),
      body: JSON.stringify({ state, expected_version: run.state_version }),
    },
    200,
  );
  const expected = state === "Queued" && run.takeover_preview?.return_state === "Reviewing" ? "Reviewing" : state;
  if (
    !validRecord(receipt, run.id) ||
    receipt.task_id !== run.task_id ||
    receipt.state_version !== run.state_version + 1 ||
    receipt.state !== expected ||
    receipt.rework_count !== run.rework_count
  )
    throw new Error("invalid run receipt");
}

export type ReplayState = "live" | "retrying" | "stopped";

export type RunEvent = { sequence: number; state: string; message: string; created_at: string };

export function validEvent(row: RunEvent) {
  return (
    typeof row?.state === "string" &&
    row.state.length > 0 &&
    typeof row.message === "string" &&
    typeof row.created_at === "string" &&
    row.created_at.length > 0
  );
}

// Jewel uses authenticated fetch rather than EventSource so the token stays out of URLs.
export function subscribe<T extends { sequence: number }>(
  url: string,
  cursor: number,
  receive: (rows: T[]) => void,
  report?: (state: ReplayState) => void,
  isBoundary?: (row: T) => boolean,
  validate?: (row: T) => boolean,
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
        response.status !== 200 ||
        !response.body ||
        !/^text\/event-stream(?:;|$)/i.test(response.headers.get("content-type") || "")
      )
        throw new Error(`HTTP ${response.status}`);
      const reader = response.body.pipeThrough(new TextDecoderStream("utf-8", { fatal: true })).getReader();
      let buffer = "";
      report?.("live");
      try {
        while (!signal.aborted) {
          const chunk = await reader.read();
          if (chunk.done || signal.aborted || changed()) break;
          heartbeat();
          buffer += chunk.value;
          const frames = buffer.split(/\r?\n\r?\n/);
          buffer = frames.pop() || "";
          // Allow a 1 MiB log segment even when every byte is JSON-escaped.
          if (buffer.length > 8 * 1024 * 1024) throw new Error("Oversized frame");
          const rows: T[] = [];
          for (const frame of frames) {
            const lines = frame.split(/\r?\n/);
            const ids = lines.filter((line) => line.startsWith("id:"));
            const data = lines
              .filter((line) => line.startsWith("data:"))
              .map((line) => line.slice(5))
              .join("\n");
            if (!data && !ids.length) continue;
            const row = JSON.parse(data) as T;
            const previous = rows.at(-1)?.sequence ?? cursor;
            if (
              !Number.isSafeInteger(row.sequence) ||
              row.sequence < 0 ||
              ids.length !== 1 ||
              ids[0].slice(3).trim() !== String(row.sequence) ||
              (validate && !validate(row))
            )
              throw new Error("Invalid event");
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
