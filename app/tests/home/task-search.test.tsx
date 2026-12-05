import { fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import { tauriWorkbenchClient, type PersistedTask } from "../../src/features/home/workbench-client";

/** 空的下一步行动在详情里收成「＋ 下一步行动」；需要编辑时先展开。 */
function nextActionField() {
  const add = screen.queryByRole("button", { name: "＋ 下一步行动" });
  if (add) fireEvent.click(add);
  return screen.getByLabelText("下一步行动") as HTMLInputElement;
}

const generation = "83000000-0000-4000-8000-000000000001";
const typeA = { id: "83000000-0000-4000-8000-000000000002", name: "review-type-A", sortOrder: 0, version: 1 };
const typeB = { id: "83000000-0000-4000-8000-000000000003", name: "review-type-B", sortOrder: 1, version: 1 };
const row = (
  id: string,
  title: string,
  nextAction: string,
  typeId: string,
  priority: "high" | "normal",
  status: "todo" | "in_progress" = "todo",
): PersistedTask => ({
  id,
  title,
  nextAction,
  taskTypeId: typeId,
  priority,
  status,
  timePlan: { kind: "unscheduled", date: null },
  projectId: null,
  areaId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-10-11T00:00:00Z",
});
const rows = [
  row("83000000-0000-4000-8000-000000000004", "review needle title", "unrelated", typeA.id, "normal"),
  row(
    "83000000-0000-4000-8000-000000000005",
    "review action match",
    "prefix needle suffix",
    typeA.id,
    "high",
    "in_progress",
  ),
  row("83000000-0000-4000-8000-000000000006", "review needle other", "unrelated", typeB.id, "high"),
];
function api() {
  const references = { projects: [], areas: [], taskTypes: [typeA, typeB], readBoundary: 1 };
  const home = { readBoundary: 1, groups: [{ key: "none", label: "无项目", archived: false, tasks: rows }] };
  return {
    ...tauriWorkbenchClient,
    bootstrap: vi.fn(async () => ({ storeGeneration: generation, references, home })),
    queryHome: vi.fn(async () => home),
    getTaskDetail: vi.fn(async (taskId: string) => ({
      taskId,
      version: 0,
      notes: "",
      links: [],
      draft: null,
      readBoundary: 1,
    })),
    createTask: vi.fn(async () => undefined),
  };
}
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});
const ids = () => screen.queryAllByTestId("task-row").map((element) => element.getAttribute("data-task-id"));

it("title and next-action substring intersect type filter without changing authority priority order or totals", async () => {
  const client = api();
  render(<ConnectedHomePage client={client} />);
  await screen.findByRole("button", { name: "打开 review needle title 详情" });
  const baseline = ids();
  fireEvent.change(screen.getByRole("searchbox", { name: /搜索.*任务/ }), { target: { value: "needle title" } });
  expect(ids()).toEqual([rows[0].id]);
  fireEvent.change(screen.getByRole("searchbox", { name: /搜索.*任务/ }), { target: { value: "suffix" } });
  expect(ids()).toEqual([rows[1].id]);
  fireEvent.change(screen.getByRole("searchbox", { name: /搜索.*任务/ }), { target: { value: "needle" } });
  expect(ids()).toEqual(baseline);
  fireEvent.change(screen.getByLabelText("按类型筛选"), { target: { value: typeA.id } });
  expect(ids()).toEqual(baseline.filter((id) => id !== rows[2].id));
  expect(ids()).toEqual([rows[1].id, rows[0].id]);
  expect(within(screen.getByLabelText("任务概览")).getByText("3")).toBeInTheDocument();
  expect(within(screen.getByLabelText("任务概览")).getByText("1")).toBeInTheDocument();
  fireEvent.change(screen.getByRole("searchbox", { name: /搜索.*任务/ }), { target: { value: "unmatched" } });
  expect(ids()).toEqual([]);
  expect(within(screen.getByLabelText("任务概览")).getByText("3")).toBeInTheDocument();
  fireEvent.change(screen.getByRole("searchbox", { name: /搜索.*任务/ }), { target: { value: "" } });
  fireEvent.change(screen.getByLabelText("按类型筛选"), { target: { value: "all" } });
  expect(ids()).toEqual(baseline);
  expect(client.queryHome).not.toHaveBeenCalled();
});

it("filtering the selected row cannot unmount its dirty editor or overwrite its journal", async () => {
  const client = api();
  render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: "打开 review needle title 详情" }));
  fireEvent.change(nextActionField(), { target: { value: "review unsaved next" } });
  const key = `workbench:task-field-recovery:${rows[0].id}`;
  const raw = localStorage.getItem(key);
  expect(raw).not.toBeNull();
  fireEvent.change(screen.getByRole("searchbox", { name: /搜索.*任务/ }), { target: { value: "unmatched" } });
  expect(ids()).toEqual([]);
  expect(nextActionField()).toHaveValue("review unsaved next");
  expect(localStorage.getItem(key)).toBe(raw);
});

it("fresh type is unassigned but selected durable type survives X and remount", async () => {
  const client = api();
  const view = render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: "新建任务" }));
  expect(screen.getByLabelText("任务类型")).toHaveValue("");
  fireEvent.change(screen.getByLabelText("任务类型"), { target: { value: typeB.id } });
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "review-restored-type" } });
  fireEvent.click(screen.getByRole("button", { name: "关闭新建任务" }));
  view.unmount();
  render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: "新建任务" }));
  expect(screen.getByLabelText("任务类型")).toHaveValue(typeB.id);
  expect(screen.getByLabelText("任务标题")).toHaveValue("review-restored-type");
  expect(client.createTask).not.toHaveBeenCalled();
});
