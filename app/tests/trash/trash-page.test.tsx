import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TrashPage, trashedWhen } from "../../src/features/trash/trash-page";
import { trashClient } from "../../src/features/trash/trash-client";

const project = { id: "71000000-0000-4000-8000-000000000001", name: "源项目", version: 3, archived: false };
const target = { id: "71000000-0000-4000-8000-000000000002", name: "目标项目", version: 2, archived: false };
const preview = {
  previewToken: "digest",
  readBoundary: 8,
  projectId: project.id,
  projectVersion: 3,
  originalLifecycle: "active" as const,
  preTrashSortOrder: 1,
  projectsRevision: 4,
  targetProjectId: target.id,
  targetProjectVersion: 2,
  taskSetCount: 5,
  taskSetDigest: "tasks",
  taskCounts: { todo: 1, inProgress: 1, completed: 1, archived: 1, needsRepair: 1, trashedTotal: 1 },
  impact: { taskProjectAssignmentChanges: 5, taskMigrationReversible: false as const },
};

type ListItem = { rootKind: string; [key: string]: unknown };
/** 按筛选返回：「全部」给全部，单类只给这一类。 */
function listByFilter(items: ListItem[]) {
  return async (filter: string) => ({
    items: (filter === "all" ? items : items.filter((item) => item.rootKind === filter)) as never,
    readBoundary: 8,
    trashRevision: 8,
    nextCursor: null,
  });
}
afterEach(() => vi.restoreAllMocks());
describe("unified trash UI", () => {
  it("lists all root kinds and restores the same stable id", async () => {
    vi.spyOn(trashClient, "bootstrap").mockResolvedValue({
      storeGeneration: "g",
      projects: [project, target],
      projectsRevision: 4,
    });
    vi.spyOn(trashClient, "list").mockResolvedValue({
      items: [
        {
          rootKind: "task",
          id: "t",
          title: "已移除任务",
          version: 2,
          trashedAt: "2026-09-04T00:00:00Z",
          isCurrent: false,
          status: "todo",
        },
      ],
      readBoundary: 8,
      trashRevision: 8,
      nextCursor: null,
    });
    const restore = vi.spyOn(trashClient, "restore").mockResolvedValue({
      operationId: "o",
      outcome: "committed",
      rootKind: "task",
      rootId: "t",
      objectVersion: 3,
      errorCode: null,
    });
    render(<TrashPage />);
    expect(await screen.findByText("已移除任务")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "恢复" }));
    await waitFor(() => expect(restore).toHaveBeenCalledWith("g", expect.objectContaining({ id: "t" }), 4));
  });
  it("只给有内容的类型筛选按钮；不再有「把项目移入回收站」", async () => {
    vi.spyOn(trashClient, "bootstrap").mockResolvedValue({
      storeGeneration: "g",
      projects: [project],
      projectsRevision: 4,
    });
    const idea = (id: string) => ({
      rootKind: "idea",
      id,
      title: `想法 ${id}`,
      version: 2,
      trashedAt: "2026-09-04T00:00:00Z",
    });
    vi.spyOn(trashClient, "list").mockImplementation(listByFilter([idea("a"), idea("b")]));
    render(<TrashPage />);
    expect(await screen.findByText("想法 a")).toBeVisible();
    await waitFor(() => expect(trashClient.list).toHaveBeenCalledWith("knowledge_card"));
    expect(screen.queryByRole("group", { name: "回收站筛选" })).not.toBeInTheDocument();
    expect(screen.queryByText("把项目移入回收站")).not.toBeInTheDocument();
  });

  it("两种以上类型时只列出现的类型；按每类单独判断，不看展示页", async () => {
    vi.spyOn(trashClient, "bootstrap").mockResolvedValue({ storeGeneration: "g", projects: [], projectsRevision: 4 });
    const task = {
      rootKind: "task",
      id: "t",
      title: "一条任务",
      version: 2,
      trashedAt: "2026-09-04T00:00:00Z",
      isCurrent: false,
      status: "todo",
    };
    const card = {
      rootKind: "knowledge_card",
      id: "k",
      title: "很早的知识卡",
      version: 2,
      trashedAt: "2026-01-04T00:00:00Z",
    };
    // 「全部」第一页只有任务，知识卡在更后面的页。
    vi.spyOn(trashClient, "list").mockImplementation(async (filter: string) => ({
      items: (filter === "all" || filter === "task" ? [task] : filter === "knowledge_card" ? [card] : []) as never,
      readBoundary: 8,
      trashRevision: 8,
      nextCursor: filter === "all" ? "more" : null,
    }));
    render(<TrashPage />);
    await screen.findByText("一条任务");
    const group = await screen.findByRole("group", { name: "回收站筛选" });
    const labels = Array.from(group.querySelectorAll("button")).map((button) => button.textContent);
    expect(labels).toEqual(["全部", "任务", "知识卡"]);
  });

  it("恢复成功后刷新失败，只说刷新的事，不把恢复改报成失败", async () => {
    vi.spyOn(trashClient, "bootstrap")
      .mockResolvedValueOnce({ storeGeneration: "g", projects: [], projectsRevision: 4 })
      .mockRejectedValue({ code: "storage_unavailable", detail: "x" });
    const idea = { rootKind: "idea", id: "i", title: "一条想法", version: 2, trashedAt: "2026-09-04T00:00:00Z" };
    vi.spyOn(trashClient, "list").mockImplementation(listByFilter([idea]));
    vi.spyOn(trashClient, "restore").mockResolvedValue({
      operationId: "o",
      outcome: "committed",
      rootKind: "idea",
      rootId: "i",
      objectVersion: 3,
      errorCode: null,
    });
    render(<TrashPage />);
    fireEvent.click(await screen.findByRole("button", { name: "恢复" }));
    expect(await screen.findByText("已恢复想法“一条想法”，但列表没能刷新，回到窗口时会再刷新。")).toBeVisible();
  });

  it("删除时间按远近写：今天几点 / 昨天 / 几天前 / 几月几日 / 跨年带年份", () => {
    const now = new Date(2026, 10, 30, 18, 0);
    expect(trashedWhen(new Date(2026, 10, 30, 9, 5).toISOString(), now)).toBe("今天 09:05 ");
    expect(trashedWhen(new Date(2026, 10, 29, 23, 59).toISOString(), now)).toBe("昨天");
    expect(trashedWhen(new Date(2026, 10, 27, 12).toISOString(), now)).toBe("3 天前");
    expect(trashedWhen(new Date(2026, 9, 11, 12).toISOString(), now)).toBe("10月11日");
    expect(trashedWhen(new Date(2025, 9, 11, 12).toISOString(), now)).toBe("2025年10月11日");
    // 系统时间回拨：删除时间落在「明天」时写实际日期，不写「今天」。
    expect(trashedWhen(new Date(2026, 11, 1, 9).toISOString(), now)).toBe("2026年12月1日");
  });

  it("resyncs from the first page when a cursor boundary is stale", async () => {
    vi.spyOn(trashClient, "bootstrap").mockResolvedValue({ storeGeneration: "g", projects: [], projectsRevision: 4 });
    let allCalls = 0;
    const list = vi.spyOn(trashClient, "list").mockImplementation(async (filter: string, cursor?: string | null) => {
      if (filter !== "all") return { items: [], readBoundary: 8, trashRevision: 8, nextCursor: null };
      if (cursor) throw { code: "resync_required", detail: "changed" };
      allCalls += 1;
      return allCalls === 1
        ? {
            items: [
              { rootKind: "task", id: "t1", title: "第一页", version: 2, trashedAt: "2026-09-04T00:00:00Z" },
            ] as never,
            readBoundary: 8,
            trashRevision: 8,
            nextCursor: "cursor",
          }
        : {
            items: [
              { rootKind: "idea", id: "i1", title: "刷新后", version: 2, trashedAt: "2026-09-04T00:01:00Z" },
            ] as never,
            readBoundary: 9,
            trashRevision: 9,
            nextCursor: null,
          };
    });
    render(<TrashPage />);
    fireEvent.click(await screen.findByRole("button", { name: "加载更多" }));
    expect(await screen.findByText("刷新后")).toBeVisible();
    expect(screen.getByText("回收站在翻页期间发生变化，已从头刷新。")).toBeVisible();
    expect(list).toHaveBeenCalledWith("all", "cursor");
  });
});
