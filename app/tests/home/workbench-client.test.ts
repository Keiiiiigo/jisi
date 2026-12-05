import { describe, expect, it } from "vitest";
import { validateTaskWriteSnapshot } from "../../src/features/home/workbench-client";

describe("validateTaskWriteSnapshot", () => {
  it("接受 Tauri camelCase 权威快照", () => {
    const snapshot = {
      task: {
        id: "30000000-0000-4000-8000-000000000001",
        title: "shape",
        status: "todo",
        priority: "normal",
        timePlan: { kind: "unscheduled", date: null },
        nextAction: null,
        projectId: null,
        areaId: null,
        taskTypeId: null,
      },
      version: 2,
    };
    expect(validateTaskWriteSnapshot(snapshot)).toEqual(snapshot);
  });

  it("拒绝旧 snake_case 快照并返回可恢复边界错误", () => {
    expect(() =>
      validateTaskWriteSnapshot({
        task: {
          id: "30000000-0000-4000-8000-000000000001",
          title: "legacy",
          status: "todo",
          priority: "normal",
          time_plan: { kind: "unscheduled", date: null },
          next_action: null,
          project_id: null,
          area_id: null,
          task_type_id: null,
        },
        version: 2,
      }),
    ).toThrow();
  });
});
