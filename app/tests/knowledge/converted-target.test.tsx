import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { KnowledgePage } from "../../src/features/knowledge/knowledge-page";
import { tauriKnowledgeClient, type KnowledgeCard } from "../../src/features/knowledge/knowledge-client";
import type { IdeaNavigationRequest } from "../../src/features/capture/capture-client";

const generation = "84000000-0000-4000-8000-000000000001";
const targetA = "84000000-0000-4000-8000-000000000002";
const targetB = "84000000-0000-4000-8000-000000000003";
const request = (id: string, targetId: string, storeGeneration = generation): IdeaNavigationRequest => ({
  requestId: id,
  storeGeneration,
  hint: { route: "knowledge.editor", targetId },
});
const card = (id: string, archived: boolean, version = 2): KnowledgeCard => ({
  cardId: id,
  title: "review same-name card",
  body: "review synthetic body",
  tags: [],
  links: [],
  relations: [],
  archived,
  version,
  draft: null,
  readBoundary: 2,
});
function api() {
  return {
    ...tauriKnowledgeClient,
    bootstrapContext: vi.fn(async () => ({ storeGeneration: generation, projects: [], tasks: [] })),
    list: vi.fn(async () => ({
      cards: [],
      unsavedDrafts: [],
      searchMode: "authoritative_source_fallback" as const,
      readBoundary: 2,
    })),
    get: vi.fn(async (id: string) => card(id, false)),
    restore: vi.fn(async () => undefined),
    save: vi.fn(),
    saveDraft: vi.fn(),
  };
}
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});

it.each([false, true])(
  "converted knowledge exact ID opens successful archived=%s version without restore or write",
  async (archived) => {
    const client = api();
    client.get.mockResolvedValue(card(targetB, archived));
    const consumed = vi.fn();
    render(
      <KnowledgePage client={client} openTarget={request("review-success", targetB)} onTargetConsumed={consumed} />,
    );
    expect(await screen.findByLabelText("知识卡标题")).toHaveValue("review same-name card");
    expect(client.get).toHaveBeenCalledWith(targetB);
    expect(client.get.mock.calls.every(([id]) => id === targetB)).toBe(true);
    expect(consumed).toHaveBeenCalledWith("review-success");
    expect(client.restore).not.toHaveBeenCalled();
    expect(client.save).not.toHaveBeenCalled();
    expect(client.saveDraft).not.toHaveBeenCalled();
  },
);

it.each(["version-zero", "missing"])("%s target cannot masquerade as a successfully converted card", async (state) => {
  const client = api();
  if (state === "version-zero") client.get.mockResolvedValue(card(targetA, false, 0));
  else client.get.mockRejectedValue({ code: "not_found", detail: "review missing conversion target" });
  const consumed = vi.fn();
  render(
    <KnowledgePage client={client} openTarget={request("review-unavailable", targetA)} onTargetConsumed={consumed} />,
  );
  await waitFor(() => expect(consumed).toHaveBeenCalledWith("review-unavailable"));
  await waitFor(() => expect(client.get).toHaveBeenCalledWith(targetA));
  await act(async () => {
    await Promise.resolve();
  });
  expect(screen.queryByLabelText("知识卡标题")).not.toBeInTheDocument();
  expect(client.restore).not.toHaveBeenCalled();
  expect(client.save).not.toHaveBeenCalled();
});

it("old target response cannot reopen a closed newer target and consumed request is not replayed", async () => {
  const client = api();
  let release!: (value: KnowledgeCard) => void;
  client.get.mockImplementation((id) =>
    id === targetA
      ? new Promise<KnowledgeCard>((resolve) => {
          release = resolve;
        })
      : Promise.resolve(card(targetB, true)),
  );
  const consumed = vi.fn();
  const first = request("review-old", targetA);
  const next = request("review-new", targetB);
  const view = render(<KnowledgePage client={client} openTarget={first} onTargetConsumed={consumed} />);
  await waitFor(() => expect(client.get).toHaveBeenCalledWith(targetA));
  view.rerender(<KnowledgePage client={client} openTarget={next} onTargetConsumed={consumed} />);
  await screen.findByLabelText("知识卡标题");
  fireEvent.click(screen.getByRole("button", { name: "关闭知识卡" }));
  await act(async () => {
    release(card(targetA, false));
  });
  expect(screen.queryByLabelText("知识卡标题")).not.toBeInTheDocument();
  const calls = client.get.mock.calls.length;
  view.rerender(<KnowledgePage client={client} openTarget={next} onTargetConsumed={consumed} />);
  expect(client.get).toHaveBeenCalledTimes(calls);
  expect(consumed.mock.calls.filter(([id]) => id === "review-new")).toHaveLength(1);
});

it("old-generation converted target is consumed without opening or fetching business object", async () => {
  const client = api();
  const consumed = vi.fn();
  render(
    <KnowledgePage
      client={client}
      openTarget={request("review-old-generation", targetA, "84000000-0000-4000-8000-000000000099")}
      onTargetConsumed={consumed}
    />,
  );
  await waitFor(() => expect(consumed).toHaveBeenCalledWith("review-old-generation"));
  expect(client.get).not.toHaveBeenCalled();
  expect(screen.queryByLabelText("知识卡标题")).not.toBeInTheDocument();
});
