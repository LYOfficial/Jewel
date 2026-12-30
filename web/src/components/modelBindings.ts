// SPDX-License-Identifier: GPL-3.0-or-later
import type { ModelSelection } from "./JewelApp";

export type Bindings = { repository_id: string; revision: string; items: ModelSelection[] };
export type RunModels = { run_id: string; items: ModelSelection[] };
export type CodingOption = Omit<ModelSelection, "role"> & { name: string; scope: string };

export const modelProtocols: readonly string[] = ["openai_compatible", "anthropic", "openai_responses"];

export function validProfile(profile: Omit<ModelSelection, "role">) {
  return (
    [profile?.model_id, profile?.model, profile?.harness].every((v) => typeof v === "string" && !!v.trim()) &&
    modelProtocols.includes(profile.protocol)
  );
}

// The order matters even when only the first option is displayed.
export function validCodingOptions(items: CodingOption[] | undefined): items is CodingOption[] {
  return (
    Array.isArray(items) &&
    items.length <= 100 &&
    items.every((item) => validProfile(item) && typeof item.name === "string" && typeof item.scope === "string") &&
    new Set(items.map((item) => item.model_id)).size === items.length
  );
}

export function validBindings(value: Bindings, id: string) {
  return (
    value?.repository_id === id &&
    typeof value.revision === "string" &&
    /^[0-9a-f]{64}$/.test(value.revision) &&
    Array.isArray(value.items) &&
    value.items.length <= 2 &&
    value.items.every((m, i) => validProfile(m) && m.role === (i ? "reviewer" : "coder"))
  );
}

export function sameModels(left: ModelSelection[], right: ModelSelection[]) {
  return (
    left.length === right.length &&
    left.every((m, i) => {
      const other = right[i];
      return (
        m.role === other.role &&
        m.model_id === other.model_id &&
        m.model === other.model &&
        m.protocol === other.protocol &&
        m.harness === other.harness
      );
    })
  );
}

export function validRunModels(value: RunModels, id: string) {
  if (value?.run_id !== id || !Array.isArray(value.items) || value.items.length > 4) return false;
  const [coder] = value.items;
  if (!value.items.length) return true;
  if (coder?.role !== "coder") return false;
  return value.items.every((m, i) => {
    if (!validProfile(m) || (i && value.items[i - 1].role >= m.role)) return false;
    if (m.role === "coder" || m.role === "reviewer") return true;
    return (
      (m.role === "tester" || (m.role === "planner" && value.items.at(-1)?.role === "tester")) &&
      m.model_id === coder.model_id &&
      m.model === coder.model &&
      m.protocol === coder.protocol
    );
  });
}
