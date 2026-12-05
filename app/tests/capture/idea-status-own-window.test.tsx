import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { IdeasPage } from "../../src/features/capture/ideas-page";
import { captureClient, type Idea } from "../../src/features/capture/capture-client";
import { tauriWorkbenchClient } from "../../src/features/home/workbench-client";
import { cancelProtectedLeave } from "../../src/features/editing/leave-protection";

const generation = "98000000-0000-4000-8000-000000000001";
const source: Idea = {
  id: "98000000-0000-4000-8000-000000000002",
  title: "review own status",
  notes: "status source notes",
  tags: [],
  status: "inbox",
  preArchiveStatus: null,
  version: 1,
  createdAt: "2026-10-11T00:00:00Z",
  updatedAt: "2026-10-11T00:00:00Z",
  trashedAt: null,
  conversion: null,
};
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});
afterEach(() => {
  cancelProtectedLeave("navigate");
  vi.restoreAllMocks();
});
function fixture(initial: Idea = source) {
  let current = initial;
  vi.spyOn(tauriWorkbenchClient, "bootstrap").mockResolvedValue({
    storeGeneration: generation,
    references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
    home: { groups: [], readBoundary: 1 },
  });
  vi.spyOn(captureClient, "listIdeas").mockImplementation(async (status) => ({
    storeGeneration: generation,
    ideas: !status || status === current.status ? [current] : [],
    readBoundary: current.version,
    collectionVersion: current.version,
  }));
  const get = vi.spyOn(captureClient, "getIdea").mockImplementation(async () => current);
  const status = vi.spyOn(captureClient, "status").mockImplementation(async (_gen, frozen, target, op) => {
    if (!op) throw new Error("independent requires frozen operation");
    current = {
      ...frozen,
      version: frozen.version + 1,
      status: target as Idea["status"],
      preArchiveStatus: target === "archived" ? (frozen.status === "processed" ? "processed" : "inbox") : null,
    };
    return {};
  });
  const restore = vi.spyOn(captureClient, "restore").mockImplementation(async (_gen, frozen, op) => {
    if (!op) throw new Error("independent requires frozen restore operation");
    current = {
      ...frozen,
      version: frozen.version + 1,
      status: (frozen.preArchiveStatus ?? "inbox") as Idea["status"],
      preArchiveStatus: null,
    };
    return {};
  });
  return { get, status, restore, current: () => current };
}
async function open(all = false) {
  if (all) fireEvent.click(await screen.findByRole("button", { name: "全部" }));
  fireEvent.click(await screen.findByRole("button", { name: /review own status/ }));
}
const synced = () => screen.findByText("想法状态已保存；权威详情已同步。");
it("leaving inbox and switching all preserves own authority without false foreign notice", async () => {
  const h = fixture();
  render(<IdeasPage />);
  await open();
  fireEvent.click(screen.getByRole("button", { name: "标为已处理" }));
  await synced();
  fireEvent.click(screen.getByRole("button", { name: "全部" }));
  await screen.findByRole("button", { name: /review own status.*已处理/ });
  expect(screen.getByRole("button", { name: "退回收件箱" })).toBeEnabled();
  expect(screen.queryByText("想法在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
  expect(h.status).toHaveBeenCalledTimes(1);
});
it("archived processed source restores its pre-archive state through restore first", async () => {
  const h = fixture({ ...source, status: "processed" });
  render(<IdeasPage />);
  await open(true);
  fireEvent.click(screen.getByRole("button", { name: "归档" }));
  await synced();
  expect(h.current().preArchiveStatus).toBe("processed");
  fireEvent.click(screen.getByRole("button", { name: "恢复归档前状态" }));
  await waitFor(() => expect(h.restore).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(h.current()).toMatchObject({ version: 3, status: "processed", preArchiveStatus: null }));
  await screen.findByRole("button", { name: "退回收件箱" });
  expect(h.status).toHaveBeenCalledTimes(1);
});
it("preACK refresh keeps later S1 in the same editor", async () => {
  const h = fixture();
  const immediate = h.status.getMockImplementation()!;
  let release!: () => void;
  h.status.mockImplementation(async (...args) => {
    const result = await immediate(...args);
    await new Promise<void>((resolve) => {
      release = resolve;
    });
    return result;
  });
  render(<IdeasPage />);
  await open();
  fireEvent.click(screen.getByRole("button", { name: "标为已处理" }));
  await waitFor(() => expect(h.status).toHaveBeenCalledTimes(1));
  fireEvent.change(screen.getByLabelText("备注"), { target: { value: "status later S1" } });
  fireEvent.click(screen.getByRole("button", { name: "全部" }));
  await screen.findByRole("button", { name: /review own status.*已处理/ });
  await act(async () => release());
  await synced();
  expect(screen.getByLabelText("备注")).toHaveValue("status later S1");
  expect(screen.queryByText("想法在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
});
it("ACK read failure retains original operation and reconciliation does not repeat mutation", async () => {
  const h = fixture();
  const read = h.get.getMockImplementation()!;
  h.get.mockRejectedValue(new Error("status readback unavailable"));
  render(<IdeasPage />);
  await open();
  fireEvent.click(screen.getByRole("button", { name: "标为已处理" }));
  await screen.findByText(/状态操作已提交，详情待同步/);
  const op = h.status.mock.calls[0][3]!;
  expect(
    Object.keys(localStorage)
      .map((key) => localStorage.getItem(key))
      .join(" "),
  ).toContain(op);
  const reconcile = screen.getByRole("button", { name: "核对原状态操作" });
  expect(reconcile.closest(".idea-editor-image-actions")).not.toBeNull();
  fireEvent.change(screen.getByLabelText("备注"), { target: { value: "status sync pending S1" } });
  h.get.mockImplementation(read);
  fireEvent.click(reconcile);
  await synced();
  expect(h.status).toHaveBeenCalledTimes(1);
  expect(screen.getByLabelText("备注")).toHaveValue("status sync pending S1");
  expect(localStorage.getItem(`jisi.recovery.v1.${op}`)).toBeNull();
});
it("high version or wrong state cannot satisfy own authority", async () => {
  const h = fixture();
  h.get.mockImplementation(async () => ({ ...h.current(), version: 3, status: "inbox" }));
  render(<IdeasPage />);
  await open();
  fireEvent.click(screen.getByRole("button", { name: "标为已处理" }));
  await screen.findByText(/状态.*冲突/);
  expect(screen.queryByText("想法状态已保存；权威详情已同步。")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "核对原状态操作" })).toBeEnabled();
  expect(h.status).toHaveBeenCalledTimes(1);
});
it("unknown restore replays status at original base/op without a second restore", async () => {
  const initial = { ...source, status: "archived" as const, preArchiveStatus: "processed" as const };
  const h = fixture(initial);
  const original = h.restore.getMockImplementation()!;
  h.restore.mockImplementation(async (...args) => {
    await original(...args);
    throw { code: "transport_error", detail: "independent lost restore ACK" };
  });
  vi.spyOn(captureClient, "operation").mockImplementation(async (operationId) => ({
    operationId,
    outcome: "committed",
    commitSeq: 2,
    errorCode: null,
    resultCanonical: null,
  }));
  const view = render(<IdeasPage />);
  await open(true);
  fireEvent.click(screen.getByRole("button", { name: "恢复归档前状态" }));
  await screen.findByText(/状态结果待确认/);
  const op = h.restore.mock.calls[0][2]!;
  h.status.mockResolvedValue({});
  fireEvent.click(screen.getByRole("button", { name: "核对原状态操作" }));
  await synced();
  expect(h.restore).toHaveBeenCalledTimes(1);
  expect(h.status).toHaveBeenCalledExactlyOnceWith(
    generation,
    expect.objectContaining({ id: initial.id, version: 1 }),
    "processed",
    op,
  );
  view.unmount();
  expect(screen.queryByText("想法状态已保存；权威详情已同步。")).not.toBeInTheDocument();
});
it("old instance ACK cannot query or advance a new mounted editor", async () => {
  const h = fixture();
  const immediate = h.status.getMockImplementation()!;
  let release!: () => void;
  h.status.mockImplementation(async (...args) => {
    const result = await immediate(...args);
    await new Promise<void>((resolve) => {
      release = resolve;
    });
    return result;
  });
  const old = render(<IdeasPage />);
  await open();
  fireEvent.click(screen.getByRole("button", { name: "标为已处理" }));
  await waitFor(() => expect(h.status).toHaveBeenCalledTimes(1));
  old.unmount();
  render(<IdeasPage />);
  fireEvent.click(await screen.findByRole("button", { name: "全部" }));
  fireEvent.click(await screen.findByRole("button", { name: /review own status.*已处理/ }));
  fireEvent.change(screen.getByLabelText("备注"), { target: { value: "new instance S1" } });
  const before = h.get.mock.calls.length;
  await act(async () => release());
  expect(h.get).toHaveBeenCalledTimes(before);
  expect(screen.getByLabelText("备注")).toHaveValue("new instance S1");
  expect(screen.queryByText("想法状态已保存；权威详情已同步。")).not.toBeInTheDocument();
  expect(h.status).toHaveBeenCalledTimes(1);
});
