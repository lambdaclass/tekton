import type { PullRequestEvent } from "./github.js";

// Previews are opt-in: a PR gets one only while it carries this label.
export const PREVIEW_LABEL = "preview";

export type PreviewAction = "create" | "update" | "destroy" | "ensure-link" | "ignore";

// GitHub label names are unique regardless of case.
function isPreviewLabel(name: string | undefined): boolean {
  return name?.toLowerCase() === PREVIEW_LABEL;
}

function hasPreviewLabel(event: PullRequestEvent): boolean {
  return (event.pull_request.labels ?? []).some((l) => isPreviewLabel(l.name));
}

export function planAction(event: PullRequestEvent, hasPreview: boolean): PreviewAction {
  switch (event.action) {
    case "opened":
    case "reopened":
      return !hasPreview && hasPreviewLabel(event) ? "create" : "ignore";
    case "labeled":
      return !hasPreview && event.pull_request.state === "open" && isPreviewLabel(event.label?.name)
        ? "create"
        : "ignore";
    case "unlabeled":
      return hasPreview && isPreviewLabel(event.label?.name) ? "destroy" : "ignore";
    case "synchronize":
      return hasPreview ? "update" : "ignore";
    case "edited":
      return hasPreview ? "ensure-link" : "ignore";
    case "closed":
      return hasPreview ? "destroy" : "ignore";
    default:
      return "ignore";
  }
}

// Runs tasks one at a time per key, in arrival order. GitHub can send `opened`
// and `labeled` for the same PR back to back; serialising lets the second see
// the preview the first created instead of building it twice.
export class KeyedQueue {
  private tails = new Map<string, Promise<void>>();

  run(key: string, task: () => Promise<void>): Promise<void> {
    const result = (this.tails.get(key) ?? Promise.resolve()).then(task);
    const tail = result.catch(() => {});
    this.tails.set(key, tail);
    void tail.then(() => {
      if (this.tails.get(key) === tail) this.tails.delete(key);
    });
    return result;
  }
}
