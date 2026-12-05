import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { IdeasPage } from "../../src/features/capture/ideas-page";
import { captureClient, type Idea } from "../../src/features/capture/capture-client";
import { tauriWorkbenchClient } from "../../src/features/home/workbench-client";

const generation = "60000000-0000-4000-8000-000000000001";
const original: Idea = {
  id: "60000000-0000-4000-8000-000000000002",
  title: "独立原想法",
  notes: "",
  tags: [],
  status: "inbox",
  preArchiveStatus: null,
  version: 1,
  createdAt: "2026-09-27T00:00:00Z",
  updatedAt: "2026-09-27T00:00:00Z",
  trashedAt: null,
  conversion: null,
};
let rows: Idea[];
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
  rows = [original];
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  vi.spyOn(tauriWorkbenchClient, "bootstrap").mockResolvedValue({
    storeGeneration: generation,
    references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
    home: { groups: [], readBoundary: 1 },
  });
  vi.spyOn(captureClient, "listIdeas").mockImplementation(async () => ({
    ideas: rows,
    readBoundary: 1,
    collectionVersion: 1,
    storeGeneration: generation,
  }));
  vi.spyOn(captureClient, "operation").mockResolvedValue(null);
  vi.spyOn(captureClient, "updateIdea").mockResolvedValue({});
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("clicking the refreshed same-ID card cannot advance a dirty editor's base", async () => {
  render(<IdeasPage />);
  fireEvent.click(await screen.findByRole("button", { name: /独立原想法/ }));
  fireEvent.change(screen.getByLabelText("标题"), { target: { value: "独立本地草稿" } });
  rows = [{ ...original, title: "独立外部版本", version: 2 }];
  fireEvent.focus(window);
  fireEvent.click(await screen.findByRole("button", { name: /独立外部版本/ }));
  await act(async () => {});
  expect(screen.getByLabelText("标题")).toHaveValue("独立本地草稿");
  fireEvent.click(screen.getByRole("button", { name: "保存修改" }));
  await waitFor(() => expect(captureClient.updateIdea).toHaveBeenCalled());
  expect(vi.mocked(captureClient.updateIdea).mock.calls[0]).toEqual([
    generation,
    expect.objectContaining({ version: 1 }),
    expect.objectContaining({ title: "独立本地草稿" }),
    expect.any(String),
  ]);
});

it("a mixed-generation list cannot replace last-good rows, then retry recovers", async () => {
  render(<IdeasPage />);
  await screen.findByRole("button", { name: /独立原想法/ });
  vi.mocked(captureClient.listIdeas).mockResolvedValueOnce({
    ideas: [{ ...original, title: "禁止混代结果" }],
    readBoundary: 2,
    collectionVersion: 2,
    storeGeneration: "different-generation",
  });
  fireEvent.focus(window);
  await screen.findByText(/刷新失败，已保留当前内容/);
  expect(screen.queryByRole("button", { name: /禁止混代结果/ })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: /独立原想法/ })).toBeVisible();
  rows = [{ ...original, title: "独立恢复结果" }];
  fireEvent.click(screen.getByRole("button", { name: "重试刷新想法" }));
  await screen.findByRole("button", { name: /独立恢复结果/ });
  expect(screen.queryByText(/刷新失败，已保留当前内容/)).not.toBeInTheDocument();
});

it("old in-flight query cannot publish after A to B to A intent changes", async () => {
  let release!: (value: Awaited<ReturnType<typeof captureClient.listIdeas>>) => void;
  render(<IdeasPage />);
  await screen.findByRole("button", { name: /独立原想法/ });
  vi.mocked(captureClient.listIdeas).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        release = resolve;
      }),
  );
  fireEvent.change(screen.getByLabelText("搜索想法"), { target: { value: "A" } });
  await waitFor(() => expect(release).toBeTypeOf("function"));
  fireEvent.change(screen.getByLabelText("搜索想法"), { target: { value: "B" } });
  fireEvent.change(screen.getByLabelText("搜索想法"), { target: { value: "A" } });
  rows = [{ ...original, title: "独立最终A" }];
  await act(async () =>
    release({
      ideas: [{ ...original, title: "禁止旧A" }],
      readBoundary: 9,
      collectionVersion: 9,
      storeGeneration: generation,
    }),
  );
  await screen.findByRole("button", { name: /独立最终A/ });
  expect(screen.queryByRole("button", { name: /禁止旧A/ })).not.toBeInTheDocument();
  expect(screen.getByLabelText("搜索想法")).toHaveValue("A");
});
