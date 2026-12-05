import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { IdeasPage } from "../../src/features/capture/ideas-page";
import { captureClient, type Idea } from "../../src/features/capture/capture-client";
import { tauriWorkbenchClient } from "../../src/features/home/workbench-client";
import { cancelProtectedLeave } from "../../src/features/editing/leave-protection";

const generation = "97000000-0000-4000-8000-000000000001";
const source: Idea = {
  id: "97000000-0000-4000-8000-000000000002",
  title: "review own conversion",
  notes: "source notes",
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
function fixture() {
  let current = source;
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
  const convert = vi
    .spyOn(captureClient, "convert")
    .mockImplementation(async (_gen, _idea, type, title, _body, _tags, binding) => {
      if (!binding) throw new Error("independent requires explicit binding");
      current = {
        ...source,
        status: "processed",
        version: 2,
        conversion: {
          id: binding.conversionId,
          targetType: type,
          targetId: binding.targetId,
          targetSnapshot: {
            title,
            lifecycle: "active",
            availability: "active",
            openHint: { route: "projects.management", targetId: binding.targetId },
          },
        },
      };
      return { operationId: binding.operationId };
    });
  return {
    get,
    convert,
    setCurrent: (value: Idea) => {
      current = value;
    },
    current: () => current,
  };
}
async function dispatch() {
  fireEvent.click(await screen.findByRole("button", { name: /review own conversion.*待整理/ }));
  fireEvent.change(screen.getByRole("combobox", { name: "转换目标" }), { target: { value: "project" } });
  fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
  fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
}
it("own conversion leaving inbox immediately exposes exact authority relation without false external update", async () => {
  const h = fixture();
  const open = vi.fn();
  render(<IdeasPage onOpenTarget={open} />);
  await dispatch();
  await waitFor(() => expect(h.convert).toHaveBeenCalledTimes(1));
  const binding = h.convert.mock.calls[0][6]!;
  fireEvent.click(await screen.findByRole("button", { name: "打开项目" }));
  expect(open).toHaveBeenCalledTimes(1);
  expect(open.mock.calls[0][0]).toEqual({
    requestId: expect.any(String),
    storeGeneration: generation,
    hint: { route: "projects.management", targetId: binding.targetId },
  });
  expect(screen.queryByText("想法在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
  expect(h.current().version).toBe(source.version + 1);
});
it("pre-ACK authority refresh and later notes cannot be overwritten or misclassified as foreign", async () => {
  const h = fixture();
  let release!: () => void;
  const immediate = h.convert.getMockImplementation()!;
  h.convert.mockImplementation(async (...args) => {
    const result = await immediate(...args);
    await new Promise<void>((resolve) => {
      release = resolve;
    });
    return result;
  });
  render(<IdeasPage onOpenTarget={vi.fn()} />);
  await dispatch();
  await waitFor(() => expect(h.convert).toHaveBeenCalledTimes(1));
  fireEvent.change(screen.getByLabelText("备注"), { target: { value: "review S1 later notes" } });
  fireEvent.click(screen.getByRole("button", { name: "全部" }));
  await screen.findByRole("button", { name: /review own conversion.*已处理/ });
  await act(async () => release());
  await screen.findByRole("button", { name: "打开项目" });
  expect(screen.getByLabelText("备注")).toHaveValue("review S1 later notes");
  expect(screen.queryByText("想法在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
  expect(h.convert).toHaveBeenCalledTimes(1);
});
for (const invalid of ["wrong-binding", "version-plus-two"] as const) {
  it(`${invalid} readback cannot be accepted as this conversion authority`, async () => {
    const h = fixture();
    h.get.mockImplementation(async () => {
      const value = h.current();
      return invalid === "version-plus-two"
        ? { ...value, version: source.version + 2 }
        : {
            ...value,
            conversion: value.conversion
              ? { ...value.conversion, targetId: "97000000-0000-4000-8000-000000000099" }
              : null,
          };
    });
    const open = vi.fn();
    render(<IdeasPage onOpenTarget={open} />);
    await dispatch();
    await screen.findByText(/转换详情存在外部版本或绑定冲突/);
    expect(screen.queryByRole("button", { name: "打开项目" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "核对原转换" })).toBeEnabled();
    expect(open).not.toHaveBeenCalled();
    expect(h.convert).toHaveBeenCalledTimes(1);
  });
}
it("acknowledged read failure retains original operation and read-only reconciliation preserves later input", async () => {
  const h = fixture();
  const ordinaryRead = h.get.getMockImplementation()!;
  h.get.mockImplementation(async (...args) => {
    if (h.current().conversion) throw new Error("independent readback unavailable");
    return ordinaryRead(...args);
  });
  render(<IdeasPage onOpenTarget={vi.fn()} />);
  await dispatch();
  await screen.findByText(/转换已提交，详情待同步/);
  const original = h.convert.mock.calls[0][6]!;
  expect(JSON.stringify(localStorage)).toContain(original.operationId);
  fireEvent.change(screen.getByLabelText("备注"), { target: { value: "review pending S1" } });
  h.get.mockImplementation(ordinaryRead);
  fireEvent.click(screen.getByRole("button", { name: "核对原转换" }));
  await screen.findByRole("button", { name: "打开项目" });
  expect(h.convert).toHaveBeenCalledTimes(1);
  expect(screen.getByLabelText("备注")).toHaveValue("review pending S1");
  expect(JSON.stringify(localStorage)).not.toContain(original.operationId);
});
it("late conversion response after unmount cannot reopen or emit a target intent", async () => {
  const h = fixture();
  let release!: () => void;
  const ordinary = h.convert.getMockImplementation()!;
  h.convert.mockImplementation(async (...args) => {
    const result = await ordinary(...args);
    await new Promise<void>((resolve) => {
      release = resolve;
    });
    return result;
  });
  const open = vi.fn();
  const view = render(<IdeasPage onOpenTarget={open} />);
  await dispatch();
  await waitFor(() => expect(h.convert).toHaveBeenCalledTimes(1));
  view.unmount();
  await act(async () => release());
  expect(open).not.toHaveBeenCalled();
  expect(screen.queryByRole("button", { name: "打开项目" })).not.toBeInTheDocument();
  expect(h.convert).toHaveBeenCalledTimes(1);
});
