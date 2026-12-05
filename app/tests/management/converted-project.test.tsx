import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { useState } from "react";
import { ManagementPage } from "../../src/features/management/management-page";
import { ClassificationManagementPage } from "../../src/features/management/classification-management-page";
import { tauriManagementClient, type ManagementSnapshot } from "../../src/features/management/management-client";
import type { IdeaNavigationRequest } from "../../src/features/capture/capture-client";

const generation = "85000000-0000-4000-8000-000000000001";
const otherId = "85000000-0000-4000-8000-000000000002";
const targetId = "85000000-0000-4000-8000-000000000003";
function api(archived: boolean, missing = false) {
  const snapshot: ManagementSnapshot = {
    storeGeneration: generation,
    projectCollectionVersion: 3,
    areaCollectionVersion: 0,
    taskTypeCollectionVersion: 0,
    projects: [
      { id: otherId, name: "review duplicate project", archived: false, version: 1, taskCount: 2, sortOrder: 0 },
      ...(missing
        ? []
        : [
            {
              id: targetId,
              name: "review duplicate project",
              archived,
              version: 4,
              taskCount: 7,
              sortOrder: archived ? null : 1,
            },
          ]),
    ],
    areas: [],
    taskTypes: [],
    readBoundary: 8,
  };
  return {
    ...tauriManagementClient,
    snapshot: vi.fn(async () => snapshot),
    restoreProject: vi.fn(),
    renameProject: vi.fn(),
    createProject: vi.fn(),
    retireProject: vi.fn(),
  };
}
const request = (storeGeneration = generation): IdeaNavigationRequest => ({
  requestId: "review-project-request",
  storeGeneration,
  hint: { route: "projects.management", targetId },
});
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});

function Classification({ client }: { client: ReturnType<typeof api> }) {
  const [kind, setKind] = useState<"project" | "area" | "task_type">("task_type");
  return <ClassificationManagementPage showProjects kind={kind} onKindChange={setKind} client={client} />;
}

it("advanced folding preserves typed name and performs no classification write", async () => {
  const client = api(false);
  render(<ManagementPage kind="project" client={client} />);
  const input = (await screen.findAllByLabelText("重命名 review duplicate project"))[0];
  fireEvent.change(input, { target: { value: "review unsaved folded name" } });
  const row = input.closest("article")!;
  const advanced = row.querySelector("details")!;
  expect(advanced.open).toBe(false);
  expect(row.querySelector(".management-actions")?.closest("details")).toBeNull();
  const summary = advanced.querySelector("summary")!;
  fireEvent.click(summary);
  expect(advanced.open).toBe(true);
  fireEvent.click(summary);
  expect(advanced.open).toBe(false);
  expect(input).toHaveValue("review unsaved folded name");
  expect(client.createProject).not.toHaveBeenCalled();
  expect(client.renameProject).not.toHaveBeenCalled();
  expect(client.retireProject).not.toHaveBeenCalled();
  expect(client.restoreProject).not.toHaveBeenCalled();
});

it("hidden project invalid name has visible recovery preserving raw evidence and allows entry without mutation", async () => {
  const client = api(false);
  const key = `workbench:management-name:${generation}:project:new`;
  const raw = "{review-invalid-name";
  localStorage.setItem(key, raw);
  render(<Classification client={client} />);
  const recover = await screen.findByRole("button", { name: "保留项目异常名称记录并恢复" });
  expect(recover).toBeVisible();
  expect(screen.getByRole("tab", { name: "任务类型" })).toHaveAttribute("aria-selected", "true");
  fireEvent.click(recover);
  await waitFor(() =>
    expect(screen.queryByRole("button", { name: "保留项目异常名称记录并恢复" })).not.toBeInTheDocument(),
  );
  expect(
    Object.keys(localStorage)
      .filter((item) => item.startsWith(`${key}:invalid:`))
      .some((item) => localStorage.getItem(item) === raw),
  ).toBe(true);
  fireEvent.click(screen.getByRole("tab", { name: "项目" }));
  await waitFor(() => expect(screen.getByRole("tab", { name: "项目" })).toHaveAttribute("aria-selected", "true"));
  expect(client.createProject).not.toHaveBeenCalled();
  expect(client.renameProject).not.toHaveBeenCalled();
});

it("hidden bad operation is visible and retained with no fabricated recovery identity or mutation", async () => {
  const client = api(false);
  const key = `workbench:management-operation:${generation}:project`;
  const raw = "{review-invalid-operation";
  localStorage.setItem(key, raw);
  render(<Classification client={client} />);
  await waitFor(() =>
    expect(
      screen
        .getAllByRole("alert")
        .some((alert) => alert.textContent?.includes("项目") && alert.textContent?.includes("操作恢复记录异常")),
    ).toBe(true),
  );
  expect(localStorage.getItem(key)).toBe(raw);
  expect(screen.queryByRole("button", { name: /保留项目异常名称记录并恢复/ })).not.toBeInTheDocument();
  expect(client.createProject).not.toHaveBeenCalled();
  expect(client.renameProject).not.toHaveBeenCalled();
  expect(client.restoreProject).not.toHaveBeenCalled();
});

it.each([false, true])(
  "same-name project archived=%s locates exact row ID without restoring or modifying",
  async (archived) => {
    const client = api(archived);
    const consumed = vi.fn();
    render(<ManagementPage kind="project" client={client} openTarget={request()} onTargetConsumed={consumed} />);
    await screen.findByRole("heading", { name: "项目管理" });
    await waitFor(() => {
      const selected = document.querySelector('article[aria-current="true"]');
      expect(selected).not.toBeNull();
      expect(selected).toHaveAttribute("data-reference-id", targetId);
      expect(selected).toHaveTextContent("7 条任务");
    });
    const row = document.querySelector('article[aria-current="true"]') as HTMLElement;
    expect(row).toHaveFocus();
    expect(within(row).getByLabelText("重命名 review duplicate project")).toHaveValue("review duplicate project");
    expect(consumed.mock.calls.filter(([id]) => id === "review-project-request")).toHaveLength(1);
    expect(client.restoreProject).not.toHaveBeenCalled();
    expect(client.renameProject).not.toHaveBeenCalled();
    expect(client.createProject).not.toHaveBeenCalled();
    expect(client.retireProject).not.toHaveBeenCalled();
  },
);

it.each(["missing", "wrong-generation"])("%s project cannot substitute same-name other ID", async (state) => {
  const client = api(false, state === "missing");
  const consumed = vi.fn();
  render(
    <ManagementPage
      kind="project"
      client={client}
      openTarget={request(state === "wrong-generation" ? "85000000-0000-4000-8000-000000000099" : generation)}
      onTargetConsumed={consumed}
    />,
  );
  await waitFor(() => expect(consumed).toHaveBeenCalledWith("review-project-request"));
  await screen.findByRole("heading", { name: "项目管理" });
  expect(document.querySelector('article[aria-current="true"]')).toBeNull();
  expect(client.restoreProject).not.toHaveBeenCalled();
  expect(client.renameProject).not.toHaveBeenCalled();
});
