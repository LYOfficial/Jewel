// SPDX-License-Identifier: GPL-3.0-or-later
type Payload = {
  name?: string;
  call_id?: string;
  args?: { path?: string; content?: string; old?: string; new?: string };
  result?: unknown;
};
export type Tool = Payload & { sequence: number; received?: boolean };

// Match only within an attempt. Some protocols omit IDs and group calls can interleave.
export function collectTools(events: { sequence: number; info: { kind: string; data?: Payload } }[]) {
  const tools: Tool[] = [];
  const pending = new Map<string, Tool>();
  for (const { sequence, info } of events) {
    if (["agent.assigned", "run.started", "run.finished", "error"].includes(info.kind)) pending.clear();
    const data = info.data;
    if (!data || typeof data.name !== "string") continue;
    const id = JSON.stringify([data.name, data.call_id ?? null]);
    if (info.kind === "tool.requested") {
      const tool = { sequence, name: data.name, args: data.args, call_id: data.call_id };
      tools.push(tool);
      pending.set(id, tool);
    } else if (info.kind === "tool.result") {
      const tool = pending.get(id);
      if (tool) {
        tool.result = data.result;
        tool.received = true;
        pending.delete(id);
      }
    }
  }
  return tools;
}
