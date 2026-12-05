import { describe, expect, it } from "vitest";
import { compareTasks, groupTasks, unfinishedUniqueTasks } from "../../src/features/home/group-tasks";
import { sampleTasks } from "../../src/features/home/sample-tasks";
import type { HomeTask, PrimaryDimension, SortDimension } from "../../src/features/home/types";

const primaryDimensions: PrimaryDimension[] = ["project", "area", "task-type"];
const sortDimensions: SortDimension[] = ["priority", "due-date"];
const idsFromGroups = (primary: PrimaryDimension, sort: SortDimension) =>
  groupTasks(sampleTasks, primary, sort)
    .flatMap((group) => group.tasks)
    .map((task) => task.id);

describe("groupTasks", () => {
  it.each(primaryDimensions.flatMap((primary) => sortDimensions.map((sort) => [primary, sort] as const)))(
    "keeps every unfinished task exactly once for %s × %s",
    (primary, sort) => {
      const expectedIds = unfinishedUniqueTasks(sampleTasks)
        .map((task) => task.id)
        .sort();
      const groupedIds = idsFromGroups(primary, sort).sort();
      expect(groupedIds).toEqual(expectedIds);
      expect(groupedIds).toHaveLength(18);
      expect(new Set(groupedIds).size).toBe(18);
    },
  );

  it("excludes finished tasks and deduplicates stable IDs", () => {
    const ids = groupTasks([...sampleTasks, sampleTasks[0]], "project", "priority")
      .flatMap((group) => group.tasks)
      .map((task) => task.id);
    expect(ids).not.toContain("task-019");
    expect(ids).not.toContain("task-020");
    expect(ids.filter((id) => id === "task-001")).toHaveLength(1);
  });

  it("keeps project order and different tasks with the same title", () => {
    const groups = groupTasks(sampleTasks, "project", "priority");
    expect(groups.map((group) => group.label)).toEqual(["集思", "AI 内容创作", "AI 学习计划"]);
    expect(groups.map((group) => group.tasks.length)).toEqual([7, 6, 5]);
    expect(idsFromGroups("project", "priority")).toContain("task-010");
    expect(idsFromGroups("project", "priority")).toContain("task-012");
  });

  it("sorts a whole group by priority with due date and stable fallbacks", () => {
    const workbench = groupTasks(sampleTasks, "project", "priority")[0];
    expect(workbench.tasks.map((task) => task.id)).toEqual([
      "task-001",
      "task-003",
      "task-002",
      "task-007",
      "task-004",
      "task-005",
      "task-006",
    ]);
  });

  it("sorts a whole group by due date and leaves no-date tasks after valid dates", () => {
    const workbench = groupTasks(sampleTasks, "project", "due-date")[0];
    expect(workbench.tasks.map((task) => task.id)).toEqual([
      "task-001",
      "task-003",
      "task-007",
      "task-002",
      "task-004",
      "task-006",
      "task-005",
    ]);
  });

  it("puts missing priority and invalid dates in their specified repair layers", () => {
    const base = sampleTasks[0];
    const tasks: HomeTask[] = [
      { ...base, id: "valid", priority: "low", dueDate: "2026-09-01", createdAt: "2026-01-03" },
      { ...base, id: "no-date", priority: "low", dueDate: null, createdAt: "2026-01-02" },
      { ...base, id: "bad-date", priority: "low", dueDate: "2026-02-31", createdAt: "2026-01-01" },
      { ...base, id: "bad-priority", priority: null, dueDate: "2026-08-20", createdAt: "2026-01-04" },
    ];
    expect([...tasks].sort((a, b) => compareTasks(a, b, "due-date")).map((task) => task.id)).toEqual([
      "bad-priority",
      "valid",
      "no-date",
      "bad-date",
    ]);
    expect([...tasks].sort((a, b) => compareTasks(a, b, "priority")).at(-1)?.id).toBe("bad-priority");
  });
});
