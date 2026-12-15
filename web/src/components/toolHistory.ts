// SPDX-License-Identifier: GPL-3.0-or-later
type Payload = {
  name?: string;
  call_id?: string;
  args?: { path?: string; content?: string; old?: string; new?: string };
  result?: unknown;
};
export type Checkout = { attempt: string; base: string; sequence: number };
export type Tool = Payload & { sequence: number; received?: boolean; resultSequence?: number; checkout?: Checkout };

// Match only within an attempt. Some protocols omit IDs and group calls can interleave.
export function collectTools(
  events: {
    sequence: number;
    state: string;
    info: { kind: string; attempt?: string; data?: Payload & { base?: string } };
  }[],
) {
  const tools: Tool[] = [];
  const pending = new Map<string, Tool>();
  let checkout: Checkout | undefined;
  let attempt: string | undefined;
  for (const { sequence, info, state } of events) {
    if (state === "Rework" || ["agent.assigned", "agent.queued"].includes(info.kind)) {
      checkout = undefined;
      attempt = info.kind === "agent.assigned" ? info.attempt : undefined;
      pending.clear();
    }
    if (
      info.kind === "agent.checkout" &&
      state === "Working" &&
      attempt &&
      attempt === info.attempt &&
      typeof info.data?.base === "string" &&
      /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(info.data.base)
    ) {
      checkout = { attempt, base: info.data.base, sequence };
    }
    if (["agent.assigned", "run.started", "run.finished", "error"].includes(info.kind)) pending.clear();
    const data = info.data;
    if (!data || typeof data.name !== "string") continue;
    const id = JSON.stringify([data.name, data.call_id ?? null]);
    if (info.kind === "tool.requested") {
      const tool = { sequence, name: data.name, args: data.args, call_id: data.call_id, checkout };
      tools.push(tool);
      pending.set(id, tool);
    } else if (info.kind === "tool.result") {
      const tool = pending.get(id);
      if (tool) {
        tool.result = data.result;
        tool.received = true;
        tool.resultSequence = sequence;
        pending.delete(id);
      }
    }
  }
  return { tools, checkout };
}
