import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { ClassificationManagementPage } from "../../src/features/management/classification-management-page";
import type {
  ManagementClient,
  ManagementKind,
  ManagementSnapshot,
} from "../../src/features/management/management-client";

const snapshot: ManagementSnapshot = {
  storeGeneration: "40000000-0000-4000-8000-000000000001",
  projectCollectionVersion: 1,
  areaCollectionVersion: 2,
  taskTypeCollectionVersion: 3,
  projects: [],
  areas: [],
  taskTypes: [],
  readBoundary: 4,
};
// Each case represents a separate synthetic store session; persistence within a
// case must remain intact, but another case must not inherit its name drafts.
beforeEach(() => {
  localStorage.clear();
});
function api(): ManagementClient {
  return {
    snapshot: vi.fn(async () => snapshot),
    createProject: vi.fn(async () => undefined),
    renameProject: vi.fn(async () => undefined),
    reorderProjects: vi.fn(async () => undefined),
    archiveProject: vi.fn(async () => undefined),
    restoreProject: vi.fn(async () => undefined),
    retireProject: vi.fn(async () => undefined),
    createCategory: vi.fn(async () => undefined),
    renameCategory: vi.fn(async () => undefined),
    reorderCategories: vi.fn(async () => undefined),
    mergeCategory: vi.fn(async () => undefined),
    retireCategory: vi.fn(async () => undefined),
  };
}
function Harness({ client }: { client: ManagementClient }) {
  const [kind, setKind] = useState<ManagementKind>("task_type");
  return <ClassificationManagementPage showProjects kind={kind} onKindChange={setKind} client={client} />;
}

it("默认只有任务类型，不显示页签；项目和领域都不出现", async () => {
  const client = api();
  render(<ClassificationManagementPage kind="task_type" onKindChange={() => undefined} client={client} />);
  await screen.findByPlaceholderText("输入任务类型名称");
  expect(screen.queryByRole("tab", { name: "项目" })).not.toBeInTheDocument();
  expect(screen.queryByRole("tab", { name: "领域" })).not.toBeInTheDocument();
  expect(screen.queryByRole("tablist")).not.toBeInTheDocument();
});

it("从想法跳到项目时显示项目和任务类型页签，不出现领域", async () => {
  render(<Harness client={api()} />);
  await screen.findByPlaceholderText("输入任务类型名称");
  const tabs = screen.getAllByRole("tab").map((tab) => tab.textContent);
  expect(tabs).toEqual(["项目", "任务类型"]);
  expect(screen.queryByRole("tab", { name: "领域" })).not.toBeInTheDocument();
});

it("旧project初读完成时，不覆盖project/type输入和当前页", async () => {
  const client = api();
  let release!: () => void;
  vi.mocked(client.snapshot).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        release = () => resolve(snapshot);
      }),
  );
  render(<Harness client={client} />);
  const typeInput = await screen.findByPlaceholderText("输入任务类型名称");
  fireEvent.change(typeInput, { target: { value: "review-type-draft" } });
  fireEvent.click(screen.getByRole("tab", { name: "项目" }));
  await act(async () => {
    release();
  });
  expect(screen.getByRole("tab", { name: "项目" })).toHaveAttribute("aria-selected", "true");
  const projectInput = await screen.findByPlaceholderText("输入项目名称");
  fireEvent.change(projectInput, { target: { value: "review-project-draft" } });
  fireEvent.click(screen.getByRole("tab", { name: "任务类型" }));
  expect(screen.getByPlaceholderText("输入任务类型名称")).toHaveValue("review-type-draft");
  fireEvent.click(screen.getByRole("tab", { name: "项目" }));
  expect(screen.getByPlaceholderText("输入项目名称")).toHaveValue("review-project-draft");
  expect(client.createCategory).not.toHaveBeenCalled();
  expect(client.createProject).not.toHaveBeenCalled();
});

it.each(["success", "failure"])("延迟task_type写%s期间禁换，完成后反馈不串project", async (outcome) => {
  const client = api();
  let finish!: () => void;
  vi.mocked(client.createCategory).mockImplementationOnce(
    () =>
      new Promise((resolve, reject) => {
        finish = () =>
          outcome === "success" ? resolve() : reject({ code: "storage_unavailable", detail: "review-type-only-error" });
      }),
  );
  render(<Harness client={client} />);
  fireEvent.change(await screen.findByPlaceholderText("输入任务类型名称"), { target: { value: "review-type-write" } });
  fireEvent.click(screen.getByRole("button", { name: "新建" }));
  expect(screen.getByRole("tab", { name: "项目" })).toBeDisabled();
  fireEvent.click(screen.getByRole("tab", { name: "项目" }));
  expect(screen.getByRole("tab", { name: "任务类型" })).toHaveAttribute("aria-selected", "true");
  expect(client.createCategory).toHaveBeenCalledTimes(1);
  expect(vi.mocked(client.createCategory).mock.calls[0][1]).toBe("task_type");
  expect(vi.mocked(client.createCategory).mock.calls[0][3]).toBe("review-type-write");
  await act(async () => {
    finish();
  });
  await waitFor(() => expect(screen.getByRole("tab", { name: "项目" })).toBeEnabled());
  fireEvent.click(screen.getByRole("tab", { name: "项目" }));
  expect(screen.getByPlaceholderText("输入项目名称")).toHaveValue("");
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(within(screen.getByRole("tabpanel", { name: "项目" })).queryByText("任务类型已创建")).not.toBeInTheDocument();
  expect(client.createProject).not.toHaveBeenCalled();
  expect(client.createCategory).toHaveBeenCalledTimes(1);
});
