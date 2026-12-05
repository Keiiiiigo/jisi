import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";

vi.mock("../../src/features/capture/capture-settings-page", () => ({
  CaptureSettingsPage: ({ embedded }: { embedded?: boolean }) => <div>快捷键设置{embedded ? "（嵌入）" : ""}</div>,
}));
vi.mock("../../src/features/protection/protection-page", () => ({
  ProtectionPage: ({ embedded }: { embedded?: boolean }) => <div>备份设置{embedded ? "（嵌入）" : ""}</div>,
}));
vi.mock("../../src/features/export/export-page", () => ({
  ExportPage: ({ embedded }: { embedded?: boolean }) => <div>导出设置{embedded ? "（嵌入）" : ""}</div>,
}));
vi.mock("../../src/features/agent/agent-page", () => ({
  AgentPage: ({ embedded }: { embedded?: boolean }) => <div>AI 助手设置{embedded ? "（嵌入）" : ""}</div>,
}));

import { SettingsPage } from "../../src/features/settings/settings-page";

it("一页五组，按通用、快速记录、数据与备份、AI 助手、分类排列，旧页面都以嵌入方式出现", () => {
  const onOpenTaskTypes = vi.fn();
  render(<SettingsPage onOpenTaskTypes={onOpenTaskTypes} />);
  expect(screen.getByRole("heading", { level: 1, name: "设置" })).toBeVisible();
  const groups = screen.getAllByRole("heading", { level: 2 }).map((heading) => heading.textContent);
  expect(groups).toEqual(["通用", "快速记录", "数据与备份", "AI 助手", "分类"]);
  expect(within(screen.getByRole("region", { name: "快速记录" })).getByText("快捷键设置（嵌入）")).toBeVisible();
  const data = within(screen.getByRole("region", { name: "数据与备份" }));
  expect(data.getByText("备份设置（嵌入）")).toBeVisible();
  expect(data.getByText("导出设置（嵌入）")).toBeVisible();
  expect(within(screen.getByRole("region", { name: "AI 助手" })).getByText("AI 助手设置（嵌入）")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "管理…" }));
  expect(onOpenTaskTypes).toHaveBeenCalledTimes(1);
});

it("指定分组时滚动到该组并只消费一次", () => {
  const scrollIntoView = vi.fn();
  Element.prototype.scrollIntoView = scrollIntoView;
  const onFocusConsumed = vi.fn();
  render(<SettingsPage focus="agent" onFocusConsumed={onFocusConsumed} onOpenTaskTypes={() => undefined} />);
  expect(scrollIntoView).toHaveBeenCalledTimes(1);
  expect(onFocusConsumed).toHaveBeenCalledTimes(1);
});

it("名字：改完回车就存，清空回到默认名字；只存在本机", () => {
  localStorage.clear();
  render(<SettingsPage onOpenTaskTypes={() => undefined} />);
  const input = screen.getByLabelText("侧栏显示的名字");
  expect(input).toHaveValue("");
  expect(input).toHaveAttribute("placeholder", "我的工作台");
  fireEvent.change(input, { target: { value: "  小明的工作台  " } });
  fireEvent.blur(input);
  expect(localStorage.getItem("workbench.workspace-name.v1")).toBe("小明的工作台");
  fireEvent.change(input, { target: { value: "" } });
  fireEvent.blur(input);
  expect(localStorage.getItem("workbench.workspace-name.v1")).toBeNull();
});
