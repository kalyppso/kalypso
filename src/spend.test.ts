import { describe, expect, it } from "vitest";
import { costPerTask, whyCostly } from "./views/Budget";
import type { Task } from "./bindings/Task";
import type { UsageRun } from "./bindings/UsageRun";

const task = (status: string, cost_usd: number, finished_at: string | null) => ({ status, cost_usd, finished_at }) as Task;

describe("costPerTask", () => {
  it("divides what ended tasks cost, failed ones included, by the tasks done in the window", () => {
    const now = Date.parse("2026-12-30T12:00:00Z");
    const tasks = [
      task("done", 1, "2026-12-29 10:00:00"),
      task("done", 2, "2026-12-20 10:00:00"),
      task("failed", 3, "2026-12-28 10:00:00"),
      task("done", 50, "2026-10-01 10:00:00"),
      task("running", 9, null),
    ];
    expect(costPerTask(tasks, 30, now)).toEqual({ done: 2, failed: 1, perTask: 3 });
    expect(costPerTask([task("failed", 3, "2026-12-28 10:00:00")], 30, now).perTask).toBeNull();
  });
});

describe("whyCostly", () => {
  it("names the context size, retries and loop guard stops", () => {
    const run = { context_max: 182_000, loop_stops: 2, totals: { requests: 40, errors: 1 } } as UsageRun;
    expect(whyCostly(run)).toEqual(["40 requests", "context up to 182k tokens", "1 failed request retried", "paused 2 times by the loop guard"]);
    expect(whyCostly({ ...run, loop_stops: 0, totals: { ...run.totals, errors: 0 } })).toEqual(["40 requests", "context up to 182k tokens"]);
  });
});
