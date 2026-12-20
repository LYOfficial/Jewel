// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError, MessageError } from "../i18n";
import type { Api } from "./JewelApp";
import { validRepository } from "./registryCatalog";

export type Destination = { server_id: string; name: string; repository: string };
export type Pull = Omit<Destination, "name"> & { operation_id: string; version: string; digest: string };
export type Receipt = Pull & {
  created_at: string;
  state: "pending" | "verified" | "failed";
  image_id: string | null;
};
export type History = { targets: Destination[]; items: Receipt[] };
export type PullRequest =
  | { action: "start"; pull: Pull; revision: string }
  | { action: "check"; pull: Receipt }
  | { action: "read"; pull: Pull | Receipt };

const endpoint = "/api/v1/admin/registry-pulls";
const options = { cache: "no-store", redirect: "error" } as const;

export function validDigest(value: unknown) {
  return typeof value === "string" && /^sha256:[a-f0-9]{64}$/.test(value);
}

function validPair(value: Pick<Destination, "server_id" | "repository">) {
  return (
    typeof value?.server_id === "string" &&
    /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value.server_id) &&
    value.server_id !== "00000000-0000-0000-0000-000000000000" &&
    validRepository(value.repository) &&
    !/^(?:index\.|registry-1\.)?docker\.io\//.test(value.repository)
  );
}

function validPull(value: Pull) {
  return (
    validPair(value) &&
    typeof value.operation_id === "string" &&
    /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(value.operation_id) &&
    typeof value.version === "string" &&
    /^[a-f0-9]{64}$/.test(value.version) &&
    validDigest(value.digest)
  );
}

function validReceipt(value: Receipt) {
  if (!validPull(value) || Object.keys(value).length !== 8) return false;
  const stamp = value.created_at;
  if (typeof stamp !== "string" || !/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(stamp)) return false;
  const utc = stamp.replace(" ", "T") + ".000Z";
  if (!Number.isFinite(Date.parse(utc)) || new Date(utc).toISOString() !== utc) return false;
  return value.state === "verified"
    ? validDigest(value.image_id)
    : (value.state === "failed" || value.state === "pending") && value.image_id === null;
}

export function samePair(a: Pick<Destination, "server_id" | "repository">, b: typeof a) {
  return a.repository === b.repository && a.server_id === b.server_id;
}

function validHistory(history: History) {
  return (
    Array.isArray(history?.targets) &&
    Array.isArray(history.items) &&
    Object.keys(history).length === 2 &&
    history.targets.length <= 32 &&
    history.targets.every(
      (target, i, all) =>
        validPair(target) &&
        Object.keys(target).length === 3 &&
        typeof target.name === "string" &&
        /^[a-zA-Z0-9_.-]{1,100}$/.test(target.name) &&
        target.name !== "." &&
        target.name !== ".." &&
        all.findIndex((other) => samePair(other, target)) === i &&
        !all.slice(0, i).some((other) => other.server_id === target.server_id && other.name !== target.name),
    ) &&
    history.items.every(validReceipt) &&
    history.items.filter((item) => item.state !== "pending").length <= 20 &&
    new Set(history.items.map((item) => item.operation_id)).size === history.items.length
  );
}

export async function loadHistory(api: Api, parent: AbortSignal) {
  const signal = AbortSignal.any([parent, AbortSignal.timeout(15000)]);
  const history = await api<History>(endpoint, { ...options, signal }, 200);
  signal.throwIfAborted();
  if (!validHistory(history)) throw new MessageError("couldNotLoadDataTryAgain");
  return history;
}

export function denied(error: unknown): "sessionChanged" | "accessDenied" | undefined {
  if (error instanceof MessageError && error.key === "sessionChanged") return "sessionChanged";
  if (error instanceof ApiError && (error.status === 401 || error.status === 403)) return "accessDenied";
}

// Only one write is possible. Even a 200 with a partial or unrelated receipt
// must fall through to a read of the original ID, never to a node check.
export async function resolvePull(api: Api, request: PullRequest, parent: AbortSignal, checkSession: () => void) {
  const { pull, action } = request;
  const path = `${endpoint}/${pull.operation_id}`;
  function matches(value: Receipt) {
    return (
      validReceipt(value) &&
      value.operation_id === pull.operation_id &&
      samePair(value, pull) &&
      value.digest === pull.digest &&
      value.version === pull.version &&
      (!("created_at" in pull) || value.created_at === pull.created_at)
    );
  }
  if (!validPull(pull)) throw new MessageError("registryChanged");
  if (action !== "read") {
    const signal = AbortSignal.any([parent, AbortSignal.timeout(action === "start" ? 165000 : 45000)]);
    const body =
      action === "start" ? JSON.stringify({ ...request.pull, revision: request.revision, confirm: true }) : "{}";
    try {
      const value = await api<Receipt>(
        action === "start" ? endpoint : `${path}/check`,
        { ...options, method: "POST", body, signal },
        200,
      );
      signal.throwIfAborted();
      if (matches(value)) return value;
    } catch (error) {
      if (denied(error)) throw error;
      if (error instanceof ApiError) {
        const code = error.identifier ?? error.code;
        if (
          (error.status === 409 && code === "registry_pull_changed") ||
          (error.status === 400 && code === "invalid_registry_pull") ||
          (error.status === 404 && code === "record_not_found")
        )
          throw new MessageError("registryChanged");
        if (error.status === 502 && code === "registry_node_unavailable")
          throw new MessageError("cannotAccessDeploymentHost");
      }
    }
  }
  parent.throwIfAborted();
  checkSession();
  const signal = AbortSignal.any([parent, AbortSignal.timeout(15000)]);
  const value = await api<Receipt>(path, { ...options, signal }, 200);
  signal.throwIfAborted();
  if (!matches(value)) throw new MessageError("registryPullUnknown");
  return value;
}
