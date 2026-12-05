import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { IdeasPage } from "../../src/features/capture/ideas-page";
import { captureClient, type Idea, type IdeaOpenHint } from "../../src/features/capture/capture-client";
import { tauriWorkbenchClient } from "../../src/features/home/workbench-client";
import { cancelProtectedLeave, registerLeaveProtection } from "../../src/features/editing/leave-protection";

const generation = "86000000-0000-4000-8000-000000000001";
const targetId = "86000000-0000-4000-8000-000000000002";
function idea(
  targetType: string,
  route: IdeaOpenHint["route"],
  availability: "active" | "archived" | "retired" | "trashed" | "missing",
): Idea {
  return {
    id: "86000000-0000-4000-8000-000000000003",
    title: "review converted source",
    notes: "",
    tags: [],
    status: "processed",
    preArchiveStatus: null,
    version: 2,
    createdAt: "2026-10-11T00:00:00Z",
    updatedAt: "2026-10-11T00:00:00Z",
    trashedAt: null,
    conversion: {
      id: "86000000-0000-4000-8000-000000000004",
      targetType,
      targetId,
      targetSnapshot: {
        title: "review target",
        lifecycle: availability,
        availability,
        openHint: availability === "active" || availability === "archived" ? { route, targetId } : null,
      },
    },
  };
}
function fixture(value: Idea) {
  vi.spyOn(tauriWorkbenchClient, "bootstrap").mockResolvedValue({
    storeGeneration: generation,
    references: { projects: [], areas: [], taskTypes: [], readBoundary: 2 },
    home: { groups: [], readBoundary: 2 },
  });
  vi.spyOn(captureClient, "listIdeas").mockResolvedValue({
    storeGeneration: generation,
    ideas: [value],
    readBoundary: 2,
    collectionVersion: 1,
  });
  vi.spyOn(captureClient, "getIdea").mockResolvedValue(value);
  const convert = vi.spyOn(captureClient, "convert");
  return convert;
}
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});
afterEach(() => {
  cancelProtectedLeave("navigate");
  vi.restoreAllMocks();
});

it.each([
  ["project", "projects.management", /^打开项目$/, "archived"],
  ["knowledge", "knowledge.editor", /^打开知识卡$/, "active"],
] as const)(
  "converted %s forwards authority route and exact ID, not task routing or a new conversion",
  async (type, route, buttonName, state) => {
    const convert = fixture(idea(type, route, state));
    const open = vi.fn();
    render(<IdeasPage onOpenTarget={open} />);
    fireEvent.click(await screen.findByRole("button", { name: /review converted source.*已处理/ }));
    fireEvent.click(await screen.findByRole("button", { name: buttonName }));
    await waitFor(() => expect(open).toHaveBeenCalledTimes(1));
    expect(open.mock.calls[0][0]).toEqual({
      requestId: expect.any(String),
      storeGeneration: generation,
      hint: { route, targetId },
    });
    expect(open.mock.calls[0][0].requestId).not.toBe("");
    expect(convert).not.toHaveBeenCalled();
  },
);

it.each(["retired", "trashed", "missing"] as const)(
  "%s target keeps source trace but has no fabricated open action",
  async (state) => {
    fixture(idea("project", "projects.management", state));
    const open = vi.fn();
    render(<IdeasPage onOpenTarget={open} />);
    fireEvent.click(await screen.findByRole("button", { name: /review converted source.*已处理/ }));
    const stateLabel = { retired: "已退出", trashed: "已移入回收站", missing: "目标不存在" }[state];
    expect(screen.getByText(new RegExp(`已转换为.*review target.*${stateLabel}`))).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^(打开任务|定位项目|打开项目|打开知识卡)$/ })).not.toBeInTheDocument();
    expect(open).not.toHaveBeenCalled();
  },
);

it("a protected navigation cancellation cannot dispatch target intent", async () => {
  fixture(idea("project", "projects.management", "active"));
  const open = vi.fn();
  render(<IdeasPage onOpenTarget={open} />);
  fireEvent.click(await screen.findByRole("button", { name: /review converted source.*已处理/ }));
  // Another real editor may protect the shared shell: use the public participant
  // protocol as a harness, and assert only the resulting target callback.
  const stop = registerLeaveProtection({
    id: "review-other-editor",
    shouldProtect: () => true,
    request: (_continue, reason) => {
      cancelProtectedLeave(reason);
    },
  });
  try {
    fireEvent.click(await screen.findByRole("button", { name: /^打开项目$/ }));
    expect(open).not.toHaveBeenCalled();
  } finally {
    stop();
  }
});
