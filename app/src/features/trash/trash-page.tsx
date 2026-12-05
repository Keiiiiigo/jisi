import { useCallback, useEffect, useRef, useState } from "react";
import { useListMotion } from "../../lib/motion/use-list-motion";
import { TrashFilter, TrashItem, trashClient } from "./trash-client";

const filters: Array<[TrashFilter, string]> = [
  ["all", "全部"],
  ["task", "任务"],
  ["project", "项目"],
  ["idea", "想法"],
  ["knowledge_card", "知识卡"],
];
const kindLabel: Record<TrashItem["rootKind"], string> = {
  task: "任务",
  project: "项目",
  idea: "想法",
  knowledge_card: "知识卡",
};

export function TrashPage() {
  const [filter, setFilter] = useState<TrashFilter>("all");
  const [items, setItems] = useState<TrashItem[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [storeGeneration, setStoreGeneration] = useState("");
  const [projectsRevision, setProjectsRevision] = useState(0);
  /** 回收站里确实有东西的类型；只有这些类型才给筛选按钮。 */
  const [presentKinds, setPresentKinds] = useState<TrashItem["rootKind"][]>([]);
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const filterRef = useRef(filter);
  filterRef.current = filter;
  const loadSeq = useRef(0);
  const kindsSeq = useRef(0);

  /** 只让最新一次、且仍是当前筛选的读取更新列表。 */
  const load = useCallback(async (nextFilter: TrashFilter) => {
    const seq = ++loadSeq.current;
    const [bootstrap, list] = await Promise.all([trashClient.bootstrap(), trashClient.list(nextFilter)]);
    if (seq !== loadSeq.current || nextFilter !== filterRef.current) return;
    setStoreGeneration(bootstrap.storeGeneration);
    setProjectsRevision(bootstrap.projectsRevision);
    setItems(list.items);
    setNextCursor(list.nextCursor);
  }, []);
  /** 每类各读第一页，判断这一类有没有东西；不拿展示页去推断整个回收站。 */
  const refreshKinds = useCallback(async () => {
    const seq = ++kindsSeq.current;
    const lists = await Promise.all(allKinds.map((kind) => trashClient.list(kind)));
    if (seq !== kindsSeq.current) return null;
    const kinds = allKinds.filter((_kind, index) => lists[index].items.length > 0);
    setPresentKinds(kinds);
    return kinds;
  }, []);
  useEffect(() => {
    void load(filter).catch((error) => setNotice(errorMessage(error)));
  }, [filter, load]);
  useEffect(() => {
    void refreshKinds().catch(() => undefined);
  }, [refreshKinds]);

  const changeFilter = (value: TrashFilter) => {
    setFilter(value);
    setNotice("");
  };
  const loadMore = async () => {
    if (!nextCursor) return;
    setBusy(true);
    try {
      const page = await trashClient.list(filter, nextCursor);
      setItems((current) => [...current, ...page.items]);
      setNextCursor(page.nextCursor);
    } catch (error) {
      if (errorCode(error) === "resync_required") {
        await load(filter);
        setNotice("回收站在翻页期间发生变化，已从头刷新。");
      } else {
        setNotice(errorMessage(error));
      }
    } finally {
      setBusy(false);
    }
  };
  const restore = async (item: TrashItem) => {
    setBusy(true);
    let restored = false;
    try {
      const result = await trashClient.restore(storeGeneration, item, projectsRevision);
      if (result.outcome !== "committed") throw new Error(result.errorCode ?? "result_unknown");
      restored = true;
      const done = `已恢复${kindLabel[item.rootKind]}“${item.title}”`;
      setNotice(done);
      // 写入已成功；刷新失败只说刷新的事，不把恢复改报成失败。
      try {
        const [kinds] = await Promise.all([refreshKinds(), load(filterRef.current)]);
        const current = filterRef.current;
        if (kinds && current !== "all" && !kinds.includes(current as TrashItem["rootKind"])) setFilter("all");
      } catch {
        setNotice(`${done}，但列表没能刷新，回到窗口时会再刷新。`);
      }
    } catch (error) {
      if (!restored) setNotice(errorMessage(error));
    } finally {
      setBusy(false);
    }
  };

  const trashList = useRef<HTMLElement | null>(null);
  useListMotion(trashList, items.map((item) => `${item.rootKind}:${item.id}`).join(","), { context: filter });
  return (
    <main className="page-shell trash-page">
      <header className="hero">
        <div className="title-block">
          <h1>回收站</h1>
        </div>
      </header>
      <div className="trash-content">
        <p className="trash-intro">删除的任务、项目、想法和知识卡都放在这里，随时可以恢复。</p>
        {presentKinds.length > 1 ? (
          <div className="segmented-control" role="group" aria-label="回收站筛选">
            {filters
              .filter(([value]) => value === "all" || presentKinds.includes(value as TrashItem["rootKind"]))
              .map(([value, label]) => (
                <button key={value} type="button" aria-pressed={filter === value} onClick={() => changeFilter(value)}>
                  {label}
                </button>
              ))}
          </div>
        ) : null}
        {notice ? (
          <p className="panel-notice" role="status">
            {notice}
          </p>
        ) : null}
        <section className="trash-list" aria-live="polite" ref={trashList} data-motion-list="">
          {items.length === 0 ? (
            <div className="empty-state">
              <h2>回收站是空的</h2>
              <p>删除的内容会先放在这里，可以随时恢复。</p>
            </div>
          ) : (
            items.map((item) => (
              <article
                className="trash-row"
                key={`${item.rootKind}:${item.id}`}
                data-motion-key={`${item.rootKind}:${item.id}`}
              >
                <div>
                  <span className="trash-kind">{kindLabel[item.rootKind]}</span>
                  <strong>{item.title}</strong>
                  <small>
                    {trashedWhen(item.trashedAt)}删除
                    {item.rootKind === "project" && item.originalLifecycle === "archived" ? " · 删除前已归档" : ""}
                  </small>
                  {item.rootKind === "project" ? <em>恢复后，原来挪走的任务不会自动挪回</em> : null}
                </div>
                <button type="button" disabled={busy} onClick={() => void restore(item)}>
                  恢复
                </button>
              </article>
            ))
          )}
          {nextCursor ? (
            <button type="button" disabled={busy} onClick={() => void loadMore()}>
              加载更多
            </button>
          ) : null}
        </section>
      </div>
    </main>
  );
}

const allKinds: TrashItem["rootKind"][] = ["task", "project", "idea", "knowledge_card"];

/** 删除时间：今天 14:05 / 昨天 / 3 天前 / 10月11日 / 2025年10月11日。 */
export function trashedWhen(iso: string, now = new Date()) {
  const at = new Date(iso);
  const day = (value: Date) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
  const days = Math.round((day(now) - day(at)) / 86_400_000);
  // 系统时间回拨时删除时间可能落在「明天」，那就写实际日期。
  if (days < 0) return `${at.getFullYear()}年${at.getMonth() + 1}月${at.getDate()}日`;
  if (days === 0) return `今天 ${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")} `;
  if (days === 1) return "昨天";
  if (days < 7) return `${days} 天前`;
  if (at.getFullYear() === now.getFullYear()) return `${at.getMonth() + 1}月${at.getDate()}日`;
  return `${at.getFullYear()}年${at.getMonth() + 1}月${at.getDate()}日`;
}

function errorMessage(error: unknown) {
  const code = errorCode(error) || (error instanceof Error ? error.message : "");
  if (["version_conflict", "resync_required", "task_set_conflict", "collection_conflict"].includes(code))
    return "内容刚刚有变化，请重新选择后再试。";
  if (code === "not_trashed" || code === "not_found") return "它已经不在回收站里了。";
  if (code === "already_trashed") return "它已经在回收站里了。";
  if (code === "target_inactive") return "要挪去的项目已不可用，请换一个。";
  if (code === "storage_unavailable") return "本地存储暂时不可用，请稍后再试。";
  return "没能完成，请再试一次。";
}
function errorCode(error: unknown) {
  return typeof error === "object" && error && "code" in error ? String((error as { code: unknown }).code) : "";
}
