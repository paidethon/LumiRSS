import React, { useEffect, useMemo, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  DocumentView,
  ImapPullResponse,
  ImportLibraryFileResponse,
  LibraryDocumentMeta,
  LumiTransport,
} from "@lumi/contracts";
import { Badge, BookshelfCard, Button, ModalDialog, StatusBanner, TextField } from "@lumi/ui";

const CHUNK_SIZE_BYTES = 512 * 1024;
const BASE64_SLICE_BYTES = 0x8000;
const ACCEPTED_EXTENSIONS = [".epub", ".pdf", ".md", ".markdown", ".txt", ".eml"] as const;
const ACCEPTED_FILE_ATTR =
  ".epub,.pdf,.md,.markdown,.txt,.eml,application/epub+zip,application/pdf,text/markdown,text/plain,message/rfc822";

export interface BookshelfModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  documents: readonly DocumentView[];
  libraryMetas: readonly LibraryDocumentMeta[];
  selectedDocId: string | null;
  missingBlobHashes?: ReadonlySet<string>;
  onMarkBlobMissing?: (sha256: string) => void;
  onClearBlobMissing?: (sha256: string) => void;
  onOpenDocument: (documentId: string) => void;
  onImported: (response: ImportLibraryFileResponse) => void;
  onImapPulled?: (response: ImapPullResponse) => void;
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function isBlobMissingError(err: unknown): boolean {
  if (typeof err === "string") {
    return /\bblob_missing\b/i.test(err);
  }
  if (typeof err === "object" && err !== null) {
    if ("code" in err && (err as { code?: unknown }).code === "blob_missing") {
      return true;
    }
    if ("payload" in err) {
      const payload = (err as { payload?: unknown }).payload;
      if (
        typeof payload === "object" &&
        payload !== null &&
        "code" in payload &&
        (payload as { code?: unknown }).code === "blob_missing"
      ) {
        return true;
      }
    }
  }
  return err instanceof Error && /\bblob_missing\b/i.test(err.message);
}

function inferLibraryMime(file: File): string {
  if (file.type && file.type.trim().length > 0) {
    return file.type.trim();
  }
  const lower = file.name.toLowerCase();
  if (lower.endsWith(".epub")) return "application/epub+zip";
  if (lower.endsWith(".pdf")) return "application/pdf";
  if (lower.endsWith(".md") || lower.endsWith(".markdown")) return "text/markdown";
  if (lower.endsWith(".txt")) return "text/plain";
  if (lower.endsWith(".eml")) return "message/rfc822";
  return "application/octet-stream";
}

function isSupportedLibraryFile(file: File): boolean {
  const lower = file.name.toLowerCase();
  return ACCEPTED_EXTENSIONS.some((ext) => lower.endsWith(ext));
}

function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

async function readFileArrayBuffer(file: File): Promise<ArrayBuffer> {
  if (typeof file.arrayBuffer === "function") {
    return file.arrayBuffer();
  }
  return new Promise<ArrayBuffer>((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error ?? new Error("读取文件失败"));
    reader.onload = () => {
      if (reader.result instanceof ArrayBuffer) {
        resolve(reader.result);
      } else {
        reject(new Error("读取文件结果不是二进制缓冲区"));
      }
    };
    reader.readAsArrayBuffer(file);
  });
}

async function computeSha256Hex(buffer: ArrayBuffer): Promise<string | null> {
  try {
    if (
      typeof globalThis.crypto === "undefined" ||
      typeof globalThis.crypto.subtle?.digest !== "function"
    ) {
      return null;
    }
    const digest = await globalThis.crypto.subtle.digest("SHA-256", buffer);
    const view = new Uint8Array(digest);
    let hex = "";
    for (let i = 0; i < view.length; i += 1) {
      hex += (view[i] ?? 0).toString(16).padStart(2, "0");
    }
    return hex.length === 64 ? hex : null;
  } catch {
    return null;
  }
}

function bytesToBase64(bytes: Uint8Array): string {
  if (bytes.byteLength === 0) return "";
  const parts: string[] = [];
  for (let i = 0; i < bytes.byteLength; i += BASE64_SLICE_BYTES) {
    const slice = bytes.subarray(i, Math.min(i + BASE64_SLICE_BYTES, bytes.byteLength));
    let chunk = "";
    for (let j = 0; j < slice.length; j += 1) {
      chunk += String.fromCharCode(slice[j] ?? 0);
    }
    parts.push(chunk);
  }
  return btoa(parts.join(""));
}

function extensionForFormat(format: LibraryDocumentMeta["format"]): string {
  switch (format) {
    case "epub":
      return "epub";
    case "pdf":
      return "pdf";
    case "markdown":
      return "md";
    case "email":
      return "eml";
    default: {
      const unreachable: never = format;
      return unreachable;
    }
  }
}

function triggerBlobDownload(filename: string, mime: string, bytes: Uint8Array): void {
  try {
    if (typeof URL.createObjectURL !== "function") return;
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    const blob = new Blob([copy.buffer], { type: mime });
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
    // Non-fatal in headless or jsdom environments.
  }
}

export function BookshelfModal({
  open,
  onOpenChange,
  transport,
  documents,
  libraryMetas,
  selectedDocId,
  missingBlobHashes,
  onMarkBlobMissing,
  onClearBlobMissing,
  onOpenDocument,
  onImported,
  onImapPulled,
}: BookshelfModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [selectedFile, setSelectedFile] = useState<File | null>(null);
  const [titleOverride, setTitleOverride] = useState("");
  const [authorOverride, setAuthorOverride] = useState("");
  const [folder, setFolder] = useState("");
  const [dragging, setDragging] = useState(false);
  const [uploadPercent, setUploadPercent] = useState<number | null>(null);
  const [uploadPhase, setUploadPhase] = useState<string | null>(null);
  const [importError, setImportError] = useState<string | null>(null);
  const [lastImported, setLastImported] = useState<ImportLibraryFileResponse | null>(null);

  const [imapExpanded, setImapExpanded] = useState(false);
  const [imapHost, setImapHost] = useState("");
  const [imapPort, setImapPort] = useState("993");
  const [imapUsername, setImapUsername] = useState("");
  const [imapPassword, setImapPassword] = useState("");
  const [imapFolder, setImapFolder] = useState("INBOX");
  const [imapUseTls, setImapUseTls] = useState(true);
  const [imapNotice, setImapNotice] = useState<{
    tone: "success" | "warning" | "danger" | "info";
    message: string;
  } | null>(null);
  const imapHydratedRef = useRef(false);

  const [localMissingBlobs, setLocalMissingBlobs] = useState<Set<string>>(() => new Set());
  const [fetchingBlobDocId, setFetchingBlobDocId] = useState<string | null>(null);
  const [blobNotice, setBlobNotice] = useState<{
    tone: "success" | "warning" | "danger" | "info";
    message: string;
  } | null>(null);

  const canImport = typeof transport.importLibraryFile === "function";
  const canChunkedUpload =
    typeof transport.initBlobUpload === "function" &&
    typeof transport.uploadBlobChunk === "function" &&
    typeof transport.completeBlobUpload === "function";
  const canFetchBlob = typeof transport.fetchBlobBytes === "function";
  const canGetImap = typeof transport.getImapConfig === "function";
  const canConfigureImap = typeof transport.configureImap === "function";
  const canPullImap = typeof transport.pullImapNewsletters === "function";
  const showImapSection = canConfigureImap || canPullImap;

  const imapConfigQuery = useQuery({
    queryKey: ["imap-config"],
    enabled: open && imapExpanded && canGetImap,
    queryFn: () => {
      if (typeof transport.getImapConfig !== "function") {
        return Promise.resolve(null);
      }
      return transport.getImapConfig();
    },
  });

  useEffect(() => {
    const cfg = imapConfigQuery.data;
    if (!cfg || imapHydratedRef.current) return;
    imapHydratedRef.current = true;
    setImapHost(cfg.host);
    setImapPort(String(cfg.port));
    setImapUsername(cfg.username);
    setImapFolder(cfg.folder || "INBOX");
    setImapUseTls(cfg.use_tls);
  }, [imapConfigQuery.data]);

  const docsById = useMemo(() => {
    const map = new Map<string, DocumentView>();
    for (const doc of documents) {
      map.set(doc.id, doc);
    }
    return map;
  }, [documents]);

  const combinedMetas = useMemo(() => {
    const seen = new Set<string>();
    const list: LibraryDocumentMeta[] = [];
    for (const meta of libraryMetas) {
      if (seen.has(meta.document_id)) continue;
      seen.add(meta.document_id);
      list.push(meta);
    }
    for (const doc of documents) {
      if (doc.library_meta && !seen.has(doc.library_meta.document_id)) {
        seen.add(doc.library_meta.document_id);
        list.push(doc.library_meta);
      }
    }
    return list;
  }, [libraryMetas, documents]);

  const acceptPickedFile = (file: File | null | undefined): void => {
    if (!file) return;
    setLastImported(null);
    if (!isSupportedLibraryFile(file)) {
      setSelectedFile(null);
      setImportError(
        `不支持的文件格式“${file.name}”。请选择 .epub、.pdf、.md、.markdown、.txt 或 .eml 文件。`,
      );
      return;
    }
    setSelectedFile(file);
    setImportError(null);
  };

  const importMutation = useMutation({
    mutationFn: async (file: File): Promise<ImportLibraryFileResponse> => {
      if (typeof transport.importLibraryFile !== "function") {
        throw new Error("当前运行环境未提供书架文件导入接口");
      }
      const buffer = await readFileArrayBuffer(file);
      const bytes = new Uint8Array(buffer);
      const mime = inferLibraryMime(file);
      const trimmedTitle = titleOverride.trim() || null;
      const trimmedAuthor = authorOverride.trim() || null;
      const trimmedFolder = folder.trim() || null;

      const sha256 = canChunkedUpload ? await computeSha256Hex(buffer) : null;

      if (
        sha256 &&
        typeof transport.initBlobUpload === "function" &&
        typeof transport.uploadBlobChunk === "function" &&
        typeof transport.completeBlobUpload === "function"
      ) {
        setUploadPercent(0);
        setUploadPhase("正在初始化 CAS 分片上传…");
        const session = await transport.initBlobUpload({
          sha256,
          byte_length: bytes.byteLength,
          mime,
        });

        if (session.state === "ready") {
          setUploadPercent(100);
          setUploadPhase("已命中内容寻址缓存，正在解析章节…");
        } else {
          let offset = Math.max(0, Math.min(session.received_bytes, bytes.byteLength));
          if (bytes.byteLength > 0) {
            const initialPct = Math.min(100, Math.round((offset / bytes.byteLength) * 100));
            setUploadPercent(initialPct);
            setUploadPhase(
              offset > 0 ? `正在断点续传分片… ${initialPct}%` : `正在上传分片… ${initialPct}%`,
            );
            while (offset < bytes.byteLength) {
              const end = Math.min(offset + CHUNK_SIZE_BYTES, bytes.byteLength);
              const chunk = bytes.subarray(offset, end);
              const nextSession = await transport.uploadBlobChunk(session.upload_id, chunk, offset);
              offset =
                nextSession.received_bytes > offset
                  ? Math.min(nextSession.received_bytes, bytes.byteLength)
                  : end;
              const pct = Math.min(100, Math.round((offset / bytes.byteLength) * 100));
              setUploadPercent(pct);
              setUploadPhase(`正在上传分片… ${pct}%`);
            }
          }
          setUploadPhase("正在校验 SHA-256 并完成上传…");
          await transport.completeBlobUpload(session.upload_id);
          setUploadPercent(100);
          setUploadPhase("正在解析章节并写入书架…");
        }

        return transport.importLibraryFile({
          filename: file.name,
          mime,
          data_base64: null,
          blob_sha256: sha256,
          title_override: trimmedTitle,
          author_override: trimmedAuthor,
          folder: trimmedFolder,
        });
      }

      setUploadPercent(50);
      setUploadPhase("正在以 Base64 内联方式导入文件…");
      const dataBase64 = bytesToBase64(bytes);
      const res = await transport.importLibraryFile({
        filename: file.name,
        mime,
        data_base64: dataBase64,
        blob_sha256: null,
        title_override: trimmedTitle,
        author_override: trimmedAuthor,
        folder: trimmedFolder,
      });
      setUploadPercent(100);
      return res;
    },
    onSuccess: (res) => {
      setImportError(null);
      setLastImported(res);
      setSelectedFile(null);
      setTitleOverride("");
      setAuthorOverride("");
      setUploadPercent(null);
      setUploadPhase(null);
      const importedSha = res.blob_sha256;
      if (importedSha) {
        onClearBlobMissing?.(importedSha);
        setLocalMissingBlobs((prev) => {
          if (!prev.has(importedSha)) return prev;
          const next = new Set(prev);
          next.delete(importedSha);
          return next;
        });
      }
      onImported(res);
    },
    onError: (err) => {
      setUploadPercent(null);
      setUploadPhase(null);
      setImportError(errorText(err));
    },
  });

  const saveImapMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.configureImap !== "function") {
        return Promise.reject(new Error("当前环境未提供 IMAP 邮箱配置接口"));
      }
      const parsedPort = Number.parseInt(imapPort, 10);
      if (!Number.isSafeInteger(parsedPort) || parsedPort < 1 || parsedPort > 65535) {
        return Promise.reject(new Error("端口号需在 1 到 65535 之间"));
      }
      if (!imapHost.trim() || !imapUsername.trim()) {
        return Promise.reject(new Error("请填写 IMAP 主机与邮箱用户名"));
      }
      return transport.configureImap({
        host: imapHost.trim(),
        port: parsedPort,
        username: imapUsername.trim(),
        password: imapPassword.length > 0 ? imapPassword : null,
        folder: imapFolder.trim() || "INBOX",
        use_tls: imapUseTls,
      });
    },
    onSuccess: (cfg) => {
      setImapPassword("");
      queryClient.setQueryData(["imap-config"], cfg);
      setImapNotice({
        tone: "success",
        message: `已保存 IMAP 邮箱配置（${cfg.host}:${cfg.port} / ${cfg.folder}）`,
      });
    },
    onError: (err) => {
      setImapNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const pullImapMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.pullImapNewsletters !== "function") {
        return Promise.reject(new Error("当前环境未提供 IMAP 拉取接口"));
      }
      return transport.pullImapNewsletters();
    },
    onSuccess: (res) => {
      setImapNotice({
        tone: "success",
        message: `拉取完成：检查 ${res.fetched_messages} 封邮件，新导入 ${res.imported_documents} 篇 Newsletter`,
      });
      onImapPulled?.(res);
    },
    onError: (err) => {
      setImapNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const handleFetchBlob = async (meta: LibraryDocumentMeta): Promise<void> => {
    const sha = meta.blob_sha256;
    if (!sha || typeof transport.fetchBlobBytes !== "function") return;
    setFetchingBlobDocId(meta.document_id);
    setBlobNotice(null);
    try {
      const bytes = await transport.fetchBlobBytes(sha);
      onClearBlobMissing?.(sha);
      setLocalMissingBlobs((prev) => {
        if (!prev.has(sha)) return prev;
        const next = new Set(prev);
        next.delete(sha);
        return next;
      });
      const docTitle = docsById.get(meta.document_id)?.title?.trim() || meta.document_id;
      const safeName = docTitle.replace(/[\\/:*?"<>|]+/g, "_");
      triggerBlobDownload(
        `${safeName}.${extensionForFormat(meta.format)}`,
        meta.blob_mime ?? "application/octet-stream",
        bytes,
      );
      setBlobNotice({
        tone: "success",
        message: `已获取《${docTitle}》原始文件（${formatByteSize(bytes.byteLength)}）`,
      });
    } catch (err) {
      if (isBlobMissingError(err)) {
        onMarkBlobMissing?.(sha);
        setLocalMissingBlobs((prev) => {
          const next = new Set(prev);
          next.add(sha);
          return next;
        });
        setBlobNotice({
          tone: "warning",
          message: "原始电子书文件同步中，当前为您展示已同步的纯文本章节投影",
        });
      } else {
        setBlobNotice({ tone: "danger", message: errorText(err) });
      }
    } finally {
      setFetchingBlobDocId(null);
    }
  };

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="书架导入 / 邮箱"
      description="导入 .epub、.pdf、.md、.markdown、.txt、.eml 文件（支持 512 KiB 断点续传 CAS 上传），或通过 IMAP 拉取 Newsletter。"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 18 }}>
        <section
          aria-label="导入电子书或邮件文件"
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
            <h3 style={{ margin: 0, fontSize: 14, fontWeight: 700 }}>本地文件导入</h3>
            <Badge tone={canChunkedUpload ? "accent" : "neutral"}>
              {canChunkedUpload ? "CAS 分片上传" : "内联导入"}
            </Badge>
          </div>

          {!canImport ? (
            <StatusBanner tone="warning" message="当前环境未提供书架文件导入接口。" />
          ) : null}

          <div
            onDragOver={(event) => {
              event.preventDefault();
              if (!dragging) setDragging(true);
            }}
            onDragLeave={(event) => {
              event.preventDefault();
              setDragging(false);
            }}
            onDrop={(event) => {
              event.preventDefault();
              setDragging(false);
              acceptPickedFile(event.dataTransfer.files?.[0]);
            }}
            style={{
              padding: "16px 14px",
              borderRadius: "var(--lumi-radius-md)",
              border: `2px dashed ${dragging ? "var(--lumi-accent)" : "var(--lumi-border)"}`,
              background: dragging ? "var(--lumi-accent-soft)" : "var(--lumi-bg-subtle)",
              display: "flex",
              flexDirection: "column",
              gap: 8,
            }}
          >
            <div style={{ fontSize: 13, fontWeight: 600 }}>
              拖拽文件到此处，或点击下方选择文件
            </div>
            <div style={{ fontSize: 12, color: "var(--lumi-fg-muted)" }}>
              支持格式：.epub / .pdf / .md / .markdown / .txt / .eml
            </div>
            <input
              type="file"
              aria-label="选择电子书或邮件文件"
              accept={ACCEPTED_FILE_ATTR}
              disabled={!canImport || importMutation.isPending}
              onChange={(event) => {
                acceptPickedFile(event.target.files?.[0]);
                event.target.value = "";
              }}
              style={{ fontSize: 13 }}
            />
            {selectedFile ? (
              <div
                style={{
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "center",
                  gap: 6,
                  fontSize: 12,
                  color: "var(--lumi-fg-secondary)",
                }}
              >
                <Badge tone="accent">已选文件</Badge>
                <span style={{ fontWeight: 600, wordBreak: "break-all" }}>{selectedFile.name}</span>
                <span>({formatByteSize(selectedFile.size)})</span>
              </div>
            ) : null}
          </div>

          <div
            style={{
              display: "grid",
              gridTemplateColumns: "repeat(auto-fit, minmax(150px, 1fr))",
              gap: 10,
            }}
          >
            <TextField
              label="标题覆盖（可选）"
              value={titleOverride}
              onChange={(event) => setTitleOverride(event.target.value)}
              placeholder="默认读取元数据或文件名"
              disabled={!canImport || importMutation.isPending}
            />
            <TextField
              label="作者覆盖（可选）"
              value={authorOverride}
              onChange={(event) => setAuthorOverride(event.target.value)}
              placeholder="例如：Martin Kleppmann"
              disabled={!canImport || importMutation.isPending}
            />
            <TextField
              label="书架分组（可选）"
              value={folder}
              onChange={(event) => setFolder(event.target.value)}
              placeholder="例如：技术专著"
              disabled={!canImport || importMutation.isPending}
            />
          </div>

          {uploadPercent !== null ? (
            <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  fontSize: 12,
                  color: "var(--lumi-fg-secondary)",
                }}
              >
                <span>{uploadPhase ?? "正在上传…"}</span>
                <span>{uploadPercent}%</span>
              </div>
              <div
                role="progressbar"
                aria-label="文件上传进度"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={uploadPercent}
                style={{
                  width: "100%",
                  height: 8,
                  borderRadius: "999px",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-subtle)",
                  overflow: "hidden",
                }}
              >
                <div
                  style={{
                    width: `${uploadPercent}%`,
                    height: "100%",
                    background: "var(--lumi-accent)",
                  }}
                />
              </div>
            </div>
          ) : null}

          {importError ? (
            <StatusBanner
              tone="danger"
              message={importError}
              onDismiss={() => setImportError(null)}
            />
          ) : null}

          {lastImported ? (
            <StatusBanner
              tone="success"
              message={
                <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                  <span>
                    已导入《{lastImported.document.title}》（{lastImported.chapters_count} 章 ·{" "}
                    {lastImported.meta.format.toUpperCase()}）
                  </span>
                  <Button
                    size="sm"
                    onClick={() => {
                      onOpenDocument(lastImported.document.id);
                      onOpenChange(false);
                    }}
                  >
                    立即阅读
                  </Button>
                </div>
              }
              onDismiss={() => setLastImported(null)}
            />
          ) : null}

          <Button
            variant="primary"
            disabled={!canImport || !selectedFile || importMutation.isPending}
            onClick={() => {
              if (!selectedFile || importMutation.isPending) return;
              importMutation.mutate(selectedFile);
            }}
          >
            {importMutation.isPending ? "正在导入…" : "导入到书架"}
          </Button>
        </section>

        {showImapSection ? (
          <section
            aria-label="IMAP Newsletter 邮箱"
            style={{
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 14,
              display: "flex",
              flexDirection: "column",
              gap: 10,
            }}
          >
            <Button
              size="sm"
              variant="secondary"
              aria-expanded={imapExpanded}
              onClick={() => setImapExpanded((prev) => !prev)}
              style={{ justifyContent: "space-between" }}
            >
              <span>IMAP Newsletter 邮箱</span>
              <span>{imapExpanded ? "收起 ▲" : "展开 ▼"}</span>
            </Button>

            {imapExpanded ? (
              <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                {imapConfigQuery.isError ? (
                  <StatusBanner tone="danger" message={errorText(imapConfigQuery.error)} />
                ) : null}
                <div
                  style={{
                    display: "grid",
                    gridTemplateColumns: "minmax(0, 2fr) minmax(0, 1fr)",
                    gap: 10,
                  }}
                >
                  <TextField
                    label="IMAP 主机"
                    value={imapHost}
                    onChange={(event) => setImapHost(event.target.value)}
                    placeholder="imap.example.com"
                  />
                  <TextField
                    label="端口"
                    type="number"
                    min={1}
                    max={65535}
                    value={imapPort}
                    onChange={(event) => setImapPort(event.target.value)}
                  />
                </div>
                <TextField
                  label="邮箱用户名"
                  value={imapUsername}
                  onChange={(event) => setImapUsername(event.target.value)}
                  placeholder="newsletter@example.com"
                  autoComplete="username"
                />
                <TextField
                  label="邮箱密码 / 应用专用密码"
                  type="password"
                  value={imapPassword}
                  onChange={(event) => setImapPassword(event.target.value)}
                  placeholder={
                    imapConfigQuery.data?.has_secret
                      ? "已保存凭据，留空保持不变"
                      : "输入 IMAP 密码"
                  }
                  autoComplete="current-password"
                />
                <TextField
                  label="邮箱目录"
                  value={imapFolder}
                  onChange={(event) => setImapFolder(event.target.value)}
                  placeholder="INBOX"
                />
                <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
                  <input
                    type="checkbox"
                    checked={imapUseTls}
                    onChange={(event) => setImapUseTls(event.target.checked)}
                  />
                  启用 TLS 加密连接
                </label>

                {imapNotice ? (
                  <StatusBanner
                    tone={imapNotice.tone}
                    message={imapNotice.message}
                    onDismiss={() => setImapNotice(null)}
                  />
                ) : null}

                <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
                  {canConfigureImap ? (
                    <Button
                      variant="primary"
                      size="sm"
                      disabled={saveImapMutation.isPending}
                      onClick={() => saveImapMutation.mutate()}
                    >
                      {saveImapMutation.isPending ? "保存中…" : "保存邮箱配置"}
                    </Button>
                  ) : null}
                  {canPullImap ? (
                    <Button
                      size="sm"
                      disabled={pullImapMutation.isPending}
                      onClick={() => pullImapMutation.mutate()}
                    >
                      {pullImapMutation.isPending ? "拉取中…" : "立即拉取"}
                    </Button>
                  ) : null}
                </div>
              </div>
            ) : null}
          </section>
        ) : null}

        <section
          aria-label="书架馆藏列表"
          style={{
            borderTop: "1px solid var(--lumi-border)",
            paddingTop: 14,
            display: "flex",
            flexDirection: "column",
            gap: 10,
          }}
        >
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
            <h3 style={{ margin: 0, fontSize: 14, fontWeight: 700 }}>
              已导入书架 ({combinedMetas.length})
            </h3>
          </div>

          {blobNotice ? (
            <StatusBanner
              tone={blobNotice.tone}
              message={blobNotice.message}
              onDismiss={() => setBlobNotice(null)}
            />
          ) : null}

          {combinedMetas.length === 0 ? (
            <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
              书架暂无已导入的电子书或邮件文档。
            </div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              {combinedMetas.map((meta) => {
                const doc = docsById.get(meta.document_id);
                const sha = meta.blob_sha256;
                const isMissing = Boolean(
                  sha && (missingBlobHashes?.has(sha) || localMissingBlobs.has(sha)),
                );
                return (
                  <div
                    key={meta.document_id}
                    style={{ display: "flex", flexDirection: "column", gap: 6 }}
                  >
                    <BookshelfCard
                      id={meta.document_id}
                      title={doc?.title ?? meta.document_id}
                      author={doc?.author ?? null}
                      format={meta.format}
                      linearChapters={meta.linear_chapters}
                      totalChapters={meta.total_chapters}
                      chapterIndex={doc?.state.cursor?.chapter_index ?? null}
                      language={meta.language}
                      blobMissing={isMissing}
                      fetchingBlob={fetchingBlobDocId === meta.document_id}
                      selected={selectedDocId === meta.document_id}
                      onOpen={() => {
                        onOpenDocument(meta.document_id);
                        onOpenChange(false);
                      }}
                      onFetchBlob={
                        sha && canFetchBlob
                          ? () => {
                              void handleFetchBlob(meta);
                            }
                          : undefined
                      }
                    />
                    {sha && canFetchBlob && !isMissing ? (
                      <div style={{ display: "flex", justifyContent: "flex-end" }}>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={fetchingBlobDocId === meta.document_id}
                          onClick={() => {
                            void handleFetchBlob(meta);
                          }}
                        >
                          {fetchingBlobDocId === meta.document_id ? "读取原书中…" : "校验 / 下载原书"}
                        </Button>
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          )}
        </section>
      </div>
    </ModalDialog>
  );
}
