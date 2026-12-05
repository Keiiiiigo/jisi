import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { ExportPage } from "../../src/features/export/export-page";
import type { ExportClient, PortableExportResult } from "../../src/features/export/export-client";

const result: PortableExportResult = {
  operationId: "operation-1",
  outcome: "committed",
  exportId: "export-1",
  format: "json",
  storeGeneration: "generation-1",
  snapshotBoundary: 42,
  artifactDigest: "0123456789abcdef0123456789abcdef",
  files: [{ name: "export.json", mediaType: "application/json", bytes: 18, sha256: "abcdef0123456789" }],
  draftSummary: {
    taskDetail: { editing: 1, pending: 0, reconcileRequired: 0, total: 1 },
    knowledge: { editing: 0, pending: 0, reconcileRequired: 0, total: 0 },
    capture: { editing: 0, pending: 0, reconcileRequired: 0, total: 0 },
  },
  replayed: false,
  warning: "不可用于备份恢复",
};

describe("数据与导出页面", () => {
  it("嵌在设置里时只占一行，点「导出…」才展开格式", async () => {
    const client: ExportClient = {
      create: vi.fn().mockResolvedValue(result),
      read: vi.fn(),
      saveCopy: vi.fn().mockResolvedValue({ outcome: "cancelled" }),
    };
    render(<ExportPage embedded client={client} loadStoreGeneration={() => Promise.resolve("generation-1")} />);
    expect(screen.getByRole("heading", { name: "导出" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "导出 JSON…" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "导出…" }));
    fireEvent.click(await screen.findByRole("button", { name: "导出 JSON…" }));
    await waitFor(() => expect(client.create).toHaveBeenCalledWith("generation-1", "json"));
    expect(await screen.findByRole("heading", { name: "JSON 导出完成" })).toBeVisible();
    // 收起就真的收起（按钮文字和展开状态一致），结果留着，再展开还在。
    fireEvent.click(screen.getByRole("button", { name: "收起" }));
    expect(screen.queryByRole("heading", { name: "JSON 导出完成" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "导出…" })).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(screen.getByRole("button", { name: "导出…" }));
    expect(screen.getByRole("heading", { name: "JSON 导出完成" })).toBeVisible();
  });

  it("只在权威 generation 就绪后创建导出并展示已验证结果", async () => {
    const client: ExportClient = {
      create: vi.fn().mockResolvedValue(result),
      read: vi.fn(),
      saveCopy: vi.fn().mockResolvedValue({ outcome: "cancelled" }),
    };
    render(<ExportPage client={client} loadStoreGeneration={() => Promise.resolve("generation-1")} />);

    const button = await screen.findByRole("button", { name: "导出 JSON…" });
    fireEvent.click(button);

    await waitFor(() => expect(client.create).toHaveBeenCalledWith("generation-1", "json"));
    expect(await screen.findByRole("heading", { name: "JSON 导出完成" })).toBeVisible();
    // Exporting goes straight to "save as"; cancelling leaves a way to save again.
    await waitFor(() => expect(client.saveCopy).toHaveBeenCalledWith("export-1"));
    expect(await screen.findByRole("status")).toHaveTextContent("已取消保存");
    expect(screen.getByRole("button", { name: "保存到…" })).toBeEnabled();
    expect(screen.queryByText("export-1")).not.toBeInTheDocument();
    expect(screen.queryByText(/SHA-256/)).not.toBeInTheDocument();
    expect(screen.getByText(/1 处修改还没保存/)).toBeVisible();
  });

  it("创建失败时保留三个真入口并显示明确错误", async () => {
    const client: ExportClient = {
      create: vi.fn().mockRejectedValue({ code: "storage_unavailable", detail: "磁盘不可写" }),
      read: vi.fn(),
      saveCopy: vi.fn(),
    };
    render(<ExportPage client={client} loadStoreGeneration={() => Promise.resolve("generation-1")} />);

    fireEvent.click(await screen.findByRole("button", { name: "导出 CSV…" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("没能导出：本地存储暂时不可用"));
    expect(screen.getByRole("button", { name: "导出 JSON…" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "导出 Markdown…" })).toBeEnabled();
  });

  it("通过权威文件读取命令预览导出内容", async () => {
    const client: ExportClient = {
      create: vi.fn().mockResolvedValue(result),
      read: vi.fn().mockResolvedValue({
        exportId: "export-1",
        fileKey: "export.json",
        cursor: 0,
        dataBase64: btoa('{"verified":true}'),
        nextCursor: null,
        eof: true,
        fileSha256: "abcdef0123456789",
      }),
      saveCopy: vi.fn().mockResolvedValue({ outcome: "cancelled" }),
    };
    render(<ExportPage client={client} loadStoreGeneration={() => Promise.resolve("generation-1")} />);

    fireEvent.click(await screen.findByRole("button", { name: "导出 JSON…" }));
    fireEvent.click(await screen.findByRole("button", { name: "预览内容" }));

    await waitFor(() => expect(client.read).toHaveBeenCalledWith("export-1", "export.json"));
    expect(await screen.findByText('{"verified":true}')).toBeVisible();
  });

  it("导出后直接打开保存面板，只在真实保存命令返回后报告结果", async () => {
    const client: ExportClient = {
      create: vi.fn().mockResolvedValue(result),
      read: vi.fn(),
      saveCopy: vi.fn().mockResolvedValue({
        operationId: "save-1",
        exportId: "export-1",
        mode: "create",
        outcome: "committed",
        artifactDigest: result.artifactDigest,
        fileCount: 2,
        targetMutationCount: 1,
      }),
    };
    render(<ExportPage client={client} loadStoreGeneration={() => Promise.resolve("generation-1")} />);
    fireEvent.click(await screen.findByRole("button", { name: "导出 JSON…" }));
    await waitFor(() => expect(client.saveCopy).toHaveBeenCalledWith("export-1"));
    expect(await screen.findByRole("status")).toHaveTextContent("已保存 2 个文件");
    expect(client.saveCopy).toHaveBeenCalledTimes(1);
  });
});
