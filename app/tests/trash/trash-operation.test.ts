import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { getTrashOperation, moveRootToTrash } from "../../src/features/trash/trash-operation";

describe("trash operation client", () => {
  beforeEach(() => invoke.mockReset());

  it.each(["task", "knowledge_card"] as const)("%s 只发送 camelCase 权威信封", async (rootKind) => {
    invoke.mockResolvedValue({ outcome: "committed" });
    await moveRootToTrash("generation", "operation", { rootKind, rootId: "root", objectVersion: 7 });
    expect(invoke).toHaveBeenCalledWith("move_to_trash_v1", {
      context: { operationId: "operation", storeGeneration: "generation", actor: "local-ui" },
      request: { rootKind, id: "root", objectVersion: 7 },
    });
    expect(JSON.stringify(invoke.mock.calls[0])).not.toMatch(/operation_id|store_generation|root_kind|object_version/);
  });

  it("只用 operationId 查询原 receipt", async () => {
    invoke.mockResolvedValue(null);
    await getTrashOperation("operation");
    expect(invoke).toHaveBeenCalledWith("get_business_operation", { args: { operationId: "operation" } });
  });
});
