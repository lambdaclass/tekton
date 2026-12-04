import Fastify from "fastify";
import { loadConfig, createTokenProvider } from "./config.js";
import { registerInternalTokenRoute } from "./internal-token.js";
import { verifySignature, parsePREvent } from "./github.js";
import { planAction, KeyedQueue } from "./pr-actions.js";
import { Waker, createWakeServer } from "./wake.js";
import {
  prToSlug,
  resolveUniqueSlug,
  createPreview,
  updatePreview,
  destroyPreview,
  wakePreview,
  addPreviewLinkToPR,
  ensurePreviewLinkOnPR,
  listActiveSlugs,
  readPreviewMeta,
  findPreviewSlug,
} from "./preview.js";

// Track active preview slugs so we can re-add links on PR body edits
const activePreviews = new Set<string>();
// Maps "repo#pr" → slug for looking up hashed slugs on non-create events
const slugByPR = new Map<string, string>();
// Serialises the work for each "repo#pr"
const queue = new KeyedQueue();

// Keyed on the raw IncomingMessage so the route handler can retrieve the original bytes
// without a JSON round-trip that could normalise unicode escapes and break HMAC.
import type { IncomingMessage } from "http";
const rawBodyStore = new WeakMap<IncomingMessage, string>();

async function main(): Promise<void> {
  console.log("Starting preview webhook server...");

  const config = loadConfig();
  const tokenProvider = createTokenProvider();

  const fastify = Fastify({
    logger: false,
    bodyLimit: 1_048_576, // 1MB
  });

  // Parse JSON but keep the original byte string for signature verification.
  // GitHub HMAC-SHA256 is computed over the exact bytes it sends; re-serialising
  // with JSON.stringify can differ (e.g. unicode escapes: \u003c vs <).
  fastify.addContentTypeParser(
    "application/json",
    { parseAs: "string" },
    (req, body, done) => {
      try {
        const raw = body as string;
        rawBodyStore.set(req.raw, raw);
        done(null, JSON.parse(raw));
      } catch (err) {
        done(err as Error, undefined);
      }
    }
  );

  fastify.get("/health", async () => {
    return { status: "ok", uptime: process.uptime() };
  });

  registerInternalTokenRoute(fastify, { tokenProvider, allowedRepos: config.allowedRepos });

  fastify.post("/webhook/github", async (request, reply) => {
    const eventType = request.headers["x-github-event"];
    const signature = request.headers["x-hub-signature-256"] as
      | string
      | undefined;

    // Verify webhook signature using the original bytes (not re-serialised JSON)
    const rawBody = rawBodyStore.get(request.raw) ?? JSON.stringify(request.body);
    if (!verifySignature(rawBody, signature, config.githubWebhookSecret)) {
      console.warn("[webhook] Invalid signature");
      return reply.code(401).send({ error: "Invalid signature" });
    }

    // Only handle pull_request events
    if (eventType !== "pull_request") {
      return reply.code(200).send({ status: "ignored", event: eventType });
    }

    const event = parsePREvent(request.body);
    if (!event) {
      return reply.code(400).send({ error: "Invalid pull_request payload" });
    }

    const repo = event.repository.full_name;
    const repoName = event.repository.name;
    const prNumber = event.number;
    const branch = event.pull_request.head.ref;
    const mapKey = `${repo}#${prNumber}`;

    // Check repo allowlist
    if (
      config.allowedRepos.length > 0 &&
      !config.allowedRepos.includes(repo)
    ) {
      console.log(`[webhook] Repo ${repo} not in allowlist, ignoring`);
      return reply.code(200).send({ status: "ignored", reason: "not_allowed" });
    }

    console.log(
      `[webhook] PR #${prNumber} ${event.action} on ${repo} (branch: ${branch})`
    );

    // Respond 202 immediately, process in background
    void reply.code(202).send({ status: "accepted" });

    // Decide when the task runs, not now: an earlier event for this PR may
    // still be creating or destroying its preview.
    queue.run(mapKey, async () => {
      // slugByPR is empty after a restart. Don't assume the default slug is
      // ours: slugs are truncated, so another repo's PR can have the same one.
      let existing = slugByPR.get(mapKey) ?? null;
      if (!existing) {
        existing = await findPreviewSlug(repo, branch, prToSlug(repoName, prNumber));
        if (existing) slugByPR.set(mapKey, existing);
      }
      const action = planAction(event, existing !== null);
      if (action === "ignore") {
        console.log(`[webhook] Nothing to do for ${repo}#${prNumber} ${event.action}`);
        return;
      }

      switch (action) {
        case "create": {
          // Query actual containers — the in-memory set may be stale after restarts
          const liveSlugs = await listActiveSlugs();
          const slug = resolveUniqueSlug(
            repoName,
            prNumber,
            new Set([...activePreviews, ...liveSlugs])
          );
          if (!slug) {
            console.error(`[webhook] Could not resolve slug for ${repo}#${prNumber}, skipping`);
            return;
          }
          // Record before building so a failed create can still be torn down
          // by removing the label or closing the PR.
          activePreviews.add(slug);
          slugByPR.set(mapKey, slug);
          await createPreview(repo, branch, slug);
          const url = `https://${slug}.${config.previewDomain}`;
          const meta = await readPreviewMeta(slug);
          const extraUrls = (meta?.extraHosts ?? []).map(
            (h) => `https://${h.prefix}-${slug}.${config.previewDomain}`
          );
          await addPreviewLinkToPR(repo, prNumber, url, tokenProvider, extraUrls);
          break;
        }
        case "update":
          await updatePreview(existing!);
          break;
        case "ensure-link":
          await ensurePreviewLinkOnPR(repo, prNumber, existing!, config.previewDomain, tokenProvider);
          break;
        case "destroy":
          activePreviews.delete(existing!);
          slugByPR.delete(mapKey);
          await destroyPreview(existing!);
          break;
      }
    }).catch((error) => {
      console.error(`[webhook] Error processing PR #${prNumber} ${event.action}:`, error);
    });
  });

  // Populate active previews from existing containers on startup
  const existingSlugs = await listActiveSlugs();
  for (const slug of existingSlugs) {
    activePreviews.add(slug);
  }
  if (existingSlugs.length > 0) {
    console.log(`[preview] Loaded ${existingSlugs.length} active previews: ${existingSlugs.join(", ")}`);
  }

  await fastify.listen({ port: config.port, host: "0.0.0.0" });
  console.log(`Webhook server listening on http://0.0.0.0:${config.port}`);

  // Loopback only: Caddy is its one client, and the slug header it trusts
  // must not be reachable from the internet or from preview containers.
  const wakeServer = createWakeServer(new Waker({ wake: wakePreview }));
  await wakeServer.listen({ port: config.wakePort, host: "127.0.0.1" });
  console.log(`Waker listening on http://127.0.0.1:${config.wakePort}`);

  // Graceful shutdown
  const shutdown = async () => {
    console.log("Shutting down...");
    await Promise.all([fastify.close(), wakeServer.close()]);
    process.exit(0);
  };
  process.on("SIGTERM", shutdown);
  process.on("SIGINT", shutdown);

  console.log("Preview webhook ready!");
}

main().catch((err) => {
  console.error("Fatal error:", err);
  process.exit(1);
});
