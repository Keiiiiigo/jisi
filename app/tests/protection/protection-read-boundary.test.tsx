import { render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ProtectionPage } from "../../src/features/protection/protection-page";
import type { ProtectionClient } from "../../src/features/protection/protection-client";
beforeEach(() => localStorage.clear());
it("empty and failed read cannot hide restore pause or dispatch restore/preview/mutation", async () => {
  const client = {
    overview: vi.fn().mockRejectedValue({ code: "storage_unavailable", detail: "review isolated read failure" }),
    schedulerStatus: vi.fn().mockRejectedValue({ code: "storage_unavailable" }),
    restore: vi.fn(),
    preview: vi.fn(),
    create: vi.fn(),
    delete: vi.fn(),
    updatePolicy: vi.fn(),
    verify: vi.fn(),
  } as unknown as ProtectionClient;
  render(<ProtectionPage client={client} />);
  await screen.findByText("读取失败：本地存储暂不可用，请稍后重试");
  for (const method of [
    client.restore,
    client.preview,
    client.create,
    client.delete,
    client.updatePolicy,
    client.verify,
  ])
    expect(method).not.toHaveBeenCalled();
});
