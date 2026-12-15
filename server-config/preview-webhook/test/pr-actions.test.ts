import { test } from "node:test";
import assert from "node:assert/strict";
import type { PullRequestEvent } from "../src/github.js";
import { planAction, KeyedQueue } from "../src/pr-actions.js";

function prEvent(action: string, opts: { state?: string } = {}): PullRequestEvent {
  return {
    action,
    number: 7,
    repository: { full_name: "org/app", name: "app" },
    pull_request: {
      state: opts.state ?? "open",
      head: { ref: "feature" },
      merged: false,
    },
  };
}

test("opening or reopening a PR creates a preview once", () => {
  assert.equal(planAction(prEvent("opened"), false), "create");
  assert.equal(planAction(prEvent("reopened"), false), "create");
  assert.equal(planAction(prEvent("opened"), true), "ignore");
  assert.equal(planAction(prEvent("reopened"), true), "ignore");
});

test("a push rebuilds the preview, or creates one for an open PR that has none", () => {
  assert.equal(planAction(prEvent("synchronize"), true), "update");
  assert.equal(planAction(prEvent("synchronize"), false), "create");
  assert.equal(planAction(prEvent("synchronize", { state: "closed" }), false), "ignore");
});

test("edits and closes only touch PRs that have a preview", () => {
  assert.equal(planAction(prEvent("edited"), true), "ensure-link");
  assert.equal(planAction(prEvent("edited"), false), "ignore");
  assert.equal(planAction(prEvent("closed"), true), "destroy");
  assert.equal(planAction(prEvent("closed"), false), "ignore");
});

test("label changes do nothing", () => {
  assert.equal(planAction(prEvent("labeled"), false), "ignore");
  assert.equal(planAction(prEvent("unlabeled"), true), "ignore");
});

test("KeyedQueue runs tasks for one key in order, even after a failure", async () => {
  const queue = new KeyedQueue();
  const order: string[] = [];
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));

  const first = queue.run("a", async () => {
    await gate;
    order.push("a1");
    throw new Error("boom");
  });
  const second = queue.run("a", async () => {
    order.push("a2");
  });
  const other = queue.run("b", async () => {
    order.push("b1");
  });

  await other;
  assert.deepEqual(order, ["b1"]);
  release();
  await assert.rejects(first, /boom/);
  await second;
  assert.deepEqual(order, ["b1", "a1", "a2"]);
});
