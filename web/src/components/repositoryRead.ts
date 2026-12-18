// SPDX-License-Identifier: GPL-3.0-or-later
import { MessageError } from "../i18n";
import type { Api } from "./JewelApp";
import { oid, text, unique } from "./workflowTriggers";

export type Branches = { items: { name: string; object_id: string }[]; initial_branch: string | null };
export type TreeEntry = { name: string; kind: string; mode: string; object_id: string };
type Snapshot = { ref: string; path: string };
const invalid = () => new MessageError("couldNotLoadDataTryAgain");

export function validBranches(list: Branches) {
  return (
    Array.isArray(list?.items) &&
    (list.initial_branch === null || (!list.items.length && text(list.initial_branch))) &&
    list.items.every((b) => text(b?.name) && oid(b.object_id)) &&
    unique(list.items.map((b) => b.name))
  );
}

function validEntry(e: TreeEntry) {
  if (
    !text(e?.name) ||
    e.name.includes("/") ||
    e.name.includes("\0") ||
    e.name === "." ||
    e.name === ".." ||
    !oid(e.object_id)
  )
    return false;
  if (e.kind === "tree") return e.mode === "040000";
  if (e.kind === "commit") return e.mode === "160000";
  return e.kind === "blob" && ["100644", "100755", "120000"].includes(e.mode);
}

// Always request an immutable commit. A successful response for another
// directory or tab must never become the base of a subsequent edit.
async function snapshot<T>(api: Api, url: string, head: string, path: string, cancel: AbortSignal) {
  if (!oid(head)) throw invalid();
  const signal = AbortSignal.any([cancel, AbortSignal.timeout(15000)]);
  const value = await api<Snapshot & T>(url + "?" + new URLSearchParams({ ref_name: head, path }), { signal }, 200);
  signal.throwIfAborted();
  if (value?.ref !== head || value.path !== path) throw invalid();
  return value;
}

export async function readTree(api: Api, url: string, head: string, path: string, signal: AbortSignal) {
  const tree = await snapshot<{ items: TreeEntry[]; empty_repository?: boolean }>(
    api,
    url + "/tree",
    head,
    path,
    signal,
  );
  if (
    tree.empty_repository != null ||
    !Array.isArray(tree.items) ||
    !tree.items.every(validEntry) ||
    !unique(tree.items.map((e) => e.name))
  )
    throw invalid();
  return tree.items;
}

export async function readBlob(api: Api, url: string, head: string, path: string, signal: AbortSignal) {
  const { content } = await snapshot<{ content: string }>(api, url + "/blob", head, path, signal);
  if (typeof content !== "string") throw invalid();
  return content;
}
