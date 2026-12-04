import Fastify, { type FastifyInstance } from "fastify";

// Caddy routes every request for a sleeping preview here (see
// generate_caddy_wake_block in preview.sh), naming the preview in this header.
// It overwrites any value the client sent.
export const SLUG_HEADER = "x-preview-slug";

const SLUG_RE = /^[a-z0-9]+(-[a-z0-9]+)*$/;

// After a failed wake, requests in this window get the page without retrying.
const RETRY_AFTER_FAILURE_MS = 30_000;

export interface WakerDeps {
  wake: (slug: string) => Promise<void>;
  now?: () => number;
}

/**
 * Starts at most one wake per preview at a time, and backs off after a failure
 * so a broken preview isn't restarted on every page refresh.
 */
export class Waker {
  private inFlight = new Map<string, Promise<void>>();
  private failedAt = new Map<string, number>();
  private readonly now: () => number;

  constructor(private readonly deps: WakerDeps) {
    this.now = deps.now ?? Date.now;
  }

  /** Returns "waking" if a wake is running (new or already in flight), "backoff" otherwise. */
  request(slug: string): "waking" | "backoff" {
    if (this.inFlight.has(slug)) return "waking";
    const failed = this.failedAt.get(slug);
    if (failed !== undefined && this.now() - failed < RETRY_AFTER_FAILURE_MS) return "backoff";

    const run = this.deps
      .wake(slug)
      .then(() => {
        this.failedAt.delete(slug);
      })
      .catch((error) => {
        this.failedAt.set(slug, this.now());
        console.error(`[wake] Failed to wake ${slug}:`, error);
      })
      .finally(() => {
        this.inFlight.delete(slug);
      });
    this.inFlight.set(slug, run);
    return "waking";
  }

  /** For tests: resolves once the current wake of `slug`, if any, settles. */
  async settled(slug: string): Promise<void> {
    await this.inFlight.get(slug);
  }
}

const REFRESH_SECONDS = 5;

function wakingPage(failed: boolean): string {
  const message = failed
    ? "This preview couldn't be started. It will be retried shortly; if this keeps happening, check its logs in the dashboard."
    : "This preview was asleep after a period without visits. It's starting up, which usually takes under a minute. This page reloads by itself.";
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="refresh" content="${REFRESH_SECONDS}">
<title>Waking up preview</title>
<style>
  body { font-family: system-ui, sans-serif; display: grid; place-items: center; min-height: 100vh; margin: 0; background: #f6f6f4; color: #222; }
  main { max-width: 32rem; padding: 2rem; text-align: center; }
  h1 { font-size: 1.25rem; }
  p { line-height: 1.5; color: #555; }
  @media (prefers-color-scheme: dark) { body { background: #1b1b1a; color: #eee; } p { color: #aaa; } }
</style>
</head>
<body><main><h1>${failed ? "Preview failed to start" : "Waking up this preview…"}</h1><p>${message}</p></main></body>
</html>
`;
}

/** A server that wakes the preview named in the slug header and answers 503 meanwhile. */
export function createWakeServer(waker: Waker): FastifyInstance {
  const fastify = Fastify({ logger: false });

  // The body is never used, so don't parse it: a form post or upload to a
  // sleeping preview must wake it, not fail with 415, 400 or 413 first.
  fastify.removeAllContentTypeParsers();
  fastify.addContentTypeParser("*", (_request, payload, done) => {
    payload.resume();
    done(null);
  });

  // Any method, any path: whatever the visitor asked for, the answer is "come back soon".
  fastify.all("/*", async (request, reply) => {
    const slug = request.headers[SLUG_HEADER];
    if (typeof slug !== "string" || !SLUG_RE.test(slug)) {
      return reply.code(400).send({ error: "missing or invalid preview slug" });
    }

    const state = waker.request(slug);
    reply
      .code(503)
      .header("Retry-After", String(REFRESH_SECONDS))
      .header("Cache-Control", "no-store");

    const accept = request.headers["accept"] ?? "";
    if (request.method === "GET" && accept.includes("text/html")) {
      return reply.type("text/html; charset=utf-8").send(wakingPage(state === "backoff"));
    }
    return reply.send({ status: state === "backoff" ? "wake_failed" : "waking" });
  });

  return fastify;
}
