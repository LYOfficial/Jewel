// SPDX-License-Identifier: GPL-3.0-or-later
import type { DataState, Deployment, Run } from "./JewelApp";
import type { Inbox } from "./Inbox";
import { count, validServers } from "./serverRead";

const text = (s: unknown) => typeof s === "string" && s.length > 0;

// Persisted Run states are exact names. Historical events can also carry
// stage labels and must not be treated as authoritative Run receipts.
const phases: Record<string, number> = {
  Created: 0,
  Queued: 1,
  Planning: 2,
  Working: 3,
  PrCreated: 4,
  Reviewing: 5,
  Rework: 3,
  Approved: 6,
  Merging: 6,
  Merged: 6,
  Deploying: 7,
  Verifying: 7,
  Succeeded: 8,
  MergeConflict: 6,
  DeployFailed: 7,
  VerifyFailed: 7,
  RollingBack: 7,
  RolledBack: 7,
  Paused: 1,
  Cancelled: 1,
  NeedsHuman: 3,
};

export function phaseIndex(value: string) {
  if (Object.hasOwn(phases, value)) return phases[value];
  return value === "PR" ? 4 : value === "Review" ? 5 : value === "Merge" ? 6 : 1;
}

export function validRecord(run: Run, id: string) {
  return (
    run?.id === id &&
    typeof run.state === "string" &&
    Object.hasOwn(phases, run.state) &&
    [run.task_id, run.created_at, run.updated_at].every(text) &&
    count(run.state_version) &&
    count(run.rework_count)
  );
}

function rows<T extends { id: string }>(items: T[], validate: (item: T) => boolean) {
  if (!Array.isArray(items)) return false;
  const seen = new Set<string>();
  for (const item of items) {
    if (!text(item?.id) || seen.has(item.id) || !validate(item)) return false;
    seen.add(item.id);
  }
  return true;
}

export function validInbox(inbox: Inbox, limit: number, page = 1, unread = false) {
  return (
    count(inbox?.total) &&
    count(inbox.unread) &&
    inbox.unread <= inbox.total &&
    inbox.items?.length === Math.max(0, Math.min(limit, (unread ? inbox.unread : inbox.total) - (page - 1) * limit)) &&
    rows(
      inbox.items,
      (i) =>
        /^[0-9a-f]{32}$/i.test(i.id) &&
        ["job", "deployment", "review", "signature", "team_signature", "server", "run"].includes(i.kind) &&
        [i.resource, i.state, i.created_at].every(text) &&
        typeof i.title === "string" &&
        typeof i.context === "string" &&
        (i.run_id === null ? i.kind !== "job" : text(i.run_id)) &&
        typeof i.unread === "boolean" &&
        (!unread || i.unread),
    ) &&
    inbox.items.filter((i) => i.unread).length <= inbox.unread &&
    inbox.items.filter((i) => !i.unread).length <= inbox.total - inbox.unread
  );
}

export function validDeployment(d: Deployment) {
  return (
    !!d &&
    [d.id, d.state, d.server_id, d.revision, d.health, d.created_at, d.updated_at].every(text) &&
    (d.run_id === null || text(d.run_id)) &&
    (d.rollback_revision === null || typeof d.rollback_revision === "string")
  );
}

export function validDeployments(items: Deployment[], counts: DataState["deploymentCounts"], limit: number) {
  return (
    count(counts?.total) &&
    count(counts.finished) &&
    count(counts.succeeded) &&
    counts.succeeded <= counts.finished &&
    counts.finished <= counts.total &&
    items?.length <= Math.min(limit, counts.total) &&
    rows(items, validDeployment)
  );
}

export function validRepositories(items: DataState["repositories"]) {
  return rows(
    items,
    (r) =>
      [r.name, r.owner, r.default_branch, r.visibility, r.created_at].every(text) &&
      [r.can_push, r.can_manage_members, r.project_access].every((v) => typeof v === "boolean"),
  );
}

// Fail the whole bootstrap before publishing any navigation, grants or search entries.
export function validDashboard(data: DataState) {
  if (!data?.status) return false;
  const { identity, status, servers, inbox, deployments, deploymentCounts } = data;
  return (
    status.name === "Jewel" &&
    [status.status, status.version].every(text) &&
    (status.git_ssh === null ||
      (count(status.git_ssh?.port) &&
        status.git_ssh.port > 0 &&
        status.git_ssh.port <= 65535 &&
        text(status.git_ssh.fingerprint))) &&
    validServers(servers) &&
    (identity === null
      ? inbox === null && !servers.length
      : identity?.user?.kind === "human" &&
        text(identity.user.id) &&
        text(identity.user.username) &&
        identity.must_change_password === false &&
        typeof identity.is_superadmin === "boolean" &&
        !!inbox &&
        validInbox(inbox, 5) &&
        (identity.is_superadmin ||
          (!data.users?.length &&
            !data.organizations?.length &&
            servers.every(
              (s) => s.permissions?.user_id === identity.user.id && s.role !== "trusted" && s.status !== "revoked",
            )))) &&
    validRepositories(data.repositories) &&
    rows(
      data.tasks,
      (t) =>
        [t.repository_id, t.repository_name, t.repository_owner, t.created_at].every(text) &&
        typeof t.title === "string",
    ) &&
    (data.omittedRuns === undefined || (count(data.omittedRuns) && data.omittedRuns > 0)) &&
    rows(data.runs, (run) => validRecord(run, run.id)) &&
    rows(
      data.pullRequests,
      (p) =>
        [p.repository_id, p.repository_owner, p.repository_name, p.state, p.source_branch, p.target_branch].every(
          text,
        ) && typeof p.title === "string",
    ) &&
    rows(
      data.models,
      (m) =>
        [m.name, m.model, m.protocol, m.scope, m.harness].every(text) &&
        (identity?.is_superadmin !== false || (m.base_url === "" && m.api_key_last4 === "" && !m.revoked_at)) &&
        (identity?.is_superadmin ||
          !m.scope.startsWith("personal:") ||
          (!!identity && m.scope === `personal:${identity.user.id}`)),
    ) &&
    rows(data.users, (u) => text(u.username)) &&
    rows(data.organizations, (o) => text(o.slug) && text(o.name)) &&
    validDeployments(deployments, deploymentCounts, 4) &&
    deployments.length === Math.min(4, deploymentCounts.total)
  );
}
