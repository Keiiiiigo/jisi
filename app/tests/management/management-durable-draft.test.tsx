import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ManagementPage } from "../../src/features/management/management-page";
import {
  tauriManagementClient,
  type ManagementKind,
  type ManagementSnapshot,
} from "../../src/features/management/management-client";
import { requestProtectedLeave } from "../../src/features/editing/leave-protection";

const generation = "82000000-0000-4000-8000-000000000001";
const item = {
  id: "82000000-0000-4000-8000-000000000002",
  name: "review-original",
  version: 2,
  sortOrder: 0,
  archived: false,
  taskCount: 0,
};
const labels = { project: "项目", area: "领域", task_type: "任务类型" };
function api() {
  const snapshot: ManagementSnapshot = {
    storeGeneration: generation,
    projectCollectionVersion: 3,
    areaCollectionVersion: 4,
    taskTypeCollectionVersion: 5,
    projects: [item],
    areas: [item],
    taskTypes: [item],
    readBoundary: 6,
  };
  const client = {
    ...tauriManagementClient,
    snapshot: vi.fn(async () => snapshot),
    createProject: vi.fn(async () => undefined),
    createCategory: vi.fn(async () => undefined),
    renameProject: vi.fn(async () => undefined),
    renameCategory: vi.fn(async () => undefined),
  };
  return { client, snapshot };
}
beforeEach(() => localStorage.clear());
afterEach(() => vi.restoreAllMocks());

it.each(["project", "area", "task_type"] as const)(
  "%s create and rename drafts survive remount without mutation",
  async (kind) => {
    const h = api();
    const view = render(<ManagementPage kind={kind} client={h.client} />);
    const input = await screen.findByPlaceholderText(`输入${labels[kind]}名称`);
    fireEvent.change(input, { target: { value: `review-create-${kind}` } });
    fireEvent.change(screen.getByLabelText("重命名 review-original"), { target: { value: `review-rename-${kind}` } });
    const records = Object.keys(localStorage)
      .filter((k) => k.startsWith("workbench:management-name:"))
      .map((k) => [k, localStorage.getItem(k)]);
    const leave = vi.fn();
    await act(async () => {
      requestProtectedLeave(leave, "navigate");
    });
    expect(leave).toHaveBeenCalledTimes(1);
    view.unmount();
    render(<ManagementPage kind={kind} client={h.client} />);
    await waitFor(() =>
      expect(screen.getByPlaceholderText(`输入${labels[kind]}名称`)).toHaveValue(`review-create-${kind}`),
    );
    expect(screen.getByLabelText("重命名 review-original")).toHaveValue(`review-rename-${kind}`);
    for (const [key, raw] of records) expect(localStorage.getItem(key!)).toBe(raw);
    expect(h.client.createProject).not.toHaveBeenCalled();
    expect(h.client.createCategory).not.toHaveBeenCalled();
    expect(h.client.renameProject).not.toHaveBeenCalled();
    expect(h.client.renameCategory).not.toHaveBeenCalled();
  },
);

it.each(["project", "area", "task_type"] as const)(
  "%s unknown leaves with frozen request, remount is read-only, original retry preserves later input",
  async (kind) => {
    const h = api();
    const method = kind === "project" ? h.client.createProject : h.client.createCategory;
    method.mockRejectedValueOnce({ code: "result_unknown", detail: "review-unknown" });
    const view = render(<ManagementPage kind={kind} client={h.client} />);
    fireEvent.change(await screen.findByPlaceholderText(`输入${labels[kind]}名称`), { target: { value: "review-S0" } });
    const create = screen.getByRole("button", { name: "新建" });
    fireEvent.click(create);
    fireEvent.click(create);
    await screen.findByRole("button", { name: "核对并重试原分类请求" });
    expect(method).toHaveBeenCalledTimes(1);
    const first = structuredClone(method.mock.calls[0]);
    fireEvent.change(screen.getByPlaceholderText(`输入${labels[kind]}名称`), { target: { value: "review-S1" } });
    const operationKey = `workbench:management-operation:${generation}:${kind}`;
    const pending = JSON.parse(localStorage.getItem(operationKey)!);
    expect(pending.mutation.name).toBe("review-S0");
    expect(pending.mutation.kind).toBe(kind);
    const leave = vi.fn();
    await act(async () => {
      requestProtectedLeave(leave, "navigate");
    });
    expect(leave).toHaveBeenCalledTimes(1);
    view.unmount();
    render(<ManagementPage kind={kind} client={h.client} />);
    await waitFor(() => expect(screen.getByPlaceholderText(`输入${labels[kind]}名称`)).toHaveValue("review-S1"));
    expect(method).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem(operationKey)).toBe(JSON.stringify(pending));
    fireEvent.click(screen.getByRole("button", { name: "核对并重试原分类请求" }));
    await waitFor(() => expect(method).toHaveBeenCalledTimes(2));
    expect(method.mock.calls[1]).toEqual(first);
    await waitFor(() => expect(screen.queryByRole("button", { name: "核对并重试原分类请求" })).not.toBeInTheDocument());
    expect(screen.getByPlaceholderText(`输入${labels[kind]}名称`)).toHaveValue("review-S1");
  },
);

it("management quota refuses mutation and leave without losing local name", async () => {
  const h = api();
  render(<ManagementPage kind="area" client={h.client} />);
  const input = await screen.findByPlaceholderText("输入领域名称");
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("review-quota", "QuotaExceededError");
  });
  fireEvent.change(input, { target: { value: "review-quota-name" } });
  fireEvent.click(screen.getByRole("button", { name: "新建" }));
  const leave = vi.fn();
  await act(async () => {
    requestProtectedLeave(leave, "navigate");
  });
  expect(leave).not.toHaveBeenCalled();
  expect(h.client.createCategory).not.toHaveBeenCalled();
  expect(input).toHaveValue("review-quota-name");
});
