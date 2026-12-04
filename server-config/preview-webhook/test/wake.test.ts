import { test } from "node:test";
import assert from "node:assert/strict";
import { Waker, createWakeServer } from "../src/wake.js";

function deferred() {
  let resolve!: () => void;
  let reject!: (e: Error) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function recordingWaker(nowMs = { value: 0 }) {
  const calls: string[] = [];
  const pending: ReturnType<typeof deferred>[] = [];
  const waker = new Waker({
    wake: (slug) => {
      calls.push(slug);
      const d = deferred();
      pending.push(d);
      return d.promise;
    },
    now: () => nowMs.value,
  });
  return { waker, calls, pending, nowMs };
}

test("runs one wake per preview while it's in flight", async () => {
  const { waker, calls, pending } = recordingWaker();
  assert.equal(waker.request("app-1"), "waking");
  assert.equal(waker.request("app-1"), "waking");
  assert.equal(waker.request("app-2"), "waking");
  assert.deepEqual(calls, ["app-1", "app-2"]);

  pending[0].resolve();
  await waker.settled("app-1");
  // Done: the next request (e.g. after the preview slept again) wakes it again.
  waker.request("app-1");
  assert.deepEqual(calls, ["app-1", "app-2", "app-1"]);
});

test("backs off for 30s after a failed wake", async () => {
  const { waker, calls, pending, nowMs } = recordingWaker();
  waker.request("app-1");
  pending[0].reject(new Error("boom"));
  await waker.settled("app-1");

  nowMs.value = 29_000;
  assert.equal(waker.request("app-1"), "backoff");
  assert.equal(calls.length, 1);

  nowMs.value = 30_000;
  assert.equal(waker.request("app-1"), "waking");
  assert.equal(calls.length, 2);
});

test("answers 503 with a refreshing page for browsers and wakes the preview", async () => {
  const { waker, calls } = recordingWaker();
  const app = createWakeServer(waker);
  const res = await app.inject({
    url: "/some/page?x=1",
    headers: { "x-preview-slug": "myapp-42", accept: "text/html,application/xhtml+xml" },
  });
  assert.equal(res.statusCode, 503);
  assert.equal(res.headers["retry-after"], "5");
  assert.equal(res.headers["cache-control"], "no-store");
  assert.match(String(res.headers["content-type"]), /^text\/html/);
  assert.match(res.body, /http-equiv="refresh"/);
  assert.deepEqual(calls, ["myapp-42"]);
});

test("answers JSON to API calls and non-GET methods", async () => {
  const { waker } = recordingWaker();
  const app = createWakeServer(waker);
  for (const req of [
    { method: "GET" as const, url: "/api/items", headers: { accept: "application/json" } },
    { method: "POST" as const, url: "/api/items", headers: { accept: "text/html" } },
    { method: "GET" as const, url: "/", headers: {} },
  ]) {
    const res = await app.inject({ ...req, headers: { ...req.headers, "x-preview-slug": "myapp-42" } });
    assert.equal(res.statusCode, 503, `${req.method} ${req.url}`);
    assert.deepEqual(res.json(), { status: "waking" });
  }
});

test("says the wake failed while backing off", async () => {
  const { waker, pending } = recordingWaker();
  const app = createWakeServer(waker);
  const headers = { "x-preview-slug": "myapp-42", accept: "text/html" };
  await app.inject({ url: "/", headers });
  pending[0].reject(new Error("boom"));
  await waker.settled("myapp-42");
  const res = await app.inject({ url: "/", headers });
  assert.equal(res.statusCode, 503);
  assert.match(res.body, /failed to start/);
});

test("rejects a missing or malformed slug without waking anything", async () => {
  const { waker, calls } = recordingWaker();
  const app = createWakeServer(waker);
  for (const slug of [undefined, "", "Upper", "a/../b", "-a", "a--b", "a b"]) {
    const headers: Record<string, string> = slug === undefined ? {} : { "x-preview-slug": slug };
    const res = await app.inject({ url: "/", headers });
    assert.equal(res.statusCode, 400, String(slug));
  }
  assert.equal(calls.length, 0);
});
