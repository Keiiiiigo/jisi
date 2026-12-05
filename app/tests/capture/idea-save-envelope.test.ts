import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { captureClient } from "../../src/features/capture/capture-client";

describe("想法保存稳定身份 Tauri 信封", () => {
  beforeEach(() => {
    invoke.mockReset();
    invoke.mockResolvedValue({ outcome: "committed" });
  });

  it("普通创建重试逐字段复用 operationId 与 ideaId", async () => {
    const binding = {
      operationId: "10000000-0000-4000-8000-000000000001",
      ideaId: "10000000-0000-4000-8000-000000000002",
    };
    const payload = { title: "稳定创建", notes: "", tags: [] };
    await captureClient.createIdea("generation", payload, binding);
    await captureClient.createIdea("generation", payload, binding);
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke.mock.calls[0]).toEqual(invoke.mock.calls[1]);
    expect(invoke).toHaveBeenCalledWith("create_idea", {
      args: {
        context: { storeGeneration: "generation", operationId: binding.operationId },
        ideaId: binding.ideaId,
        version: null,
        payload,
      },
    });
  });

  it("带图创建和详情编辑复用冻结身份且不传原图/base64", async () => {
    const image = {
      assetDigest: "a".repeat(64),
      objectKey: `${"a".repeat(64)}.png`,
      mimeType: "image/png" as const,
      byteLength: 12,
      width: 2,
      height: 2,
    };
    const binding = {
      operationId: "20000000-0000-4000-8000-000000000001",
      ideaId: "20000000-0000-4000-8000-000000000002",
      attachmentId: "20000000-0000-4000-8000-000000000003",
    };
    await captureClient.createIdeaWithImage("generation", { title: "截图", notes: "", tags: [] }, image, binding);
    const encoded = JSON.stringify(invoke.mock.calls[0]);
    expect(encoded).toContain(binding.operationId);
    expect(encoded).toContain(binding.ideaId);
    expect(encoded).toContain(binding.attachmentId);
    expect(encoded).not.toContain("dataBase64");

    const target = {
      id: binding.ideaId,
      title: "旧",
      notes: "",
      tags: [],
      status: "inbox" as const,
      preArchiveStatus: null,
      version: 1,
      createdAt: "now",
      updatedAt: "now",
      trashedAt: null,
      conversion: null,
    };
    await captureClient.updateIdea("generation", target, { title: "新", notes: "正文", tags: [] }, binding.operationId);
    expect(invoke.mock.calls[1][1].args.context.operationId).toBe(binding.operationId);
  });
});
