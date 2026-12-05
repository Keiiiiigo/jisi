import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { IdeasPage } from "../../src/features/capture/ideas-page";
import { captureClient, type Idea } from "../../src/features/capture/capture-client";
import { tauriWorkbenchClient } from "../../src/features/home/workbench-client";
import "../../src/styles.css";

vi.mock("../../src/features/capture/image-paste", async (original) => ({
  ...(await original<typeof import("../../src/features/capture/image-paste")>()),
  prepareLocalIdeaImage: vi.fn(async (file: File) => ({
    file,
    previewUrl: "data:image/png;base64,AA==",
    width: 1,
    height: 1,
  })),
}));

const generation = "40000000-0000-4000-8000-000000000001";

function idea(title: string): Idea {
  return {
    id: "50000000-0000-4000-8000-000000000001",
    title,
    notes: "",
    tags: [],
    status: "inbox",
    preArchiveStatus: null,
    version: 1,
    createdAt: "2026-08-30T00:00:00Z",
    updatedAt: "2026-08-30T00:00:00Z",
    trashedAt: null,
    conversion: null,
  };
}

describe("想法收件箱常驻录入区", () => {
  let ideas: Idea[];

  beforeEach(() => {
    localStorage.clear();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    ideas = [];
    vi.spyOn(tauriWorkbenchClient, "bootstrap").mockResolvedValue({
      storeGeneration: generation,
      references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
      home: { groups: [], readBoundary: 1 },
    });
    vi.spyOn(captureClient, "listIdeas").mockImplementation(async (status, query) => ({
      ideas: ideas.filter(
        (item) => !item.trashedAt && (!status || item.status === status) && (!query || item.title.includes(query)),
      ),
      readBoundary: 1,
      collectionVersion: 1,
    }));
    vi.spyOn(captureClient, "listTrashedIdeas").mockImplementation(async (query) => ({
      ideas: ideas.filter((item) => item.trashedAt && (!query || item.title.includes(query))),
      readBoundary: 1,
      collectionVersion: 1,
    }));
    vi.spyOn(captureClient, "createIdea").mockImplementation(async (_store, payload) => {
      ideas = [idea(payload.title), ...ideas];
    });
    vi.spyOn(captureClient, "uploadIdeaImage").mockResolvedValue({
      assetDigest: "a".repeat(64),
      objectKey: `${"a".repeat(64)}.png`,
      mimeType: "image/png",
      byteLength: 12,
      width: 800,
      height: 450,
    });
    vi.spyOn(captureClient, "createIdeaWithImage").mockImplementation(async (_store, payload, image) => {
      ideas = [
        {
          ...idea(payload.title),
          image: {
            attachmentId: "50000000-0000-4000-8000-000000000099",
            assetDigest: image.assetDigest,
            mimeType: image.mimeType,
            byteLength: image.byteLength,
            width: image.width,
            height: image.height,
          },
        },
        ...ideas,
      ];
    });
    vi.spyOn(captureClient, "readIdeaImage").mockResolvedValue({
      image: {
        attachmentId: "50000000-0000-4000-8000-000000000099",
        assetDigest: "a".repeat(64),
        mimeType: "image/png",
        byteLength: 12,
        width: 800,
        height: 450,
      },
      dataBase64: "iVBORw0KGgo=",
    });
    vi.spyOn(captureClient, "setIdeaImage").mockResolvedValue(undefined);
    vi.spyOn(captureClient, "trash").mockImplementation(async (_store, target) => {
      ideas = ideas.map((item) =>
        item.id === target.id ? { ...item, version: item.version + 1, trashedAt: "2026-08-30T01:00:00Z" } : item,
      );
      return {
        operationId: "70000000-0000-4000-8000-000000000001",
        outcome: "committed",
        rootKind: "idea",
        rootId: target.id,
        objectVersion: target.version + 1,
        errorCode: null,
        replayed: false,
      };
    });
    vi.spyOn(captureClient, "restoreFromTrash").mockImplementation(async (_store, target) => {
      ideas = ideas.map((item) =>
        item.id === target.id ? { ...item, version: item.version + 1, trashedAt: null } : item,
      );
    });
    vi.spyOn(captureClient, "getDraft").mockResolvedValue(null);
    vi.spyOn(captureClient, "getPending").mockResolvedValue(null);
    vi.spyOn(captureClient, "saveDraft").mockResolvedValue(undefined);
    vi.spyOn(captureClient, "acquireSlot").mockResolvedValue({ acquired: true } as never);
    vi.spyOn(captureClient, "renewSlot").mockResolvedValue({ acquired: true } as never);
    vi.spyOn(captureClient, "releaseSlot").mockResolvedValue(true);
    vi.spyOn(captureClient, "commit").mockImplementation(async (_store, draft) => {
      ideas = [idea(draft.text), ...ideas];
      return { targetId: "50000000-0000-4000-8000-000000000001" };
    });
    vi.spyOn(captureClient, "convert").mockResolvedValue({});
    vi.spyOn(captureClient, "operation").mockResolvedValue(null);
    vi.spyOn(captureClient, "updateIdea").mockResolvedValue({});
  });

  it("外部想法改动保留 dirty 输入和原 base，外部移出筛选也不关闭编辑器", async () => {
    ideas = [idea("原始想法")];
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /原始想法/ }));
    fireEvent.change(screen.getByLabelText("标题"), { target: { value: "本地想法" } });
    ideas = [{ ...ideas[0], title: "外部想法", version: 2 }];
    fireEvent.focus(window);
    expect(await screen.findByText("想法在其他窗口已更新；本地输入和原版本已保留。")).toBeVisible();
    expect(screen.getByLabelText("标题")).toHaveValue("本地想法");
    fireEvent.click(screen.getByRole("button", { name: /外部想法.*待整理/ }));
    expect(screen.getByLabelText("标题")).toHaveValue("本地想法");
    fireEvent.click(screen.getByRole("button", { name: "查看最新想法" }));
    expect(screen.getByLabelText("标题")).toHaveValue("本地想法");
    ideas = [{ ...ideas[0], status: "archived" }];
    fireEvent.focus(window);
    expect(await screen.findByText("想法已离开当前筛选；编辑内容仍保留，请核对最新状态。")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "保存修改" }));
    await waitFor(() =>
      expect(captureClient.updateIdea).toHaveBeenCalledWith(
        generation,
        expect.objectContaining({ version: 1, title: "原始想法" }),
        expect.objectContaining({ title: "本地想法" }),
        expect.any(String),
      ),
    );
  });

  it("自己的 S0 保存与后台刷新合并时仍保留 S1 输入及下一 base", async () => {
    ideas = [idea("原始想法")];
    let release!: () => void;
    vi.mocked(captureClient.updateIdea).mockImplementationOnce(async (_store, _idea, payload) => {
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      ideas = [{ ...ideas[0], ...payload, version: 2 }];
      return {};
    });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /原始想法/ }));
    fireEvent.change(screen.getByLabelText("标题"), { target: { value: "保存S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存修改" }));
    await waitFor(() => expect(captureClient.updateIdea).toHaveBeenCalledTimes(1));
    fireEvent.change(screen.getByLabelText("标题"), { target: { value: "继续S1" } });
    fireEvent.focus(window);
    release();
    await screen.findByText("想法已保存");
    await waitFor(() =>
      expect(
        Array.from({ length: localStorage.length }, (_, i) => localStorage.getItem(localStorage.key(i)!)).some(
          (value) => value?.includes('"baseVersion":2') && value.includes("继续S1"),
        ),
      ).toBe(true),
    );
    expect(screen.getByLabelText("标题")).toHaveValue("继续S1");
  });

  it("clean 想法明确刷新时显示与 base 一起更新，后台失败保留列表并可恢复", async () => {
    ideas = [idea("原始想法")];
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /原始想法/ }));
    ideas = [{ ...ideas[0], title: "外部想法", version: 2 }];
    fireEvent.focus(window);
    fireEvent.click(await screen.findByRole("button", { name: "查看最新想法" }));
    expect(screen.getByLabelText("标题")).toHaveValue("外部想法");
    vi.mocked(captureClient.listIdeas).mockRejectedValueOnce(new Error("合成列表离线"));
    fireEvent.focus(window);
    expect(await screen.findByText(/刷新失败，已保留当前内容/)).toBeVisible();
    expect(screen.getByLabelText("标题")).toHaveValue("外部想法");
    fireEvent.click(screen.getByRole("button", { name: "重试刷新想法" }));
    await waitFor(() => expect(screen.queryByText(/刷新失败，已保留当前内容/)).not.toBeInTheDocument());
  });

  it("想法页的录入就是首页同一个快速记录，默认记想法，记下后列表刷新", async () => {
    render(<IdeasPage />);
    const input = await screen.findByLabelText("快速记录内容");
    expect(screen.getByRole("form", { name: "快速记录" })).toBeVisible();
    expect(screen.getByRole("button", { name: "想法" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.queryByRole("heading", { name: "记下一个想法" })).not.toBeInTheDocument();
    expect(await screen.findByText("还没有待整理的想法")).toBeVisible();

    fireEvent.change(input, { target: { value: "验证同一个快速记录" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(captureClient.commit).toHaveBeenCalledWith(
        generation,
        expect.objectContaining({ captureType: "idea", text: "验证同一个快速记录" }),
        expect.objectContaining({ operationId: expect.any(String) }),
      ),
    );
    expect(await screen.findByRole("button", { name: /验证同一个快速记录/ })).toBeVisible();
    expect(captureClient.createIdea).not.toHaveBeenCalled();
  });

  it("已有任务类型的草稿在想法页保持原类型，不被默认值覆盖", async () => {
    vi.mocked(captureClient.getDraft).mockResolvedValue({
      captureId: "30000000-0000-4000-8000-000000000001",
      captureType: "task",
      text: "首页写了一半的任务",
      saveState: "editing",
      pendingOperationId: null,
      version: 1,
    });
    render(<IdeasPage />);
    expect(await screen.findByDisplayValue("首页写了一半的任务")).toBeVisible();
    expect(screen.getByRole("button", { name: "任务" })).toHaveAttribute("aria-pressed", "true");
  });

  it("详情编辑关闭重开后仍可恢复", async () => {
    ideas = [{ ...idea("已有想法"), notes: "原备注" }];
    const first = render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /已有想法/ }));
    fireEvent.change(screen.getByLabelText("备注"), { target: { value: "关闭后恢复的详情" } });
    first.unmount();

    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /已有想法/ }));
    expect(screen.getByLabelText("备注")).toHaveValue("关闭后恢复的详情");
  });

  it("详情保存 ACK 丢失后以原 operation 重试且不丢正文", async () => {
    ideas = [{ ...idea("详情可靠性"), notes: "原备注" }];
    vi.mocked(captureClient.updateIdea)
      .mockRejectedValueOnce({ code: "transport_error", detail: "ACK 丢失" })
      .mockResolvedValueOnce({});
    const first = render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /详情可靠性/ }));
    fireEvent.change(screen.getByLabelText("备注"), { target: { value: "不能重复也不能丢" } });
    fireEvent.click(screen.getByRole("button", { name: "保存修改" }));
    await waitFor(() => expect(captureClient.updateIdea).toHaveBeenCalledTimes(1));
    const operationId = vi.mocked(captureClient.updateIdea).mock.calls[0]?.[3];
    expect(operationId).toEqual(expect.any(String));
    first.unmount();

    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /详情可靠性/ }));
    expect(screen.getByLabelText("备注")).toHaveValue("不能重复也不能丢");
    await waitFor(() => expect(captureClient.updateIdea).toHaveBeenCalledTimes(2));
    expect(vi.mocked(captureClient.updateIdea).mock.calls[1]?.[3]).toBe(operationId);
  });

  it("空状态按钮聚焦快速记录输入框，搜索无结果使用独立文案", async () => {
    render(<IdeasPage />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.click(await screen.findByRole("button", { name: "记录一个想法" }));
    expect(input).toHaveFocus();

    fireEvent.change(screen.getByRole("textbox", { name: "搜索想法" }), { target: { value: "不存在" } });
    expect(await screen.findByText("没有匹配的想法")).toBeVisible();
  });

  it("点「移入回收站」直接移入，关闭详情、从列表消失并给撤销", async () => {
    ideas = [idea("待回收想法")];
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /\u5f85\u56de\u6536\u60f3\u6cd5/ }));
    const move = screen.getByRole("button", { name: "移入回收站" });
    fireEvent.click(move);
    fireEvent.click(move);
    expect(screen.queryByRole("group", { name: "确认想法移入回收站" })).not.toBeInTheDocument();
    await waitFor(() => expect(captureClient.trash).toHaveBeenCalledTimes(1));
    expect(await screen.findByRole("status", { name: "回收站提示" })).toHaveTextContent("「待回收想法」已移入回收站");
    expect(screen.queryByRole("heading", { name: "待回收想法" })).not.toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("button", { name: /待回收想法/ })).not.toBeInTheDocument());
    expect(screen.queryByText(/想法已离开当前筛选/)).not.toBeInTheDocument();
  });

  it("移入后点「撤销」按移入后的版本恢复，想法回到列表", async () => {
    ideas = [idea("想撤回的想法")];
    vi.mocked(captureClient.restoreFromTrash).mockImplementation(async (_store, target) => {
      ideas = ideas.map((item) =>
        item.id === target.id ? { ...item, version: item.version + 1, trashedAt: null } : item,
      );
      return { outcome: "committed" };
    });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /想撤回的想法/ }));
    fireEvent.click(screen.getByRole("button", { name: "移入回收站" }));
    const toast = await screen.findByRole("status", { name: "回收站提示" });
    fireEvent.click(within(toast).getByRole("button", { name: "撤销" }));
    await waitFor(() =>
      expect(captureClient.restoreFromTrash).toHaveBeenCalledWith(
        generation,
        expect.objectContaining({ id: ideas[0].id, version: 2 }),
      ),
    );
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent("已恢复「想撤回的想法」"),
    );
    expect(await screen.findByRole("button", { name: /想撤回的想法/ })).toBeVisible();
  });

  it("后端明确拒绝移入时留在原处，不显示撤销", async () => {
    ideas = [idea("被拒绝的想法")];
    vi.mocked(captureClient.trash).mockResolvedValueOnce({
      operationId: "70000000-0000-4000-8000-000000000002",
      outcome: "explicit_failed",
      rootKind: "idea",
      rootId: ideas[0].id,
      objectVersion: null,
      errorCode: "version_conflict",
      replayed: false,
    });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /被拒绝的想法/ }));
    fireEvent.click(screen.getByRole("button", { name: "移入回收站" }));
    expect(await screen.findByText("没能移入回收站，想法还在原处。")).toBeVisible();
    expect(screen.getByRole("heading", { name: "被拒绝的想法" })).toBeVisible();
    expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
  });

  it("有还没保存的替换截图时不移入回收站，先提示保存或取消替换", async () => {
    ideas = [idea("带新截图的想法")];
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /带新截图的想法/ }));
    const file = new File([new Uint8Array([137, 80, 78, 71])], "shot.png", { type: "image/png" });
    const target = document.querySelector<HTMLElement>(".idea-image-paste-target")!;
    fireEvent.paste(target, {
      clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: () => file }] },
    });
    expect(await screen.findByText(/新截图已预览/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "移入回收站" }));
    expect(await screen.findByText(/新截图还没保存；请先保存截图或取消替换，再移入回收站/)).toBeVisible();
    expect(captureClient.trash).not.toHaveBeenCalled();
    expect(screen.getByRole("heading", { name: "带新截图的想法" })).toBeVisible();
  });

  it("回收失败时保留抽屉与已编辑内容", async () => {
    ideas = [idea("不能丢的想法")];
    vi.mocked(captureClient.trash).mockRejectedValueOnce({ code: "storage_unavailable", detail: "写入失败" });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /\u4e0d\u80fd\u4e22\u7684\u60f3\u6cd5/ }));
    const title = screen.getByLabelText("标题");
    fireEvent.change(title, { target: { value: "未保存的标题" } });
    fireEvent.click(screen.getByRole("button", { name: "移入回收站" }));
    expect(await screen.findByText(/写入失败/)).toBeVisible();
    expect(title).toHaveValue("未保存的标题");
  });

  it("回收站可搜索、只读展示并恢复同一想法关联", async () => {
    const trashed = {
      ...idea("可恢复想法"),
      notes: "保留原文",
      tags: ["回归"],
      trashedAt: "2026-08-30T01:00:00Z",
      conversion: { id: "c1", targetType: "task", targetId: "t1" },
    };
    ideas = [trashed];
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: "回收站" }));
    fireEvent.change(screen.getByRole("textbox", { name: "搜索想法" }), { target: { value: "可恢复" } });
    fireEvent.click(await screen.findByRole("button", { name: /\u53ef\u6062\u590d\u60f3\u6cd5/ }));
    expect(screen.getByLabelText("标题")).toHaveAttribute("readonly");
    expect(screen.getByText(/task · t1/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "恢复想法" }));
    await waitFor(() =>
      expect(captureClient.restoreFromTrash).toHaveBeenCalledWith(
        generation,
        expect.objectContaining({ id: trashed.id }),
      ),
    );
    expect(await screen.findByText("想法已恢复")).toBeVisible();
  });

  it("自身转换移出inbox后立即读回精确关系，切全部不误报外窗", async () => {
    ideas = [idea("转换自身ACK")];
    const source = ideas[0];
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    vi.mocked(captureClient.convert).mockImplementationOnce(
      async (_store, _source, kind, _title, _body, _tags, binding) => {
        ideas = [
          {
            ...source,
            version: 2,
            status: "processed",
            conversion: {
              id: binding!.conversionId,
              targetType: kind,
              targetId: binding!.targetId,
              targetSnapshot: {
                title: source.title,
                lifecycle: "active",
                availability: "active",
                openHint: { route: "projects.management", targetId: binding!.targetId },
              },
            },
          },
        ];
        return {};
      },
    );
    render(<IdeasPage onOpenTarget={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: /转换自身ACK/ }));
    fireEvent.change(screen.getByLabelText("转换目标"), { target: { value: "project" } });
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await screen.findByRole("button", { name: "打开项目" });
    expect(screen.queryByText(/想法在其他窗口已更新/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "全部" }));
    await waitFor(() => expect(captureClient.listIdeas).toHaveBeenLastCalledWith(null, "", true));
    expect(screen.queryByText(/想法在其他窗口已更新/)).not.toBeInTheDocument();
    expect(captureClient.convert).toHaveBeenCalledTimes(1);
  });

  it.each(["processed", "archived"] as const)("自身状态%s移出筛选后按精确ACK读回同一详情", async (status) => {
    const source = idea("自身状态ACK");
    ideas = [source];
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    const mutate = vi.spyOn(captureClient, "status").mockImplementation(async (_store, frozen, target) => {
      ideas = [
        {
          ...source,
          version: frozen.version + 1,
          status: target as Idea["status"],
          preArchiveStatus: target === "archived" ? "inbox" : null,
        },
      ];
      return {};
    });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /自身状态ACK/ }));
    fireEvent.click(screen.getByRole("button", { name: status === "processed" ? "标为已处理" : "归档" }));
    await screen.findByText("想法状态已保存；权威详情已同步。");
    expect(screen.queryByText(/想法在其他窗口已更新/)).not.toBeInTheDocument();
    expect(
      within(screen.getByRole("heading", { name: "自身状态ACK" }).closest("aside")!).getByText(
        status === "processed" ? "已处理" : "已归档",
      ),
    ).toBeVisible();
    expect(mutate).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "全部" }));
    await waitFor(() => expect(captureClient.listIdeas).toHaveBeenLastCalledWith(null, "", true));
    expect(screen.queryByText(/想法在其他窗口已更新/)).not.toBeInTheDocument();
  });

  it("同tick回收在途阻止状态与转换第二写", async () => {
    ideas = [idea("同步准入")];
    let release: () => void = () => {};
    vi.spyOn(captureClient, "status").mockResolvedValue({});
    vi.spyOn(captureClient, "convert").mockResolvedValue({});
    vi.spyOn(captureClient, "trash").mockImplementation(
      () =>
        new Promise((resolve) => {
          release = () => resolve(undefined);
        }),
    );
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /同步准入/ }));
    const status = screen.getByRole("button", { name: "归档" });
    fireEvent.click(screen.getByRole("button", { name: "移入回收站" }));
    fireEvent.click(status);
    expect(captureClient.trash).toHaveBeenCalledTimes(1);
    expect(captureClient.status).not.toHaveBeenCalled();
    expect(captureClient.convert).not.toHaveBeenCalled();
    release();
    await waitFor(() => expect(screen.queryByRole("heading", { name: "同步准入" })).not.toBeInTheDocument());
  });

  it("状态ACK前刷新保S1且ACK后沿同ID下一base保存", async () => {
    const source = idea("状态S1");
    ideas = [source];
    let release!: () => void;
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    vi.spyOn(captureClient, "status").mockImplementationOnce(async (_store, frozen) => {
      ideas = [{ ...source, version: frozen.version + 1, status: "processed" }];
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      return {};
    });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /状态S1/ }));
    fireEvent.click(screen.getByRole("button", { name: "标为已处理" }));
    await waitFor(() => expect(captureClient.status).toHaveBeenCalledTimes(1));
    fireEvent.change(screen.getByLabelText("备注"), { target: { value: "S1持续输入" } });
    fireEvent.click(screen.getByRole("button", { name: "全部" }));
    await screen.findByRole("button", { name: /状态S1.*已处理/ });
    expect(screen.queryByText(/想法在其他窗口已更新/)).not.toBeInTheDocument();
    release();
    await screen.findByText("想法状态已保存；权威详情已同步。");
    expect(screen.getByLabelText("备注")).toHaveValue("S1持续输入");
    expect(
      Object.keys(localStorage)
        .map((key) => localStorage.getItem(key))
        .join(" "),
    ).toContain('"baseVersion":2');
    vi.mocked(captureClient.updateIdea).mockImplementationOnce(async (_store, frozen) => {
      expect(frozen.id).toBe(source.id);
      expect(frozen.version).toBe(2);
      return {};
    });
    fireEvent.click(screen.getByRole("button", { name: "保存修改" }));
    await waitFor(() => expect(captureClient.updateIdea).toHaveBeenCalledTimes(1));
  });

  it.each(["higher-version", "wrong-prearchive", "changed-relation"])("状态读回拒绝外部不匹配：%s", async (fault) => {
    const source = idea("状态绑定");
    ideas = [source];
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    vi.spyOn(captureClient, "status").mockImplementationOnce(async () => {
      ideas = [
        {
          ...source,
          version: fault === "higher-version" ? 3 : 2,
          status: "archived",
          preArchiveStatus: fault === "wrong-prearchive" ? "processed" : "inbox",
          conversion:
            fault === "changed-relation"
              ? { id: crypto.randomUUID(), targetType: "project", targetId: crypto.randomUUID() }
              : null,
        },
      ];
      return {};
    });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /状态绑定/ }));
    fireEvent.click(screen.getByRole("button", { name: "归档" }));
    await screen.findByText(/状态详情存在外部版本或绑定冲突/);
    expect(
      within(screen.getByRole("heading", { name: "状态绑定" }).closest("aside")!).getByText("待整理"),
    ).toBeVisible();
    expect(captureClient.status).toHaveBeenCalledTimes(1);
    expect(screen.queryByText("想法状态已保存；权威详情已同步。")).not.toBeInTheDocument();
  });

  it("状态ACK读回失败只读核原状态操作，控件匹配既有44规则", async () => {
    const source = idea("状态同步失败");
    ideas = [source];
    vi.spyOn(captureClient, "getIdea")
      .mockRejectedValueOnce(new Error("isolated status read failure"))
      .mockImplementation(async () => ideas[0]);
    vi.spyOn(captureClient, "status").mockImplementationOnce(async () => {
      ideas = [{ ...source, version: 2, status: "processed" }];
      return {};
    });
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /状态同步失败/ }));
    fireEvent.click(screen.getByRole("button", { name: "标为已处理" }));
    await screen.findByText(/状态操作已提交，详情待同步：/);
    const control = screen.getByRole("button", { name: "核对原状态操作" });
    expect(control.closest(".idea-editor-image-actions")).not.toBeNull();
    expect(parseFloat(getComputedStyle(control).minHeight)).toBeGreaterThanOrEqual(44);
    fireEvent.click(control);
    await screen.findByText("想法状态已保存；权威详情已同步。");
    expect(captureClient.status).toHaveBeenCalledTimes(1);
    expect(captureClient.operation).not.toHaveBeenCalled();
  });

  it("恢复先走restore，失ACK重挂后同op/base/冻结processed只重放set-status", async () => {
    const source = {
      ...idea("恢复归档前状态"),
      version: 3,
      status: "archived" as const,
      preArchiveStatus: "processed",
    };
    ideas = [source];
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    const restore = vi.spyOn(captureClient, "restore").mockImplementationOnce(async () => {
      ideas = [{ ...source, version: 4, status: "processed", preArchiveStatus: null }];
      throw { code: "transport_error", detail: "lost restore ACK" };
    });
    const status = vi.spyOn(captureClient, "status").mockResolvedValue({});
    vi.mocked(captureClient.operation).mockImplementation(async (operationId) => ({
      operationId,
      outcome: "committed",
      commitSeq: 4,
      errorCode: null,
      resultCanonical: null,
    }));
    const old = render(<IdeasPage />);
    fireEvent.click(screen.getByRole("button", { name: "全部" }));
    fireEvent.click(await screen.findByRole("button", { name: /恢复归档前状态.*已归档/ }));
    fireEvent.click(screen.getByRole("button", { name: "恢复归档前状态" }));
    await screen.findByText(/状态结果待确认/);
    const op = restore.mock.calls[0][2]!;
    old.unmount();
    render(<IdeasPage />);
    fireEvent.click(screen.getByRole("button", { name: "全部" }));
    fireEvent.click(await screen.findByRole("button", { name: /恢复归档前状态.*已处理/ }));
    expect(restore).toHaveBeenCalledTimes(1);
    expect(status).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "核对原状态操作" }));
    await screen.findByText("想法状态已保存；权威详情已同步。");
    expect(status).toHaveBeenCalledExactlyOnceWith(
      generation,
      expect.objectContaining({ id: source.id, version: 3 }),
      "processed",
      op,
    );
    expect(restore).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem(`jisi.recovery.v1.${op}`)).toBeNull();
    expect(ideas[0].version).toBe(4);
  });

  it("想法转换先展示权威预览，只有二次显式确认才派发", async () => {
    ideas = [idea("待转换想法")];
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /待转换想法/ }));
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    expect(captureClient.convert).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent("同一事务");
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await waitFor(() => expect(captureClient.convert).toHaveBeenCalledTimes(1));
  });

  it.each(["higher-version", "wrong-relation", "changed-source"])("转换ACK拒绝非本次权威快照：%s", async (fault) => {
    const source = idea("绑定不能猜成功");
    ideas = [source];
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    vi.mocked(captureClient.convert).mockImplementationOnce(
      async (_store, _source, kind, _title, _body, _tags, binding) => {
        ideas = [
          {
            ...source,
            version: fault === "higher-version" ? 3 : 2,
            notes: fault === "changed-source" ? "外部改变" : source.notes,
            status: "processed",
            conversion: {
              id: fault === "wrong-relation" ? crypto.randomUUID() : binding!.conversionId,
              targetType: kind,
              targetId: binding!.targetId,
            },
          },
        ];
        return {};
      },
    );
    render(<IdeasPage onOpenTarget={vi.fn()} />);
    fireEvent.click(await screen.findByRole("button", { name: /绑定不能猜成功/ }));
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await screen.findByText(/转换详情存在外部版本或绑定冲突/);
    expect(screen.getByLabelText("备注")).toHaveValue("");
    expect(screen.queryByRole("button", { name: "打开任务" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "核对原转换" })).toBeEnabled();
    expect(captureClient.convert).toHaveBeenCalledTimes(1);
    const entries = Object.keys(localStorage).filter((key) => key.startsWith("jisi.recovery.v1."));
    expect(entries).toHaveLength(1);
    const journal = JSON.parse(localStorage.getItem(entries[0])!);
    expect(journal.state).toBe("sync_pending");
    expect(journal.binding).not.toHaveProperty("notes");
  });

  it("转换ACK后读回失败可原身份只读核对，S1和精确下一base保持", async () => {
    const source = idea("已提交待同步");
    ideas = [source];
    let release!: () => void;
    const get = vi
      .spyOn(captureClient, "getIdea")
      .mockRejectedValueOnce(new Error("isolated read failure"))
      .mockImplementation(async () => ideas[0]);
    vi.mocked(captureClient.convert).mockImplementationOnce(
      async (_store, _source, kind, _title, _body, _tags, binding) => {
        ideas = [
          {
            ...source,
            version: 2,
            status: "processed",
            conversion: { id: binding!.conversionId, targetType: kind, targetId: binding!.targetId },
          },
        ];
        await new Promise<void>((resolve) => {
          release = resolve;
        });
        return {};
      },
    );
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /已提交待同步/ }));
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await waitFor(() => expect(captureClient.convert).toHaveBeenCalledTimes(1));
    fireEvent.change(screen.getByLabelText("备注"), { target: { value: "later S1" } });
    release();
    await screen.findByText(/转换已提交，详情待同步：/);
    const binding = vi.mocked(captureClient.convert).mock.calls[0][6]!;
    expect(localStorage.getItem(`jisi.recovery.v1.${binding.operationId}`)).toContain('"sync_pending"');
    const control = screen.getByRole("button", { name: "核对原转换" });
    expect(control.closest(".idea-editor-image-actions")).not.toBeNull();
    expect(parseFloat(getComputedStyle(control).minHeight)).toBeGreaterThanOrEqual(44);
    fireEvent.click(control);
    await screen.findByText("想法已原子转换；权威详情已同步。");
    expect(get).toHaveBeenCalledTimes(2);
    expect(captureClient.convert).toHaveBeenCalledTimes(1);
    expect(captureClient.operation).not.toHaveBeenCalled();
    expect(screen.getByLabelText("备注")).toHaveValue("later S1");
    expect(localStorage.getItem(`jisi.recovery.v1.${binding.operationId}`)).toBeNull();
    expect(
      Object.keys(localStorage)
        .map((key) => localStorage.getItem(key))
        .join(" "),
    ).toContain('"baseVersion":2');
    vi.mocked(captureClient.updateIdea).mockImplementationOnce(async (_store, frozen) => {
      expect(frozen.version).toBe(2);
      return {};
    });
    fireEvent.click(screen.getByRole("button", { name: "保存修改" }));
    await waitFor(() => expect(captureClient.updateIdea).toHaveBeenCalledTimes(1));
  });

  it("转换ACK未知只核原operation并原请求重放，不换对象身份", async () => {
    const source = idea("转换失ACK");
    ideas = [source];
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    vi.mocked(captureClient.convert)
      .mockImplementationOnce(async (_store, _source, kind, _title, _body, _tags, binding) => {
        ideas = [
          {
            ...source,
            status: "processed",
            version: 2,
            conversion: { id: binding!.conversionId, targetType: kind, targetId: binding!.targetId },
          },
        ];
        throw { code: "transport_error", detail: "lost ACK" };
      })
      .mockResolvedValue({});
    vi.mocked(captureClient.operation).mockImplementation(async (operationId) => ({
      operationId,
      outcome: "committed",
      commitSeq: 2,
      errorCode: null,
      resultCanonical: null,
    }));
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /转换失ACK/ }));
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await screen.findByText(/转换结果待确认/);
    fireEvent.click(screen.getByRole("button", { name: "核对原转换" }));
    await screen.findByText("想法已原子转换；权威详情已同步。");
    const calls = vi.mocked(captureClient.convert).mock.calls;
    expect(calls).toHaveLength(2);
    expect(calls[1][6]).toEqual(calls[0][6]);
    expect(calls[1][1].version).toBe(1);
    expect(captureClient.operation).toHaveBeenCalledExactlyOnceWith(calls[0][6]!.operationId);
    expect(ideas).toHaveLength(1);
    expect(ideas[0].version).toBe(2);
  });

  it("转换未知重挂只保原记录，显式核对已processed原ID后不创建新关系", async () => {
    const source = idea("重挂原转换");
    ideas = [source];
    vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    vi.mocked(captureClient.convert)
      .mockImplementationOnce(async (_store, _source, kind, _title, _body, _tags, binding) => {
        ideas = [
          {
            ...source,
            status: "processed",
            version: 2,
            conversion: { id: binding!.conversionId, targetType: kind, targetId: binding!.targetId },
          },
        ];
        throw { code: "transport_error", detail: "lost ACK" };
      })
      .mockResolvedValue({});
    vi.mocked(captureClient.operation).mockImplementation(async (operationId) => ({
      operationId,
      outcome: "committed",
      commitSeq: 2,
      errorCode: null,
      resultCanonical: null,
    }));
    const old = render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /重挂原转换/ }));
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await screen.findByText(/转换结果待确认/);
    const binding = vi.mocked(captureClient.convert).mock.calls[0][6]!;
    old.unmount();
    render(<IdeasPage />);
    fireEvent.click(screen.getByRole("button", { name: "全部" }));
    fireEvent.click(await screen.findByRole("button", { name: /重挂原转换/ }));
    await screen.findByRole("button", { name: "核对原转换" });
    expect(captureClient.convert).toHaveBeenCalledTimes(1);
    expect(captureClient.operation).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "核对原转换" }));
    await screen.findByText("想法已原子转换；权威详情已同步。");
    expect(captureClient.convert).toHaveBeenCalledTimes(2);
    expect(vi.mocked(captureClient.convert).mock.calls[1][6]).toEqual(binding);
    expect(localStorage.getItem(`jisi.recovery.v1.${binding.operationId}`)).toBeNull();
    expect(ideas[0].conversion!.id).toBe(binding.conversionId);
  });

  it("转换读回遇换代不推进旧详情，原身份与S1仍可核对", async () => {
    const source = idea("换代保护转换");
    ideas = [source];
    const get = vi.spyOn(captureClient, "getIdea").mockImplementation(async () => ideas[0]);
    vi.mocked(captureClient.convert).mockImplementationOnce(
      async (_store, _source, kind, _title, _body, _tags, binding) => {
        ideas = [
          {
            ...source,
            version: 2,
            status: "processed",
            conversion: { id: binding!.conversionId, targetType: kind, targetId: binding!.targetId },
          },
        ];
        vi.mocked(tauriWorkbenchClient.bootstrap).mockResolvedValue({
          storeGeneration: "40000000-0000-4000-8000-000000000002",
          references: { projects: [], areas: [], taskTypes: [], readBoundary: 2 },
          home: { groups: [], readBoundary: 2 },
        });
        return {};
      },
    );
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /换代保护转换/ }));
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await screen.findByText(/数据存储已换代；原转换身份与本地输入保留/);
    expect(get).not.toHaveBeenCalled();
    expect(screen.queryByText("想法已原子转换；权威详情已同步。")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "核对原转换" })).toBeEnabled();
  });

  it("I01 生产预览选择目标后取消保持零转换且关闭重开不变", async () => {
    const source = { ...idea("取消转换仍保留"), notes: "来源正文", tags: ["来源"] };
    ideas = [source];
    const firstPage = render(<IdeasPage />);

    fireEvent.click(await screen.findByRole("button", { name: /取消转换仍保留/ }));
    fireEvent.change(screen.getByRole("combobox", { name: "转换目标" }), { target: { value: "project" } });
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    expect(screen.getByRole("alert")).toHaveTextContent("同一事务");
    expect(captureClient.convert).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(captureClient.convert).not.toHaveBeenCalled();
    expect(ideas).toEqual([source]);
    expect(ideas[0]).toMatchObject({ version: 1, status: "inbox", conversion: null });
    expect(Array.from({ length: localStorage.length }, (_, index) => localStorage.key(index))).not.toContain(
      expect.stringContaining("idea.convert"),
    );

    firstPage.unmount();
    render(<IdeasPage />);
    fireEvent.click(await screen.findByRole("button", { name: /取消转换仍保留/ }));
    expect(screen.getAllByText("待整理").length).toBeGreaterThanOrEqual(2);
    expect(screen.getByLabelText("标题")).toHaveValue(source.title);
    expect(screen.getByLabelText("备注")).toHaveValue(source.notes);
    expect(screen.getByLabelText("标签")).toHaveValue("来源");
    expect(captureClient.convert).not.toHaveBeenCalled();

    // Reverse-binding oracle: confirmation must dispatch exactly once. If the
    // production Cancel button is accidentally bound to confirm, the zero-call
    // assertion above fails before this positive control can pass.
    fireEvent.change(screen.getByRole("combobox", { name: "转换目标" }), { target: { value: "project" } });
    fireEvent.click(screen.getByRole("button", { name: "预览转换" }));
    fireEvent.click(screen.getByRole("button", { name: "确认创建并转换" }));
    await waitFor(() => expect(captureClient.convert).toHaveBeenCalledTimes(1));
    expect(captureClient.convert).toHaveBeenCalledWith(
      generation,
      expect.objectContaining({ id: source.id, version: 1 }),
      "project",
      source.title,
      "",
      source.tags,
      expect.objectContaining({
        operationId: expect.any(String),
        conversionId: expect.any(String),
        targetId: expect.any(String),
      }),
    );
  });
});
