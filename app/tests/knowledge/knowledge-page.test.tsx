import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { KnowledgePage } from "../../src/features/knowledge/knowledge-page";
import type {
  KnowledgeCard,
  KnowledgeClient,
  KnowledgeDraft,
  KnowledgeList,
  KnowledgeOperationResult,
  KnowledgePayload,
} from "../../src/features/knowledge/knowledge-client";
import "../../src/styles.css";
import { writeJournal } from "../../src/features/capture/recovery-journal";

const generation = "40000000-0000-4000-8000-000000000001";
const task = {
  id: "30000000-0000-4000-8000-000000000001",
  title: "关联任务",
  status: "todo" as const,
  priority: "normal" as const,
  timePlan: { kind: "unscheduled" as const, date: null },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-08-30T00:00:00Z",
};
const committed: KnowledgeOperationResult = {
  operationId: "50000000-0000-4000-8000-000000000001",
  status: "committed",
  knowledgeVersion: 1,
  commitSeq: 4,
  errorCode: null,
  reconcileAfter: null,
};

function fakeClient(initial: KnowledgeCard[] = []) {
  let cards = [...initial];
  const trashedCards: typeof cards = [];
  let draft: KnowledgeDraft | null = null;
  const listValue = (query: string, archived: boolean): KnowledgeList => ({
    cards: cards
      .filter(
        (card) =>
          card.archived === archived &&
          [card.title, card.body, ...card.tags, ...card.links.map((link) => `${link.label ?? ""} ${link.url}`)]
            .join(" ")
            .toLowerCase()
            .includes(query.toLowerCase()),
      )
      .map((card) => ({
        id: card.cardId,
        title: card.title,
        bodyPreview: card.body,
        tags: card.tags,
        archived: card.archived,
        version: card.version,
        hasDraft: draft?.cardId === card.cardId,
        updatedAt: "2026-08-30T00:00:00Z",
      })),
    unsavedDrafts:
      draft && !cards.some((card) => card.cardId === draft?.cardId)
        ? [
            {
              cardId: draft.cardId,
              draftId: draft.draftId,
              title: draft.payload.title || "未命名草稿",
              updatedAt: draft.updatedAt,
            },
          ]
        : [],
    searchMode: "authoritative_source_fallback",
    readBoundary: 1,
  });
  const client: KnowledgeClient = {
    bootstrapContext: vi.fn(async () => ({ storeGeneration: generation, projects: [], tasks: [task] })),
    list: vi.fn(async (query, archived) => listValue(query, archived)),
    get: vi.fn(async (cardId) => {
      const card = cards.find((item) => item.cardId === cardId);
      if (card) return { ...card, draft: draft?.cardId === cardId ? draft : null };
      if (draft?.cardId === cardId)
        return {
          cardId,
          version: 0,
          title: "",
          body: "",
          links: [],
          tags: [],
          relations: [],
          archived: false,
          draft,
          readBoundary: 1,
        };
      throw { code: "not_found", detail: "card missing" };
    }),
    saveDraft: vi.fn(async (_generation, draftId, cardId, _expected, baseVersion, payload) => {
      draft = {
        draftId,
        cardId,
        baseVersion,
        payload,
        pendingOperationId: null,
        pendingPayload: null,
        state: "editing",
        version: (draft?.version ?? 0) + 1,
        updatedAt: "2026-08-30T00:00:00Z",
      };
    }),
    discardDraft: vi.fn(async () => {
      draft = null;
    }),
    rebaseDraft: vi.fn(async (_generation, _draftId, _version, newBaseVersion) => {
      if (draft) draft = { ...draft, baseVersion: newBaseVersion, version: draft.version + 1 };
    }),
    save: vi.fn(
      async (_generation, _draftId, _draftVersion, cardId, baseVersion, _operationId, payload: KnowledgePayload) => {
        cards = cards
          .filter((item) => item.cardId !== cardId)
          .concat({
            cardId,
            version: baseVersion + 1,
            title: payload.title,
            body: payload.body,
            links: payload.links,
            tags: payload.tags,
            relations: payload.relations,
            archived: false,
            draft: null,
            readBoundary: 2,
          });
        draft = null;
        return { ...committed, knowledgeVersion: baseVersion + 1 };
      },
    ),
    reconcile: vi.fn(async () => committed),
    archive: vi.fn(async (_generation, cardId) => {
      cards = cards.map((card) =>
        card.cardId === cardId ? { ...card, archived: true, version: card.version + 1 } : card,
      );
    }),
    restore: vi.fn(async (_generation, cardId) => {
      cards = cards.map((card) =>
        card.cardId === cardId ? { ...card, archived: false, version: card.version + 1 } : card,
      );
    }),
    moveToTrash: vi.fn(async (_generation, binding, operationId) => {
      trashedCards.push(...cards.filter((card) => card.cardId === binding.rootId));
      cards = cards.filter((card) => card.cardId !== binding.rootId);
      return {
        operationId,
        outcome: "committed" as const,
        rootKind: binding.rootKind,
        rootId: binding.rootId,
        objectVersion: binding.objectVersion + 1,
        errorCode: null,
        replayed: false,
      };
    }),
    restoreFromTrash: vi.fn(async (_generation, binding) => {
      const back = trashedCards.find((card) => card.cardId === binding.rootId);
      if (back) cards = [...cards, back];
      return {
        operationId: "70000000-0000-4000-8000-0000000000aa",
        outcome: back ? ("committed" as const) : ("explicit_failed" as const),
        rootKind: binding.rootKind,
        rootId: binding.rootId,
        objectVersion: back ? binding.objectVersion + 1 : null,
        errorCode: back ? null : "not_found",
        replayed: false,
      };
    }),
    getTrashOperation: vi.fn(async () => null),
    uploadImage: vi.fn(async (mimeType, dataBase64: string) => ({
      assetDigest: "a".repeat(63) + String(dataBase64.length % 10),
      objectKey: `${"a".repeat(63)}${dataBase64.length % 10}.png`,
      mimeType,
      byteLength: 12,
      width: 2,
      height: 2,
    })),
    readImage: vi.fn(async (objectKey: string) => ({
      objectKey,
      mimeType: "image/png",
      byteLength: 12,
      dataBase64: "iVBORw0KGgo=",
    })),
  };
  return client;
}

const existing: KnowledgeCard = {
  cardId: "60000000-0000-4000-8000-000000000001",
  version: 1,
  title: "SQLite 原子迁移",
  body: "知识卡正文",
  links: [],
  tags: ["SQLite"],
  relations: [],
  archived: false,
  draft: null,
  readBoundary: 1,
};

describe("KnowledgePage", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    Object.assign(navigator, { clipboard: { writeText: vi.fn(async () => undefined) } });
  });

  it("想法知识目标只打开同ID的成功版，不把v0草稿当转换结果", async () => {
    const client = fakeClient([existing]);
    const consumed = vi.fn();
    render(
      <KnowledgePage
        client={client}
        openTarget={{
          requestId: "knowledge-nav-1",
          storeGeneration: generation,
          hint: { route: "knowledge.editor", targetId: existing.cardId },
        }}
        onTargetConsumed={consumed}
      />,
    );
    await waitFor(() => expect(screen.getByLabelText("知识卡标题")).toHaveValue(existing.title));
    expect(consumed).toHaveBeenCalledExactlyOnceWith("knowledge-nav-1");
    expect(client.get).toHaveBeenCalledWith(existing.cardId);
    fireEvent.click(screen.getByRole("button", { name: "关闭知识卡" }));
    expect(screen.queryByLabelText("知识卡标题")).not.toBeInTheDocument();
  });

  it("converted目标关闭后旧bootstrap不能重新打开trash恢复目标", async () => {
    localStorage.clear();
    const client = fakeClient([existing]);
    const other = "60000000-0000-4000-8000-000000000099";
    writeJournal(
      "trash.move.knowledge_card",
      "50000000-0000-4000-8000-000000000099",
      generation,
      { rootKind: "knowledge_card", rootId: other, objectVersion: 1 },
      "result_unknown",
    );
    let release!: (value: KnowledgeList) => void;
    vi.mocked(client.list).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    );
    render(
      <KnowledgePage
        client={client}
        openTarget={{
          requestId: "before-bootstrap-list",
          storeGeneration: generation,
          hint: { route: "knowledge.editor", targetId: existing.cardId },
        }}
      />,
    );
    await waitFor(() => expect(screen.getByLabelText("知识卡标题")).toHaveValue(existing.title));
    fireEvent.click(screen.getByRole("button", { name: "关闭知识卡" }));
    await act(async () =>
      release({ cards: [], unsavedDrafts: [], searchMode: "authoritative_source_fallback", readBoundary: 1 }),
    );
    expect(screen.queryByLabelText("知识卡标题")).not.toBeInTheDocument();
    expect(vi.mocked(client.get).mock.calls.every(([id]) => id === existing.cardId)).toBe(true);
    localStorage.clear();
  });

  it("列表和编辑器不出现多余的「搜索」「知识卡」字样和空计数", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: new RegExp(existing.title) }));
    await waitFor(() => expect(screen.getByLabelText("知识卡标题")).toHaveValue(existing.title));
    expect(screen.getByLabelText("搜索知识卡")).toBeVisible();
    expect(screen.queryByText("搜索")).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { level: 2, name: "知识卡" })).not.toBeInTheDocument();
    expect(screen.queryByText(/0 \/ 30/)).not.toBeInTheDocument();
  });

  it("真实空库只显示完整知识卡入口和一句白话说明", async () => {
    render(<KnowledgePage client={fakeClient()} />);
    expect(await screen.findByText("还没有知识卡")).toBeVisible();
    expect(screen.getByText(/一张卡一个要点/)).toBeVisible();
    expect(screen.queryByText("Obsidian 写入")).not.toBeInTheDocument();
  });

  it("只有标题不能显式保存，正文后可聚合保存", async () => {
    const client = fakeClient();
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一张知识卡" }));
    fireEvent.change(screen.getByLabelText("知识卡标题"), { target: { value: "只有标题" } });
    expect(screen.getByRole("button", { name: "保存知识卡" })).toBeDisabled();
    fireEvent.change(screen.getByLabelText("知识卡正文"), { target: { value: "有实质正文" } });
    fireEvent.change(screen.getByLabelText("知识卡标签"), { target: { value: "本地, SQLite" } });
    expect(screen.queryByLabelText("关联任务")).not.toBeInTheDocument();
    expect(screen.getByText("还没关联")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "修改" }));
    fireEvent.click(screen.getByLabelText("关联任务"));
    expect(screen.getByText("任务 1")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "保存知识卡" }));
    await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
    expect(vi.mocked(client.save).mock.calls[0][6].relations).toEqual([
      expect.objectContaining({ targetType: "task", targetId: task.id }),
    ]);
    expect(await screen.findByText("知识卡 v1 已保存")).toBeVisible();
    expect((await screen.findAllByText("只有标题"))[0]).toBeVisible();
  });

  it("关闭新卡只持久化 durable draft，重开仍可继续", async () => {
    const client = fakeClient();
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一张知识卡" }));
    fireEvent.change(screen.getByLabelText("知识卡标题"), { target: { value: "跨重启草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭知识卡" }));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
    expect(client.save).not.toHaveBeenCalled();
    expect(await screen.findByText("跨重启草稿")).toBeVisible();
  });

  it("未输入内容直接关闭不会制造空卡或空草稿", async () => {
    const client = fakeClient();
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一张知识卡" }));
    fireEvent.click(screen.getByRole("button", { name: "关闭知识卡" }));
    await waitFor(() => expect(screen.getByText("还没有知识卡")).toBeVisible());
    expect(client.saveDraft).not.toHaveBeenCalled();
    expect(client.save).not.toHaveBeenCalled();
  });

  it("搜索覆盖正文与标签并明确使用权威源降级", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    await screen.findByText(existing.title);
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "sqlite" } });
    await waitFor(() => expect(client.list).toHaveBeenLastCalledWith("sqlite", false));
  });

  it("最新搜索成功不被旧成功/旧失败覆盖，当前失败后新成功恢复列表", async () => {
    const client = fakeClient([existing]);
    const original = client.list;
    let resolveOld!: (value: KnowledgeList) => void;
    let rejectOld!: (cause: unknown) => void;
    client.list = vi.fn((query, archived) =>
      query === "old"
        ? new Promise<KnowledgeList>((resolve) => {
            resolveOld = resolve;
          })
        : query === "old-error"
          ? new Promise<KnowledgeList>((_resolve, reject) => {
              rejectOld = reject;
            })
          : query === "fail"
            ? Promise.reject({ code: "storage_unavailable", detail: "search failed" })
            : original(query, archived),
    );
    render(<KnowledgePage client={client} />);
    await screen.findByText(existing.title);
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "old" } });
    await waitFor(() => expect(resolveOld).toBeTypeOf("function"));
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "sqlite" } });
    await waitFor(() => expect(client.list).toHaveBeenLastCalledWith("sqlite", false));
    await act(async () =>
      resolveOld({ cards: [], unsavedDrafts: [], searchMode: "authoritative_source_fallback", readBoundary: 1 }),
    );
    expect(screen.getByText(existing.title)).toBeVisible();
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "old-error" } });
    await waitFor(() => expect(rejectOld).toBeTypeOf("function"));
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "sqlite" } });
    await waitFor(() => expect(client.list).toHaveBeenLastCalledWith("sqlite", false));
    await act(async () => rejectOld({ code: "storage_unavailable", detail: "stale error" }));
    expect(screen.queryByText("无法加载本地知识库")).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "fail" } });
    await screen.findByText("无法加载本地知识库");
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "sqlite" } });
    await waitFor(() => expect(screen.getByText(existing.title)).toBeVisible());
    expect(screen.queryByText("无法加载本地知识库")).not.toBeInTheDocument();
  });

  it("bootstrap在途改搜索仍加载新意图，旧实例失败不污染重挂实例", async () => {
    const client = fakeClient([existing]);
    const bootstrap = client.bootstrapContext;
    let release!: () => void;
    client.bootstrapContext = vi.fn(
      () =>
        new Promise<Awaited<ReturnType<typeof bootstrap>>>((resolve) => {
          release = () => {
            void bootstrap().then(resolve);
          };
        }),
    );
    const view = render(<KnowledgePage client={client} />);
    fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "sqlite" } });
    await act(async () => release());
    await waitFor(() => expect(client.list).toHaveBeenCalledWith("sqlite", false));
    expect(await screen.findByText(existing.title)).toBeVisible();
    let rejectOld!: (cause: unknown) => void;
    client.list = vi.fn(
      () =>
        new Promise<KnowledgeList>((_resolve, reject) => {
          rejectOld = reject;
        }),
    );
    fireEvent.click(screen.getByRole("button", { name: "查看归档" }));
    await waitFor(() => expect(client.list).toHaveBeenCalledWith("sqlite", true));
    view.unmount();
    render(<KnowledgePage client={fakeClient([existing])} />);
    await screen.findByText(existing.title);
    await act(async () => rejectOld({ code: "storage_unavailable", detail: "old mount" }));
    expect(screen.queryByText("无法加载本地知识库")).not.toBeInTheDocument();
    expect(screen.getByText(existing.title)).toBeVisible();
  });

  it("归档不会删除正文，归档列表可恢复", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.click(await screen.findByRole("button", { name: "归档知识卡" }));
    await waitFor(() => expect(client.archive).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: "查看归档" }));
    fireEvent.click(await screen.findByText(existing.title));
    expect(await screen.findByDisplayValue("知识卡正文")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "恢复知识卡" }));
    await waitFor(() => expect(client.restore).toHaveBeenCalledTimes(1));
  });

  it("知识卡点「移入回收站」直接移入，双击只写一次，用 camelCase CAS", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    const button = await screen.findByRole("button", { name: "移入回收站" });
    fireEvent.click(button);
    fireEvent.click(button);
    expect(screen.queryByRole("group", { name: "确认危险操作" })).not.toBeInTheDocument();
    await waitFor(() => expect(client.moveToTrash).toHaveBeenCalledTimes(1));
    expect(client.moveToTrash).toHaveBeenCalledWith(
      generation,
      { rootKind: "knowledge_card", rootId: existing.cardId, objectVersion: existing.version },
      expect.any(String),
    );
    await waitFor(() => expect(screen.getByText("还没有知识卡")).toBeVisible());
    expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(`「${existing.title}」已移入回收站`);
  });

  it("移入后点「撤销」按移入后的版本恢复，知识卡回到列表", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    const toast = await screen.findByRole("status", { name: "回收站提示" });
    fireEvent.click(within(toast).getByRole("button", { name: "撤销" }));
    await waitFor(() =>
      expect(client.restoreFromTrash).toHaveBeenCalledWith(generation, {
        rootKind: "knowledge_card",
        rootId: existing.cardId,
        objectVersion: existing.version + 1,
      }),
    );
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(`已恢复「${existing.title}」`),
    );
    expect(await screen.findByText(existing.title, { selector: ".knowledge-card-row strong" })).toBeVisible();
  });

  it("撤销的回包丢失时不说「没能撤销」，而是说明结果不明并刷新列表", async () => {
    const client = fakeClient([existing]);
    vi.mocked(client.restoreFromTrash!).mockRejectedValueOnce({ code: "transport_error", detail: "lost" });
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    const listCalls = vi.mocked(client.list).mock.calls.length;
    fireEvent.click(
      within(await screen.findByRole("status", { name: "回收站提示" })).getByRole("button", { name: "撤销" }),
    );
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(
        `没能确认是否已撤销「${existing.title}」，列表已刷新`,
      ),
    );
    await waitFor(() => expect(vi.mocked(client.list).mock.calls.length).toBeGreaterThan(listCalls));
    fireEvent.click(screen.getByRole("button", { name: "知道了" }));
    expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
  });

  it("知识卡移入明确失败不从视图消失", async () => {
    const client = fakeClient([existing]);
    vi.mocked(client.moveToTrash).mockResolvedValueOnce({
      operationId: "70000000-0000-4000-8000-000000000003",
      outcome: "explicit_failed",
      rootKind: "knowledge_card",
      rootId: existing.cardId,
      objectVersion: null,
      errorCode: "version_conflict",
      replayed: false,
    });
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    expect(await screen.findByText(/知识卡仍保留在当前视图/)).toBeVisible();
    expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
    expect(screen.getByDisplayValue(existing.body)).toBeVisible();
  });

  it("移入结果未知时编辑被锁住，但对账和重试按钮仍可用", async () => {
    const client = fakeClient([existing]);
    vi.mocked(client.moveToTrash).mockRejectedValueOnce({ code: "transport_error", detail: "lost" });
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    expect(await screen.findByRole("button", { name: "对账移入操作" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "使用原操作重试移入" })).toBeEnabled();
    expect(screen.getByLabelText("知识卡正文")).toBeDisabled();
    localStorage.clear();
  });

  it("知识卡草稿归档必须二次确认，取消零写且双击只派发一次", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.change(await screen.findByLabelText("知识卡正文"), { target: { value: "归档前草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "归档知识卡" }));
    expect(client.archive).not.toHaveBeenCalled();
    expect(screen.getByRole("group", { name: "确认危险操作" })).toHaveTextContent("你刚才的修改会先保留下来");
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(client.archive).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "归档知识卡" }));
    const confirm = screen.getByRole("button", { name: "确认归档" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() => expect(client.archive).toHaveBeenCalledTimes(1));
  });

  describe("自动保存", () => {
    it("新建卡片填好标题和正文后自动保存，没有保存按钮", async () => {
      const client = fakeClient([existing]);
      render(<KnowledgePage client={client} autoSaveDelayMs={20} />);
      fireEvent.click(await screen.findByRole("button", { name: "新建知识卡" }));
      fireEvent.change(await screen.findByLabelText("知识卡标题"), { target: { value: "自动保存的卡" } });
      fireEvent.change(screen.getByLabelText("知识卡正文"), { target: { value: "正文" } });
      await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
      expect(vi.mocked(client.save).mock.calls[0][6]).toMatchObject({ title: "自动保存的卡", body: "正文" });
      expect(screen.queryByRole("button", { name: "保存知识卡" })).not.toBeInTheDocument();
    });

    it("只写正文时说明还差标题，并保留放弃修改", async () => {
      const client = fakeClient([existing]);
      render(<KnowledgePage client={client} autoSaveDelayMs={20} />);
      fireEvent.click(await screen.findByRole("button", { name: "新建知识卡" }));
      fireEvent.change(await screen.findByLabelText("知识卡正文"), { target: { value: "只有正文" } });
      expect(await screen.findByText("还差标题，填好后会自动保存")).toBeVisible();
      expect(screen.getByRole("button", { name: "放弃修改" })).toBeVisible();
      await new Promise((resolve) => setTimeout(resolve, 80));
      expect(client.save).not.toHaveBeenCalled();
      // Incomplete input is still kept on disk as a draft so a crash cannot lose it.
      await waitFor(() => expect(client.saveDraft).toHaveBeenCalled());
      expect(vi.mocked(client.saveDraft).mock.calls.at(-1)?.[5]).toMatchObject({ body: "只有正文" });
    });

    it("刚输入就归档：先把最新输入存下来再归档", async () => {
      const client = fakeClient([existing]);
      render(<KnowledgePage client={client} autoSaveDelayMs={60_000} />);
      fireEvent.click(await screen.findByText(existing.title));
      fireEvent.change(await screen.findByLabelText("知识卡正文"), { target: { value: "归档前最后一句" } });
      fireEvent.click(screen.getByRole("button", { name: "归档知识卡" }));
      fireEvent.click(screen.getByRole("button", { name: "确认归档" }));
      await waitFor(() => expect(client.archive).toHaveBeenCalledTimes(1));
      expect(vi.mocked(client.saveDraft).mock.calls.at(-1)?.[5]).toMatchObject({ body: "归档前最后一句" });
      expect(vi.mocked(client.saveDraft).mock.invocationCallOrder.at(-1)!).toBeLessThan(
        vi.mocked(client.archive).mock.invocationCallOrder[0],
      );
    });

    it("保存被明确拒绝后不反复重试，改了内容才再保存", async () => {
      const client = fakeClient([existing]);
      vi.mocked(client.save).mockRejectedValue({ code: "validation_failed", detail: "bad link" });
      render(<KnowledgePage client={client} autoSaveDelayMs={20} />);
      fireEvent.click(await screen.findByText(existing.title));
      fireEvent.change(await screen.findByLabelText("知识卡正文"), { target: { value: "会被拒绝" } });
      await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
      await new Promise((resolve) => setTimeout(resolve, 150));
      expect(client.save).toHaveBeenCalledTimes(1);
      fireEvent.change(screen.getByLabelText("知识卡正文"), { target: { value: "改过之后" } });
      await waitFor(() => expect(client.save).toHaveBeenCalledTimes(2));
    });

    it("自动保存不吃掉标签末尾的逗号", async () => {
      const client = fakeClient([existing]);
      render(<KnowledgePage client={client} autoSaveDelayMs={20} />);
      fireEvent.click(await screen.findByText(existing.title));
      fireEvent.change(await screen.findByLabelText("知识卡标签"), { target: { value: "AI," } });
      await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
      await new Promise((resolve) => setTimeout(resolve, 60));
      expect(screen.getByLabelText("知识卡标签")).toHaveValue("AI,");
    });
  });

  describe("图片", () => {
    const png = (name = "shot.png", seed = 1) =>
      new File([new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10, seed])], name, { type: "image/png" });
    beforeEach(() => {
      vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 2, height: 2, close: vi.fn() }));
    });

    it("粘贴截图后上传并显示缩略图；只有标题和图片也能保存，图片存成 asset 链接且不出现在普通链接里", async () => {
      const client = fakeClient([existing]);
      render(<KnowledgePage client={client} />);
      fireEvent.click(await screen.findByRole("button", { name: "新建知识卡" }));
      const editor = await screen.findByRole("complementary", { name: "知识卡编辑器" });
      fireEvent.change(screen.getByLabelText("知识卡标题"), { target: { value: "带图的卡" } });
      fireEvent.paste(editor, { clipboardData: { files: [png()], items: [], getData: () => "" } });
      expect(await screen.findByRole("button", { name: "查看图片 1" })).toBeVisible();
      expect(client.uploadImage).toHaveBeenCalledTimes(1);
      expect(screen.getByText("1 / 30")).toBeVisible();
      expect(screen.queryByLabelText("知识链接 1 地址")).not.toBeInTheDocument();
      expect(screen.queryByText("还差正文、链接或图片，填好后才能保存")).not.toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: "保存知识卡" }));
      await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
      const saved = vi.mocked(client.save).mock.calls[0][6] as KnowledgePayload;
      expect(saved.links).toHaveLength(1);
      expect(saved.links[0].url).toMatch(/^asset:[0-9a-f]{64}\.png#12$/);
      expect(saved.links[0].label).toBe("shot.png");
    });

    it("可以从访达拖入多张图片，也可以用按钮选择；移除后计数回落", async () => {
      const client = fakeClient([existing]);
      render(<KnowledgePage client={client} />);
      fireEvent.click(await screen.findByRole("button", { name: "新建知识卡" }));
      const editor = await screen.findByRole("complementary", { name: "知识卡编辑器" });
      fireEvent.drop(editor, {
        dataTransfer: { files: [png("a.png", 1), png("b.png", 2)], items: [], types: ["Files"] },
      });
      expect(await screen.findByRole("button", { name: "查看图片 2" })).toBeVisible();
      fireEvent.change(screen.getByLabelText("选择图片文件"), { target: { files: [png("c.png", 3)] } });
      expect(await screen.findByRole("button", { name: "查看图片 3" })).toBeVisible();
      expect(screen.getByText("3 / 30")).toBeVisible();
      fireEvent.click(screen.getByRole("button", { name: "移除图片 1" }));
      expect(screen.getByText("2 / 30")).toBeVisible();
    });

    it("超过 30 张只添加到上限并说明原因；非图片文件给出提示", async () => {
      const client = fakeClient([existing]);
      render(<KnowledgePage client={client} />);
      fireEvent.click(await screen.findByRole("button", { name: "新建知识卡" }));
      const input = await screen.findByLabelText("选择图片文件");
      const many = Array.from({ length: 31 }, (_, index) => png(`${index}.png`, index));
      fireEvent.change(input, { target: { files: many } });
      expect(await screen.findByText(/超出 30 张上限，1 张没有添加/)).toBeVisible();
      expect(screen.getByText("30 / 30")).toBeVisible();
      expect(screen.getByRole("button", { name: "添加图片" })).toBeDisabled();
    });

    it("HEIC 照片会先转成 JPEG 再上传", async () => {
      const client = fakeClient([existing]);
      const jpeg = new Blob([new Uint8Array([255, 216, 255, 1])], { type: "image/jpeg" });
      const getContext = vi
        .spyOn(HTMLCanvasElement.prototype, "getContext")
        .mockReturnValue({ drawImage: vi.fn() } as unknown as CanvasRenderingContext2D);
      const toBlob = vi
        .spyOn(HTMLCanvasElement.prototype, "toBlob")
        .mockImplementation((callback: BlobCallback) => callback(jpeg));
      render(<KnowledgePage client={client} />);
      fireEvent.click(await screen.findByRole("button", { name: "新建知识卡" }));
      fireEvent.change(await screen.findByLabelText("选择图片文件"), {
        target: { files: [new File([new Uint8Array([0, 1, 2])], "IMG_0001.HEIC", { type: "image/heic" })] },
      });
      expect(await screen.findByRole("button", { name: "查看图片 1" })).toBeVisible();
      expect(vi.mocked(client.uploadImage).mock.calls[0][0]).toBe("image/jpeg");
      getContext.mockRestore();
      toBlob.mockRestore();
    });

    it("已保存的图片按 asset 链接读回并显示", async () => {
      const objectKey = `${"c".repeat(64)}.png`;
      const withImage = {
        ...existing,
        links: [{ id: "60000000-0000-4000-8000-0000000000e1", label: "旧图.png", url: `asset:${objectKey}#12` }],
      };
      const client = fakeClient([withImage]);
      render(<KnowledgePage client={client} />);
      fireEvent.click(await screen.findByText(existing.title));
      expect(await screen.findByAltText("旧图.png")).toBeVisible();
      expect(client.readImage).toHaveBeenCalledWith(objectKey);
      fireEvent.click(screen.getByRole("button", { name: "查看图片 1" }));
      expect(screen.getByRole("dialog", { name: "查看图片" })).toBeVisible();
    });
  });

  it("新建知识卡按钮是靛蓝底白字；只写正文没写标题时明确提示还差标题", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    const create = await screen.findByRole("button", { name: "新建知识卡" });
    expect(getComputedStyle(create).backgroundColor).toBe("rgb(79, 70, 229)");
    expect(getComputedStyle(create).color).toBe("rgb(255, 255, 255)");
    fireEvent.click(create);
    fireEvent.change(await screen.findByLabelText("知识卡正文"), { target: { value: "只有正文" } });
    expect(screen.getByText("还差标题，填好后才能保存")).toBeVisible();
    expect(screen.getByRole("button", { name: "保存知识卡" })).toBeDisabled();
    fireEvent.change(screen.getByLabelText("知识卡标题"), { target: { value: "补上标题" } });
    expect(screen.queryByText("还差标题，填好后才能保存")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "保存知识卡" })).toBeEnabled();
  });

  it("知识卡只有一个保存按钮：无改动时置灰，没有保存草稿按钮，放弃修改回到成功版本", async () => {
    const client = fakeClient([existing]);
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    const body = await screen.findByLabelText("知识卡正文");
    await waitFor(() => expect(body).toHaveValue(existing.body));
    expect(screen.getByRole("button", { name: "保存知识卡" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "保存草稿" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "复制草稿" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "放弃修改" })).not.toBeInTheDocument();
    fireEvent.change(body, { target: { value: "临时改动" } });
    expect(screen.getByText("有未保存更改")).toBeVisible();
    expect(screen.getByRole("button", { name: "保存知识卡" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "放弃修改" }));
    fireEvent.click(screen.getByRole("button", { name: "确认放弃修改" }));
    await waitFor(() => expect(body).toHaveValue(existing.body));
    expect(screen.getByRole("button", { name: "保存知识卡" })).toBeDisabled();
    expect(client.discardDraft).not.toHaveBeenCalled();
    expect(client.save).not.toHaveBeenCalled();
  });

  it("知识卡草稿丢弃失败保留编辑内容，重新确认双击只派发一次", async () => {
    const client = fakeClient([existing]);
    vi.mocked(client.discardDraft).mockRejectedValueOnce({ code: "storage_unavailable", detail: "写入失败" });
    await client.saveDraft(
      generation,
      "60000000-0000-4000-8000-0000000000d1",
      existing.cardId,
      null,
      existing.version,
      { title: existing.title, body: "不能丢的知识草稿", links: [], tags: existing.tags, relations: [] },
    );
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    const body = await screen.findByLabelText("知识卡正文");
    await waitFor(() => expect(body).toHaveValue("不能丢的知识草稿"));
    fireEvent.click(screen.getByRole("button", { name: "放弃修改" }));
    expect(client.discardDraft).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "确认放弃修改" }));
    expect(await screen.findByText(/本地存储暂时不可用/)).toBeVisible();
    expect(body).toHaveValue("不能丢的知识草稿");
    fireEvent.click(screen.getByRole("button", { name: "放弃修改" }));
    const confirm = screen.getByRole("button", { name: "确认放弃修改" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() => expect(client.discardDraft).toHaveBeenCalledTimes(2));
  });

  it("unknown 只允许原操作重试与重新对账", async () => {
    const client = fakeClient([existing]);
    vi.mocked(client.save).mockResolvedValueOnce({
      ...committed,
      status: "result_unknown",
      knowledgeVersion: null,
      commitSeq: null,
      reconcileAfter: "GetKnowledgeOperationResultV1",
    });
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.change(await screen.findByLabelText("知识卡正文"), { target: { value: "未知结果草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "保存知识卡" }));
    expect(await screen.findByRole("button", { name: "重新对账" })).toBeVisible();
    expect(screen.getByRole("button", { name: "使用原操作重试" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "重新对账" }));
    await waitFor(() => expect(client.reconcile).toHaveBeenCalledTimes(1));
  });

  it("知识卡保存中继续输入会提交 S0 并把 S1 另存草稿", async () => {
    const client = fakeClient([existing]);
    let release!: () => void;
    vi.mocked(client.saveDraft).mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    const body = await screen.findByLabelText("知识卡正文");
    fireEvent.change(body, { target: { value: "知识 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存知识卡" }));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
    fireEvent.change(body, { target: { value: "知识 S1" } });
    release();
    await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.save).mock.calls[0][6].body).toBe("知识 S0");
    expect(vi.mocked(client.saveDraft).mock.calls[1][5].body).toBe("知识 S1");
    expect(body).toHaveValue("知识 S1");
  });

  it("知识卡换对象前持久失败会阻止切换并允许取消离开", async () => {
    const second = { ...existing, cardId: "60000000-0000-4000-8000-000000000002", title: "第二张知识卡" };
    const client = fakeClient([existing, second]);
    vi.mocked(client.saveDraft).mockRejectedValueOnce({ code: "storage_unavailable", detail: "fixture full" });
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    const body = await screen.findByLabelText("知识卡正文");
    fireEvent.change(body, { target: { value: "换卡前不能丢" } });
    fireEvent.click(screen.getByText(second.title));
    expect(await screen.findByText(/草稿持久失败，已阻止离开/)).toBeVisible();
    expect(body).toHaveValue("换卡前不能丢");
    fireEvent.click(screen.getByRole("button", { name: "取消离开" }));
    expect(screen.getByLabelText("知识卡正文")).toHaveValue("换卡前不能丢");
    expect(screen.queryByRole("group", { name: "离开前保存知识卡草稿" })).not.toBeInTheDocument();
  });

  it("离开草稿写入期间新增 S1 时必须再持久一次才关闭", async () => {
    const client = fakeClient([existing]);
    let release!: () => void;
    vi.mocked(client.saveDraft).mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    const body = await screen.findByLabelText("知识卡正文");
    fireEvent.change(body, { target: { value: "离开 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭知识卡" }));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
    fireEvent.change(body, { target: { value: "离开期间 S1" } });
    release();
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.saveDraft).mock.calls[1][5].body).toBe("离开期间 S1");
    await waitFor(() => expect(screen.queryByLabelText("知识卡正文")).not.toBeInTheDocument());
  });

  it("save invoke 未决时禁止关闭且保留原 operation", async () => {
    const client = fakeClient([existing]);
    let rejectSave!: () => void;
    vi.mocked(client.save).mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectSave = () => reject({ code: "transport_error", detail: "lost ack" });
        }),
    );
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    fireEvent.change(await screen.findByLabelText("知识卡正文"), { target: { value: "已权威持久的 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存知识卡" }));
    await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
    const operationId = vi.mocked(client.save).mock.calls[0][5];
    fireEvent.click(screen.getByRole("button", { name: "关闭知识卡" }));
    expect(screen.getByLabelText("知识卡正文")).toBeVisible();
    rejectSave();
    expect(await screen.findByRole("button", { name: "重新对账" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "使用原操作重试" }));
    await waitFor(() => expect(client.save).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.save).mock.calls[1][5]).toBe(operationId);
  });

  it("知识卡 committed 回读等待期间的 S2 保持为 durable draft", async () => {
    const client = fakeClient([existing]);
    const baseSave = vi.mocked(client.save).getMockImplementation()!;
    const baseGet = vi.mocked(client.get).getMockImplementation()!;
    let releaseSave!: () => void;
    let releaseReadback!: () => void;
    vi.mocked(client.save).mockImplementationOnce(
      (...args) =>
        new Promise((resolve) => {
          releaseSave = () => {
            void baseSave(...args).then(resolve);
          };
        }),
    );
    render(<KnowledgePage client={client} />);
    fireEvent.click(await screen.findByText(existing.title));
    const body = await screen.findByLabelText("知识卡正文");
    vi.mocked(client.get).mockImplementationOnce(
      (...args) =>
        new Promise((resolve) => {
          releaseReadback = () => {
            void baseGet(...args).then(resolve);
          };
        }),
    );
    fireEvent.change(body, { target: { value: "提交快照 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存知识卡" }));
    await waitFor(() => expect(client.save).toHaveBeenCalledTimes(1));
    fireEvent.change(body, { target: { value: "保存期间输入 S1" } });
    releaseSave();
    await waitFor(() => expect(client.get).toHaveBeenCalledTimes(2));
    fireEvent.change(body, { target: { value: "回读等待期间输入 S2" } });
    releaseReadback();
    await waitFor(() => expect(body).toHaveValue("回读等待期间输入 S2"));
    await waitFor(() =>
      expect(vi.mocked(client.saveDraft).mock.calls.some((call) => call[5].body === "回读等待期间输入 S2")).toBe(true),
    );
  });
});
