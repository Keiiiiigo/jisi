import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { KnowledgePage } from "../../src/features/knowledge/knowledge-page";
import {
  tauriKnowledgeClient,
  type KnowledgeContext,
  type KnowledgeList,
} from "../../src/features/knowledge/knowledge-client";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (cause: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}
const context: KnowledgeContext = { storeGeneration: "review-generation", projects: [], tasks: [] };
function result(title: string, archived = false): KnowledgeList {
  return {
    cards: [
      {
        id: title,
        title,
        bodyPreview: "synthetic",
        tags: [],
        archived,
        version: 1,
        hasDraft: false,
        updatedAt: "2026-10-11T00:00:00Z",
      },
    ],
    unsavedDrafts: [],
    searchMode: "authoritative_source_fallback",
    readBoundary: 1,
  };
}
function harness(boot = Promise.resolve(context)) {
  const calls: Array<{ query: string; archived: boolean; response: ReturnType<typeof deferred<KnowledgeList>> }> = [];
  const client = {
    ...tauriKnowledgeClient,
    bootstrapContext: vi.fn(() => boot),
    list: vi.fn((query: string, archived: boolean) => {
      const response = deferred<KnowledgeList>();
      calls.push({ query, archived, response });
      return response.promise;
    }),
  };
  return { client, calls };
}
async function settle(work: () => void) {
  await act(async () => {
    work();
    await Promise.resolve();
  });
}
async function tick() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(181);
  });
}
async function initial(h: ReturnType<typeof harness>) {
  render(<KnowledgePage client={h.client} />);
  await settle(() => h.calls[0].response.resolve(result("initial")));
  await tick();
  await settle(() => h.calls.at(-1)!.response.resolve(result("initial")));
}
beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("initialized context does not turn unresolved initial list into an authoritative empty state", async () => {
  const boot = deferred<KnowledgeContext>();
  const h = harness(boot.promise);
  render(<KnowledgePage client={h.client} />);
  await settle(() => boot.resolve(context));
  expect(screen.queryByText("还没有知识卡")).not.toBeInTheDocument();
  expect(screen.getByText("正在加载本地知识卡…")).toBeInTheDocument();
});

it.each(["success", "failure"])("late A %s cannot replace successful B", async (outcome) => {
  const h = harness();
  await initial(h);
  fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "A" } });
  await tick();
  const a = h.calls.at(-1)!;
  fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "B" } });
  await tick();
  const b = h.calls.at(-1)!;
  expect([a.query, b.query]).toEqual(["A", "B"]);
  await settle(() => b.response.resolve(result("B-current")));
  await settle(() =>
    outcome === "success"
      ? a.response.resolve(result("A-stale"))
      : a.response.reject({ code: "storage_unavailable", detail: "A-stale-error" }),
  );
  expect(screen.getByText("B-current")).toBeInTheDocument();
  expect(screen.queryByText("A-stale")).not.toBeInTheDocument();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("current query success clears preceding current error", async () => {
  const h = harness();
  await initial(h);
  fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "failed" } });
  await tick();
  await settle(() => h.calls.at(-1)!.response.reject({ code: "storage_unavailable", detail: "current-failure" }));
  expect(screen.getByRole("alert")).toHaveTextContent("current-failure");
  fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "recovered" } });
  await tick();
  await settle(() => h.calls.at(-1)!.response.resolve(result("recovered-current")));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.getByText("recovered-current")).toBeInTheDocument();
});

it("late archived response cannot replace returned active view", async () => {
  const h = harness();
  await initial(h);
  fireEvent.click(screen.getByRole("button", { name: "查看归档" }));
  await tick();
  const archived = h.calls.at(-1)!;
  fireEvent.click(screen.getByRole("button", { name: "查看活动" }));
  await tick();
  const active = h.calls.at(-1)!;
  expect([archived.archived, active.archived]).toEqual([true, false]);
  await settle(() => active.response.resolve(result("active-current")));
  await settle(() => archived.response.resolve(result("archived-stale", true)));
  expect(screen.getByText("active-current")).toBeInTheDocument();
  expect(screen.queryByText("archived-stale")).not.toBeInTheDocument();
});

it("query changed before context bootstrap remains reachable and old boot failure is ignored", async () => {
  const boot = deferred<KnowledgeContext>();
  const h = harness(boot.promise);
  render(<KnowledgePage client={h.client} />);
  fireEvent.change(screen.getByLabelText("搜索知识卡"), { target: { value: "latest" } });
  await settle(() => boot.resolve(context));
  await tick();
  expect(h.calls.at(-1)!.query).toBe("latest");
  await settle(() => h.calls.at(-1)!.response.resolve(result("latest-after-bootstrap")));
  await settle(() => h.calls[0].response.reject({ code: "storage_unavailable", detail: "obsolete-boot-list" }));
  expect(screen.getByText("latest-after-bootstrap")).toBeInTheDocument();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.queryByText("正在加载本地知识卡…")).not.toBeInTheDocument();
});

it.each(["success", "failure"])(
  "unmounted bootstrap %s cannot clear new instance loading or publish old data",
  async (outcome) => {
    const oldBoot = deferred<KnowledgeContext>();
    const old = harness(oldBoot.promise);
    const first = render(<KnowledgePage client={old.client} />);
    first.unmount();
    const newBoot = deferred<KnowledgeContext>();
    const current = harness(newBoot.promise);
    render(<KnowledgePage client={current.client} />);
    await settle(() => {
      if (outcome === "success") {
        oldBoot.resolve(context);
        old.calls[0].response.resolve(result("unmounted-stale"));
      } else {
        oldBoot.reject({ code: "storage_unavailable", detail: "unmounted-error" });
        old.calls[0].response.reject({ code: "storage_unavailable", detail: "unmounted-list-error" });
      }
    });
    expect(screen.getByText("正在加载本地知识卡…")).toBeInTheDocument();
    expect(screen.queryByText("unmounted-stale")).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await settle(() => {
      newBoot.resolve(context);
      current.calls[0].response.resolve(result("new-instance"));
    });
    expect(screen.getByText("new-instance")).toBeInTheDocument();
  },
);
