import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { findPreviewSlug, parseTrackingFile, prToSlug } from "../src/preview.js";

test("reads repo and branch from a preview tracking file", () => {
  assert.deepEqual(parseTrackingFile("3 10.100.0.5 10.100.0.6 org/app feature/x\n"), {
    repo: "org/app",
    branch: "feature/x",
  });
});

test("a tracking file without repo and branch has no owner", () => {
  assert.equal(parseTrackingFile("3 10.100.0.5 10.100.0.6\n"), null);
  assert.equal(parseTrackingFile(""), null);
});

test("different repos can share a default slug", () => {
  assert.equal(prToSlug("tekton-dashboard", 42), prToSlug("tekton-docs", 42));
});

function previewDir(files: Record<string, string>): string {
  const dir = mkdtempSync(join(tmpdir(), "preview-deploys-"));
  for (const [name, content] of Object.entries(files)) writeFileSync(join(dir, name), content);
  return dir;
}

test("does not adopt another repo's preview that has this PR's default slug", async () => {
  const slug = prToSlug("tekton-docs", 42);
  const dir = previewDir({ [slug]: "1 10.100.0.1 10.100.0.2 org/tekton-dashboard main-fix\n" });
  assert.equal(await findPreviewSlug("org/tekton-docs", "docs-fix", slug, dir), null);
});

test("finds this PR's preview under a rehashed slug", async () => {
  const dir = previewDir({
    "tekton-d-42": "1 10.100.0.1 10.100.0.2 org/tekton-dashboard main-fix\n",
    "3fa9c01b2de": "2 10.100.0.3 10.100.0.4 org/tekton-docs docs-fix\n",
    "3fa9c01b2de.meta": "{}",
  });
  assert.equal(await findPreviewSlug("org/tekton-docs", "docs-fix", "tekton-d-42", dir), "3fa9c01b2de");
});

test("prefers the default slug when two previews share repo and branch", async () => {
  const line = "1 10.100.0.1 10.100.0.2 org/app shared\n";
  const dir = previewDir({ "app-7": line, "app-9": line });
  mkdirSync(join(dir, "some-subdir"));
  assert.equal(await findPreviewSlug("org/app", "shared", "app-9", dir), "app-9");
  assert.equal(await findPreviewSlug("org/app", "shared", "app-7", dir), "app-7");
});

test("a missing preview directory means no preview", async () => {
  assert.equal(await findPreviewSlug("org/app", "x", "app-1", "/nonexistent/preview-deploys"), null);
});
