// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { checkWorker, maxWorkers, rollWorkers, RolloutIssue, validNodeUpdate } from "../src/components/rolloutPlan.ts";

function item(id, role = "worker", arch = "x86_64") {
  const node = { os: "linux", arch, job_sandbox: 1, job_deadline: 1, job_env_pipe: 1, agent_sandbox: 1 };
  return {
    worker: { id, role, name: id, host: id + ".test", port: 22, user: "runner", status: "ready",
      host_key_confirmed: 1, host_key_fingerprint: "pin-" + id, last_probe: { node } },
    update: { arch, installed_sha256: "a".repeat(64), bundled_sha256: (arch === "x86_64" ? "b" : "c").repeat(64) },
  };
}
const first = item("east");
const second = item("west", "trusted", "aarch64");
const plan = [first, second];
const rows = plan.map(({ worker }) => worker);
const final = (update) => ({ ...update, installed_sha256: update.bundled_sha256 });

function setup() {
  const controller = new AbortController();
  const calls = [];
  const writes = [];
  const deps = {
    signal: controller.signal,
    current: async () => rows,
    apply: async ({ worker }) => {
      writes.push(worker.id);
      return worker.last_probe;
    },
    compare: async (worker) => final(plan.find((p) => p.worker.id === worker.id).update),
    phase: (worker, phase) => calls.push([worker.id, phase]),
  };
  return { controller, calls, writes, deps };
}

test("one admitted worker at a time, ordered verification, no update of matching versions", async () => {
  const { deps, calls, writes } = setup();
  const current = item("current");
  current.update = final(current.update);
  await rollWorkers([second, current, first], deps);
  assert.deepEqual(writes, ["west", "east"]);
  assert.deepEqual(calls, writes.flatMap((id) => ["checking", "applying", "verifying", "verified"].map((phase) => [id, phase])));
});

test("reject unsafe plans and damaged comparisons before writing any worker", async () => {
  const { deps, calls, writes } = setup();
  for (const bad of [[], [first, first], [first, { ...second, worker: { ...second.worker, host_key_fingerprint: "pin-east" } }],
    Array.from({ length: maxWorkers + 1 }, (_, i) => item(String(i)))])
    await assert.rejects(rollWorkers(bad, deps), RolloutIssue);
  for (const change of [{ arch: "arm" }, { installed_sha256: "B".repeat(64) }, { bundled_sha256: "a" },
    { resume: null }, { extra: {} }, { resume: { verified_bytes: 1, total_bytes: 30 } }]) {
    const update = { ...second.update, ...change };
    assert.equal(validNodeUpdate(update), false);
    await assert.rejects(rollWorkers([first, { ...second, update }], deps), RolloutIssue);
  }
  assert.equal(validNodeUpdate({ ...first.update, resume: { verified_bytes: 262144, total_bytes: 262145 } }), true);
  assert.deepEqual([calls, writes], [[], []]);
});

test("check the current identity, deployment role, duplicate pins and concurrent transfers", () => {
  const worker = first.worker;
  for (const patch of [{ name: "other" }, { role: "deploy" }, { host: "new" }, { user: "root" }, { port: 2200 },
    { host_key_confirmed: 0 }, { host_key_fingerprint: "new" }, { status: "degraded" }, { node_upload: {} }, { last_probe: null }])
    assert.throws(() => checkWorker(worker, [{ ...worker, ...patch }]), RolloutIssue);
  assert.throws(() => checkWorker(worker, [worker, { ...worker, id: "dup", role: "deploy" }]), RolloutIssue);
  assert.equal(checkWorker(worker, [worker, { ...worker, id: "old", status: "revoked" }]), worker);
});

test("lost receipt, inconsistent digest, disabled capability and permission loss all stop before the next worker", async () => {
  for (const cause of ["lost", "stale", "wrong", "sandbox", "deadline", "agent", "pipe", "denied"]) {
    const { deps, writes } = setup();
    const ordered = cause === "pipe" ? [second, first] : plan;
    const { worker, update } = ordered[0];
    const apply = deps.apply;
    deps.apply = async (item) => {
      const before = await apply(item);
      if (cause === "lost") throw new Error("unknown");
      const key = { sandbox: "job_sandbox", deadline: "job_deadline", agent: "agent_sandbox", pipe: "job_env_pipe" }[cause];
      return key ? { node: { ...before.node, [key]: 0 } } : before;
    };
    deps.compare = async () => {
      if (cause === "denied") throw new Error("denied");
      if (cause === "wrong") return final({ ...update, bundled_sha256: "d".repeat(64) });
      return update;
    };
    await assert.rejects(rollWorkers(ordered, deps));
    assert.deepEqual(writes, [worker.id]);
  }
});

test("a closed panel never submits the next update, even if an old request completes", async () => {
  for (const point of ["current", "apply", "compare"]) {
    const { controller, writes, deps } = setup();
    const call = deps[point];
    deps[point] = async (...args) => {
      controller.abort();
      return call(...args);
    };
    await assert.rejects(rollWorkers(plan, deps), { name: "AbortError" });
    assert.deepEqual(writes, point === "current" ? [] : ["east"]);
  }
});
