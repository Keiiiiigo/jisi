import { useEffect, useRef, useState } from "react";
import { commandError, tauriWorkbenchClient } from "../home/workbench-client";
import {
  type ExportClient,
  type ExportFile,
  type PortableExportFormat,
  type PortableExportResult,
  tauriExportClient,
} from "./export-client";

const formats: Array<{ id: PortableExportFormat; label: string; description: string }> = [
  { id: "json", label: "JSON", description: "保留结构和关系，适合程序读取与长期留档。" },
  { id: "csv", label: "CSV", description: "拆分为多张关系表，适合电子表格查看。" },
  { id: "markdown", label: "Markdown", description: "生成人能直接阅读的单份文本。" },
];

const defaultStoreGeneration = async () =>
  (await tauriWorkbenchClient.bootstrap("project", "priority")).storeGeneration;

function formatLabel(format: string) {
  return formats.find((item) => item.id === format)?.label ?? format.toUpperCase();
}

function humanBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function decodeChunk(value: string) {
  const binary = atob(value);
  const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
  return new TextDecoder("utf-8").decode(bytes).replace(/^\uFEFF/, "");
}

/** The standard "not restorable" warning is already stated once on the page; only surface anything else. */
function exportWarning(value: string) {
  if (value === "not_restorable" || value === "不可用于备份恢复") return "";
  return value;
}

function failureText(error: unknown) {
  const failure = commandError(error);
  if (failure.code === "storage_unavailable") return "本地存储暂时不可用，请稍后再试";
  if (failure.code === "export_snapshot_stale") return "数据刚刚有变化，请再导出一次";
  return "请再试一次";
}

export function ExportPage({
  client = tauriExportClient,
  loadStoreGeneration = defaultStoreGeneration,
  embedded = false,
}: {
  embedded?: boolean;
  client?: ExportClient;
  loadStoreGeneration?: () => Promise<string>;
}) {
  const [storeGeneration, setStoreGeneration] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [creating, setCreating] = useState<PortableExportFormat | null>(null);
  /** One export-or-save at a time, held from "export" until the save panel returns. */
  const busyLock = useRef(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const [result, setResult] = useState<PortableExportResult | null>(null);
  const [previewFile, setPreviewFile] = useState<ExportFile | null>(null);
  const [preview, setPreview] = useState("");
  const [previewPending, setPreviewPending] = useState(false);
  const [savingCopy, setSavingCopy] = useState(false);
  const [notice, setNotice] = useState("正在读取数据状态…");

  useEffect(() => {
    let active = true;
    loadStoreGeneration()
      .then((value) => {
        if (!active) return;
        setStoreGeneration(value);
        setNotice("");
      })
      .catch((error) => {
        if (!active) return;
        setNotice(`暂时无法导出：${failureText(error)}`);
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [loadStoreGeneration]);

  const createExport = async (format: PortableExportFormat) => {
    if (!storeGeneration || busyLock.current) return;
    busyLock.current = true;
    setCreating(format);
    setNotice(`正在导出 ${formatLabel(format)}…`);
    setPreview("");
    setPreviewFile(null);
    try {
      const created = await client.create(storeGeneration, format);
      if (created.outcome !== "committed") throw { code: created.outcome, detail: "导出结果尚未得到权威确认" };
      if (!mounted.current) return; // Left the page: never pop a save panel over what they are doing now.
      setResult(created);
      setCreating(null);
      // The person asked for a file: go straight to "save as" instead of making them click again.
      await runSave(created.exportId);
    } catch (error) {
      if (mounted.current) setNotice(`没能导出：${failureText(error)}`);
    } finally {
      busyLock.current = false;
      if (mounted.current) setCreating(null);
    }
  };

  const previewExportFile = async (file: ExportFile) => {
    if (!result || previewPending) return;
    setPreviewPending(true);
    setPreviewFile(file);
    setPreview("");
    try {
      const chunk = await client.read(result.exportId, file.name);
      setPreview(`${decodeChunk(chunk.dataBase64)}${chunk.eof ? "" : "\n\n…仅显示前 64 KB"}`);
    } catch (error) {
      setPreview(`读取失败：${failureText(error)}`);
    } finally {
      setPreviewPending(false);
    }
  };

  const saveCopy = async () => {
    if (!result || busyLock.current) return;
    busyLock.current = true;
    try {
      await runSave(result.exportId);
    } finally {
      busyLock.current = false;
    }
  };

  const runSave = async (exportId: string) => {
    setSavingCopy(true);
    setNotice("请选择保存位置…");
    try {
      const saved = await client.saveCopy(exportId);
      if (saved.outcome === "cancelled") setNotice("已取消保存；需要时可以点「保存到…」再存一次");
      else if (saved.outcome === "committed") setNotice(`已保存 ${saved.fileCount} 个文件`);
      else throw { code: saved.outcome, detail: "另存结果尚未得到权威确认" };
    } catch (error) {
      setNotice(`没能保存：${failureText(error)}`);
    } finally {
      if (mounted.current) setSavingCopy(false);
    }
  };

  const [formatsOpen, setFormatsOpen] = useState(false);
  const draftTotal = result
    ? result.draftSummary.taskDetail.total + result.draftSummary.knowledge.total + result.draftSummary.capture.total
    : 0;

  const formatsAndResult = (
    <>
      <section className="export-format-grid" aria-label="选择导出格式">
        {formats.map((format) => (
          <article className="export-format-card" key={format.id}>
            <div>
              <strong>{format.label}</strong>
              <p>{format.description}</p>
            </div>
            <button
              type="button"
              className="primary-action"
              disabled={loading || !storeGeneration || creating !== null || savingCopy}
              onClick={() => void createExport(format.id)}
            >
              {creating === format.id ? "正在导出…" : `导出 ${format.label}…`}
            </button>
          </article>
        ))}
      </section>

      <p className="export-notice" role="status" hidden={!notice}>
        {notice}
      </p>

      {result && (
        <section className="export-result" aria-labelledby="export-result-title">
          <div className="export-result-heading">
            <div>
              <h2 id="export-result-title">{formatLabel(result.format)} 导出完成</h2>
            </div>
            <div className="export-result-actions">
              <button type="button" disabled={savingCopy || creating !== null} onClick={() => void saveCopy()}>
                {savingCopy ? "正在打开…" : "保存到…"}
              </button>
            </div>
          </div>
          {draftTotal > 0 && (
            <p className="export-draft-warning">
              有 {draftTotal} 处修改还没保存，这次导出里没有它们；修改本身仍保留在工作台中。
            </p>
          )}
          <div className="export-files">
            {result.files.map((file) => (
              <div className="export-file-row" key={file.name}>
                <div>
                  <strong>{file.name}</strong>
                  <small>{humanBytes(file.bytes)}</small>
                </div>
                <button type="button" onClick={() => void previewExportFile(file)} disabled={previewPending}>
                  预览内容
                </button>
              </div>
            ))}
          </div>
          {exportWarning(result.warning) ? (
            <p className="export-result-warning">{exportWarning(result.warning)}</p>
          ) : null}
          {previewFile && (
            <section className="export-preview" aria-label={`${previewFile.name} 内容预览`}>
              <strong>{previewFile.name}</strong>
              <pre>{previewPending ? "正在读取…" : preview}</pre>
            </section>
          )}
        </section>
      )}
    </>
  );
  if (embedded)
    return (
      <section className="settings-card export-settings" aria-label="导出">
        <div className="settings-row">
          <div>
            <h3 id="export-create-title">导出</h3>
            <p>把待办、想法和知识卡导出成文件，方便查看或搬到别处。导出不是备份，不能用来恢复工作台。</p>
          </div>
          <button
            type="button"
            className="settings-secondary"
            aria-expanded={formatsOpen}
            onClick={() => setFormatsOpen((value) => !value)}
          >
            {formatsOpen ? "收起" : "导出…"}
          </button>
        </div>
        {formatsOpen ? <div className="export-content">{formatsAndResult}</div> : null}
      </section>
    );
  return (
    <main className="page-shell export-page">
      <header className="hero">
        <div className="title-block">
          <h1>数据与导出</h1>
        </div>
      </header>
      <div className="export-content">
        <section className="export-intro" aria-labelledby="export-create-title">
          <div>
            <h2 id="export-create-title">导出数据</h2>
            <p>把任务、分类、想法和知识卡导出成文件，方便查看或搬到别处。还没保存的修改不会导出。</p>
          </div>
          <p className="export-safety-note">
            <strong>导出不等于备份。</strong>这些文件用于查看和迁移，不能用来恢复工作台。
          </p>
        </section>
        {formatsAndResult}
      </div>
    </main>
  );
}
