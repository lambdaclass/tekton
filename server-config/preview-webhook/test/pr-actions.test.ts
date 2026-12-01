import { test } from "node:test";
import assert from "node:assert/strict";
import type { PullRequestEvent } from "../src/github.js";
import { planAction, KeyedQueue } from "../src/pr-actions.js";

function prEvent(
  action: string,
  opts: { labels?: string[]; label?: string; state?: string } = {}
): PullRequestEvent {
  return {
    action,
    number: 7,
    repository: { full_name: "org/app", name: "app" },
    pull_request: {
      state: opts.state ?? "open",
      head: { ref: "feature" },
      merged: false,
      labels: (opts.labels ?? []).map((name) => ({ name })),
    },
    ...(opts.label ? { label: { name: opts.label } } : {}),
  };
}

test("opening a PR without the label creates nothing", () => {
  assert.equal(planAction(prEvent("opened"), false), "ignore");
  assert.equal(planAction(prEvent("reopened", { labels: ["bug"] }), false), "ignore");
});

test("opening or reopening a PR that already has the label creates a preview", () => {
  assert.equal(planAction(prEvent("opened", { labels: ["preview"] }), false), "create");
  assert.equal(planAction(prEvent("reopened", { labels: ["Preview"] }), false), "create");
});

test("adding the label creates a preview once", () => {
  assert.equal(planAction(prEvent("labeled", { label: "preview" }), false), "create");
  assert.equal(planAction(prEvent("labeled", { label: "preview" }), true), "ignore");
  assert.equal(planAction(prEvent("opened", { labels: ["preview"] }), true), "ignore");
});

test("adding another label or labelling a closed PR creates nothing", () => {
  assert.equal(planAction(prEvent("labeled", { label: "bug" }), false), "ignore");
  assert.equal(planAction(prEvent("labeled", { label: "preview", state: "closed" }), false), "ignore");
});

test("removing the label destroys the preview", () => {
  assert.equal(planAction(prEvent("unlabeled", { label: "preview" }), true), "destroy");
  assert.equal(planAction(prEvent("unlabeled", { label: "bug" }), true), "ignore");
  assert.equal(planAction(prEvent("unlabeled", { label: "preview" }), false), "ignore");
});

test("pushes, edits and closes only touch PRs that have a preview", () => {
  assert.equal(planAction(prEvent("synchronize"), true), "update");
  assert.equal(planAction(prEvent("synchronize"), false), "ignore");
  assert.equal(planAction(prEvent("edited"), true), "ensure-link");
  assert.equal(planAction(prEvent("edited"), false), "ignore");
  assert.equal(planAction(prEvent("closed"), true), "destroy");
  assert.equal(planAction(prEvent("closed"), false), "ignore");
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
