import type { PullRequestEvent } from "./github.js";

export type PreviewAction = "create" | "update" | "destroy" | "ensure-link" | "ignore";

// Every open PR gets a preview. Idle previews sleep, so an unvisited one costs
// no memory.
export function planAction(event: PullRequestEvent, hasPreview: boolean): PreviewAction {
  switch (event.action) {
    case "opened":
    case "reopened":
      return hasPreview ? "ignore" : "create";
    case "synchronize":
      // A PR opened while previews needed a label has none: its next push builds it.
      if (hasPreview) return "update";
      return event.pull_request.state === "open" ? "create" : "ignore";
    case "edited":
      return hasPreview ? "ensure-link" : "ignore";
    case "closed":
      return hasPreview ? "destroy" : "ignore";
    default:
      return "ignore";
  }
}

// Runs tasks one at a time per key, in arrival order. GitHub can send `opened`
// and `synchronize` for the same PR back to back; serialising lets the second
// see the preview the first created instead of building it twice.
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
