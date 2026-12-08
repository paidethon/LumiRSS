import React, { useState } from "react";
import { useMutation } from "@tanstack/react-query";
import type { LumiTransport, OpmlExportResponse, OpmlImportResponse } from "@lumi/contracts";
import { Button, ModalDialog, StatusBanner, TextField } from "@lumi/ui";

export interface OpmlModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  onWorkspaceRefresh: () => void;
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function downloadOpml(filename: string, xml: string): void {
  try {
    if (typeof URL.createObjectURL !== "function") return;
    const blob = new Blob([xml], { type: "text/x-opml;charset=utf-8" });
    const href = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = href;
    anchor.download = filename;
    anchor.rel = "noopener";
    anchor.style.display = "none";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    URL.revokeObjectURL(href);
  } catch {
    // The XML preview stays on screen when the browser cannot start a download.
  }
}

const xmlAreaStyle: React.CSSProperties = {
  width: "100%",
  minHeight: 140,
  padding: 10,
  borderRadius: "var(--lumi-radius-md)",
  border: "1px solid var(--lumi-border)",
  background: "var(--lumi-bg-surface)",
  color: "var(--lumi-fg-primary)",
  fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
  fontSize: 12,
  lineHeight: 1.45,
  resize: "vertical",
};

export function OpmlModal({
  open,
  onOpenChange,
  transport,
  onWorkspaceRefresh,
}: OpmlModalProps): React.ReactElement {
  const [opmlXml, setOpmlXml] = useState("");
  const [defaultFolder, setDefaultFolder] = useState("默认分组");
  const [refreshAfterImport, setRefreshAfterImport] = useState(true);
  const [importResult, setImportResult] = useState<OpmlImportResponse | null>(null);
  const [importError, setImportError] = useState<string | null>(null);
  const [exportResult, setExportResult] = useState<OpmlExportResponse | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);

  const importMutation = useMutation({
    mutationFn: () =>
      transport.importOpml({
        opml_xml: opmlXml,
        default_folder: defaultFolder.trim() || null,
        refresh_after_import: refreshAfterImport,
      }),
    onSuccess: (res) => {
      setImportError(null);
      setImportResult(res);
      onWorkspaceRefresh();
    },
    onError: (err) => {
      setImportError(errorText(err));
    },
  });

  const exportMutation = useMutation({
    mutationFn: () => transport.exportOpml(),
    onSuccess: (res) => {
      setExportError(null);
      setExportResult(res);
      downloadOpml(res.filename, res.opml_xml);
    },
    onError: (err) => {
      setExportError(errorText(err));
    },
  });

  const importSummary = importResult
    ? `导入完成：新增订阅源 ${importResult.imported_sources}，已存在跳过 ${importResult.skipped_existing}，无效跳过 ${importResult.skipped_invalid}，入库文章 ${importResult.ingested_documents}${
        importResult.errors.length > 0 ? `。错误：${importResult.errors.join("；")}` : ""
      }`
    : null;

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="OPML 导入/导出"
      description="OPML 2.0 订阅清单。导入按 feed URL 幂等，已存在的源会计入跳过。"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
        <section style={{ display: "flex", flexDirection: "column", gap: 10 }}>
          <h3 style={{ margin: 0, fontSize: 14 }}>导入</h3>
          <label
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 6,
              fontSize: 13,
              fontWeight: 600,
            }}
          >
            选择文件
            <input
              type="file"
              accept=".opml,.xml,text/xml,application/xml"
              aria-label="选择 OPML 文件"
              onChange={(event) => {
                const file = event.target.files?.[0];
                if (!file) return;
                void file.text().then((text) => {
                  setOpmlXml(text);
                  setImportResult(null);
                  setImportError(null);
                });
              }}
            />
          </label>
          <label
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 6,
              fontSize: 13,
              fontWeight: 600,
            }}
          >
            OPML XML
            <textarea
              aria-label="OPML XML 内容"
              value={opmlXml}
              rows={8}
              spellCheck={false}
              onChange={(event) => {
                setOpmlXml(event.target.value);
                setImportResult(null);
              }}
              style={xmlAreaStyle}
            />
          </label>
          <TextField
            label="默认分组"
            value={defaultFolder}
            onChange={(event) => setDefaultFolder(event.target.value)}
          />
          <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={refreshAfterImport}
              onChange={(event) => setRefreshAfterImport(event.target.checked)}
            />
            导入后立即拉取文章
          </label>
          {importError ? <StatusBanner tone="danger" message={importError} /> : null}
          {importSummary ? (
            <StatusBanner
              tone={importResult && importResult.errors.length > 0 ? "warning" : "success"}
              message={importSummary}
            />
          ) : null}
          <Button
            variant="primary"
            disabled={importMutation.isPending || opmlXml.trim().length === 0}
            onClick={() => {
              if (importMutation.isPending || opmlXml.trim().length === 0) return;
              importMutation.mutate();
            }}
          >
            {importMutation.isPending ? "正在导入…" : "执行 OPML 导入"}
          </Button>
        </section>

        <section
          style={{
            borderTop: "1px solid var(--lumi-border)",
            paddingTop: 12,
            display: "flex",
            flexDirection: "column",
            gap: 10,
          }}
        >
          <h3 style={{ margin: 0, fontSize: 14 }}>导出</h3>
          <Button
            disabled={exportMutation.isPending}
            onClick={() => {
              if (exportMutation.isPending) return;
              exportMutation.mutate();
            }}
          >
            {exportMutation.isPending ? "正在导出…" : "导出 OPML 文件"}
          </Button>
          {exportError ? <StatusBanner tone="danger" message={exportError} /> : null}
          {exportResult ? (
            <>
              <div style={{ fontSize: 13 }}>
                已导出 {exportResult.subscription_count} 个订阅源（{exportResult.filename}）
              </div>
              <textarea
                aria-label="导出的 OPML XML"
                readOnly
                rows={8}
                value={exportResult.opml_xml}
                style={xmlAreaStyle}
              />
            </>
          ) : null}
        </section>
      </div>
    </ModalDialog>
  );
}
