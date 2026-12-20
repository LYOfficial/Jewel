// SPDX-License-Identifier: GPL-3.0-or-later
type Entry = { repository: string; updated_at: string; version: string };
export type Catalog = { revision: string; last_operation: string | null; items: Entry[] };
export type Operation = {
  before: Catalog;
  repository: string;
  operation_id: string;
  action: "save" | "remove";
};

export const limit = 32;
const digest = (s: string) => typeof s === "string" && /^[a-f0-9]{64}$/.test(s);
const uuid = (s: string) =>
  typeof s === "string" && /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(s);

export function validRepository(value: string) {
  if (typeof value !== "string" || value.length > 255) return false;
  const [host, ...path] = value.split("/");
  const labels = host.split(".");
  const suffix = labels[labels.length - 1];
  return (
    labels.length >= 2 &&
    /[a-z]/.test(suffix) &&
    !/^0x[a-f0-9]*$/.test(suffix) &&
    labels.every((label) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label)) &&
    path.length >= 2 &&
    path.every((segment) => /^[a-z0-9]+(?:[._-][a-z0-9]+)*$/.test(segment))
  );
}

function timestamp(value: string) {
  if (typeof value !== "string" || !/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(value)) return false;
  const utc = value.replace(" ", "T") + ".000Z";
  const date = new Date(utc);
  return Number.isFinite(+date) && date.toISOString() === utc;
}

export function validCatalog(value: Catalog) {
  return (
    digest(value?.revision) &&
    (value.last_operation === null || uuid(value.last_operation)) &&
    Array.isArray(value.items) &&
    Object.keys(value).length === 3 &&
    value.items.length <= limit &&
    value.items.every(
      (item) =>
        validRepository(item?.repository) &&
        digest(item.version) &&
        timestamp(item.updated_at) &&
        Object.keys(item).length === 3,
    ) &&
    new Set(value.items.map((item) => item.repository)).size === value.items.length
  );
}

// Check the same single-path change for a direct receipt and for a later GET.
// A concurrent write can produce the desired state without confirming our operation.
export function confirmed(next: Catalog, { before, repository, operation_id, action }: Operation) {
  if (next.last_operation !== operation_id || next.revision === before.revision) return false;
  const original = before.items.find((item) => item.repository === repository);
  const current = new Map(next.items.map((item) => [item.repository, item]));
  const changed = current.get(repository);
  if (action === "remove" ? !original || changed : !changed || changed.version === original?.version) return false;
  if (current.size !== before.items.length + Number(!!changed) - Number(!!original)) return false;
  return before.items.every((item) => {
    if (item === original) return true;
    const other = current.get(item.repository);
    return other?.version === item.version && other.updated_at === item.updated_at;
  });
}
