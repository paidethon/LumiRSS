import React, { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type {
  E2eeBackendKind,
  E2eeStatusSnapshot,
  E2eeSyncReport,
  LumiTransport,
} from "@lumi/contracts";
import { Button, E2eeStatusCard, ModalDialog, StatusBanner, TextField } from "@lumi/ui";

const MIN_PASSPHRASE_CHARS = 10;

const BACKEND_OPTIONS: readonly { value: E2eeBackendKind; label: string }[] = [
  { value: "web_dav", label: "WebDAV" },
  { value: "s3", label: "S3 / 兼容对象存储" },
];

type VaultPanel = "configure" | "unlock" | "rotate";

export interface E2eeVaultModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  onSynced?: (report: E2eeSyncReport) => void;
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

function charCount(value: string): number {
  return Array.from(value).length;
}

const DEFAULT_STATUS: E2eeStatusSnapshot = {
  enabled: false,
  initialized: false,
  unlocked: false,
  backend: "web_dav",
  endpoint_url: null,
  bucket_or_root: null,
  region: null,
  allow_private_endpoint: false,
  vault_id: null,
  local_peer_id: null,
  wrap_generation: 0,
  has_credentials: false,
  last_pushed_local_seq: 0,
  peers_known: 0,
  blobs_synced: 0,
  last_synced_at: null,
  last_error: null,
};

export function E2eeVaultModal({
  open,
  onOpenChange,
  transport,
  onSynced,
}: E2eeVaultModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [activePanel, setActivePanel] = useState<VaultPanel>("configure");

  const [enabled, setEnabled] = useState(true);
  const [backend, setBackend] = useState<E2eeBackendKind>("web_dav");
  const [endpointUrl, setEndpointUrl] = useState("");
  const [bucketOrRoot, setBucketOrRoot] = useState("");
  const [region, setRegion] = useState("");
  const [accessKeyOrUser, setAccessKeyOrUser] = useState("");
  const [secretKeyOrPassword, setSecretKeyOrPassword] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [allowPrivateEndpoint, setAllowPrivateEndpoint] = useState(false);

  const [unlockPassphrase, setUnlockPassphrase] = useState("");
  const [oldPassphrase, setOldPassphrase] = useState("");
  const [newPassphrase, setNewPassphrase] = useState("");

  const [notice, setNotice] = useState<{
    tone: "success" | "warning" | "danger" | "info";
    message: string;
  } | null>(null);
  const [lastReport, setLastReport] = useState<E2eeSyncReport | null>(null);
  const hydratedRef = useRef(false);

  const canGetStatus = typeof transport.getE2eeStatus === "function";
  const canConfigure = typeof transport.configureE2ee === "function";
  const canUnlock = typeof transport.unlockE2ee === "function";
  const canRotate = typeof transport.rotateE2eePassphrase === "function";
  const canSync = typeof transport.triggerE2eeSync === "function";
  const hasAnyCapability = canGetStatus || canConfigure || canUnlock || canRotate || canSync;

  const statusQuery = useQuery({
    queryKey: ["e2ee-status"],
    enabled: open && canGetStatus,
    queryFn: () => {
      if (typeof transport.getE2eeStatus !== "function") {
        return Promise.resolve(DEFAULT_STATUS);
      }
      return transport.getE2eeStatus();
    },
  });

  const status = statusQuery.data ?? DEFAULT_STATUS;

  useEffect(() => {
    const snap = statusQuery.data;
    if (!snap || hydratedRef.current) return;
    hydratedRef.current = true;
    setEnabled(snap.initialized ? snap.enabled : true);
    setBackend(snap.backend === "memory" ? "web_dav" : snap.backend);
    setEndpointUrl(snap.endpoint_url ?? "");
    setBucketOrRoot(snap.bucket_or_root ?? "");
    setRegion(snap.region ?? "");
    setAllowPrivateEndpoint(snap.allow_private_endpoint);
    if (snap.initialized && !snap.unlocked) {
      setActivePanel("unlock");
    }
  }, [statusQuery.data]);

  const configureMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.configureE2ee !== "function") {
        return Promise.reject(new Error("当前环境未提供 E2EE 配置接口"));
      }
      const trimmedEndpoint = endpointUrl.trim();
      const trimmedBucket = bucketOrRoot.trim();
      if (!trimmedEndpoint) {
        return Promise.reject(new Error("请填写存储端点 URL"));
      }
      if (!trimmedBucket) {
        return Promise.reject(new Error("请填写 Bucket 或根目录"));
      }
      const needsPassphrase = enabled && !status.initialized;
      if (
        (passphrase.length > 0 || needsPassphrase) &&
        charCount(passphrase) < MIN_PASSPHRASE_CHARS
      ) {
        return Promise.reject(
          new Error(`主加密口令至少需要 ${MIN_PASSPHRASE_CHARS} 个字符`),
        );
      }
      return transport.configureE2ee({
        enabled,
        backend,
        endpoint_url: trimmedEndpoint,
        bucket_or_root: trimmedBucket,
        region: region.trim() || null,
        access_key_or_user: accessKeyOrUser.trim() || null,
        secret_key_or_password: secretKeyOrPassword.length > 0 ? secretKeyOrPassword : null,
        passphrase: passphrase.length > 0 ? passphrase : null,
        allow_private_endpoint: allowPrivateEndpoint,
      });
    },
    onSuccess: (nextStatus) => {
      setPassphrase("");
      setSecretKeyOrPassword("");
      queryClient.setQueryData(["e2ee-status"], nextStatus);
      setNotice({
        tone: "success",
        message: nextStatus.unlocked
          ? `E2EE 保险库配置已保存并解锁（密钥代数 v${nextStatus.wrap_generation}）`
          : "E2EE 加密同步配置已保存",
      });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const unlockMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.unlockE2ee !== "function") {
        return Promise.reject(new Error("当前环境未提供 E2EE 解锁接口"));
      }
      if (!unlockPassphrase) {
        return Promise.reject(new Error("请输入主加密口令"));
      }
      return transport.unlockE2ee({ passphrase: unlockPassphrase });
    },
    onSuccess: (nextStatus) => {
      setUnlockPassphrase("");
      queryClient.setQueryData(["e2ee-status"], nextStatus);
      setNotice({
        tone: "success",
        message: `保险库已解锁（密钥代数 v${nextStatus.wrap_generation}）`,
      });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const rotateMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.rotateE2eePassphrase !== "function") {
        return Promise.reject(new Error("当前环境未提供口令轮换接口"));
      }
      if (!oldPassphrase) {
        return Promise.reject(new Error("请输入当前主口令"));
      }
      if (charCount(newPassphrase) < MIN_PASSPHRASE_CHARS) {
        return Promise.reject(
          new Error(`新主口令至少需要 ${MIN_PASSPHRASE_CHARS} 个字符`),
        );
      }
      return transport.rotateE2eePassphrase({
        old_passphrase: oldPassphrase,
        new_passphrase: newPassphrase,
      });
    },
    onSuccess: (nextStatus) => {
      setOldPassphrase("");
      setNewPassphrase("");
      queryClient.setQueryData(["e2ee-status"], nextStatus);
      setNotice({
        tone: "success",
        message: `主口令轮换成功，当前密钥代数已升级至 v${nextStatus.wrap_generation}`,
      });
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  const syncMutation = useMutation({
    mutationFn: () => {
      if (typeof transport.triggerE2eeSync !== "function") {
        return Promise.reject(new Error("当前环境未提供 E2EE 立即同步接口"));
      }
      return transport.triggerE2eeSync();
    },
    onSuccess: (report) => {
      setLastReport(report);
      setNotice({
        tone: "success",
        message: `加密同步完成：推送 ${report.pushed_packs} 包，接收 ${report.pulled_events_accepted} 条事件，上传 ${report.uploaded_blobs} / 下载 ${report.downloaded_blobs} 个原书文件（密钥 v${report.wrap_generation}）`,
      });
      void queryClient.invalidateQueries({ queryKey: ["e2ee-status"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
      void queryClient.invalidateQueries({ queryKey: ["document-stream"] });
      void queryClient.invalidateQueries({ queryKey: ["vocab-cards"] });
      void queryClient.invalidateQueries({ queryKey: ["vocab-stats"] });
      onSynced?.(report);
    },
    onError: (err) => {
      setNotice({ tone: "danger", message: errorText(err) });
    },
  });

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="E2EE 加密同步"
      description="零知识无锁 WebDAV / S3 端到端加密同步（Argon2id + XChaCha20-Poly1305），口令永不离开本地。"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        {!hasAnyCapability ? (
          <StatusBanner tone="warning" message="当前环境未提供 E2EE 加密同步接口。" />
        ) : null}

        {statusQuery.isError ? (
          <StatusBanner tone="danger" message={errorText(statusQuery.error)} />
        ) : null}

        {canGetStatus && statusQuery.isLoading ? (
          <div style={{ fontSize: 13, color: "var(--lumi-fg-muted)" }}>
            正在读取 E2EE 保险库状态…
          </div>
        ) : (
          <E2eeStatusCard
            status={status}
            syncing={syncMutation.isPending}
            onSync={() => {
              if (!canSync || syncMutation.isPending) return;
              syncMutation.mutate();
            }}
            onUnlock={canUnlock ? () => setActivePanel("unlock") : undefined}
            onConfigure={canConfigure ? () => setActivePanel("configure") : undefined}
          />
        )}

        {notice ? (
          <StatusBanner
            tone={notice.tone}
            message={notice.message}
            onDismiss={() => setNotice(null)}
          />
        ) : null}

        {lastReport ? (
          <dl
            aria-label="E2EE 同步报告"
            style={{
              margin: 0,
              display: "grid",
              gridTemplateColumns: "repeat(auto-fit, minmax(100px, 1fr))",
              gap: 8,
              padding: "10px 12px",
              borderRadius: "var(--lumi-radius-md)",
              border: "1px solid var(--lumi-border)",
              background: "var(--lumi-bg-subtle)",
              fontSize: 12,
            }}
          >
            <ReportCell label="推送密文包" value={String(lastReport.pushed_packs)} />
            <ReportCell label="接受远端事件" value={String(lastReport.pulled_events_accepted)} />
            <ReportCell label="上传原书" value={String(lastReport.uploaded_blobs)} />
            <ReportCell label="下载原书" value={String(lastReport.downloaded_blobs)} />
            <ReportCell label="密钥代数" value={`v${lastReport.wrap_generation}`} />
          </dl>
        ) : null}

        {hasAnyCapability ? (
          <div role="tablist" aria-label="E2EE 操作面板" style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            <Button
              size="sm"
              role="tab"
              aria-selected={activePanel === "configure"}
              variant={activePanel === "configure" ? "primary" : "secondary"}
              onClick={() => setActivePanel("configure")}
            >
              配置 / 初始化
            </Button>
            <Button
              size="sm"
              role="tab"
              aria-selected={activePanel === "unlock"}
              variant={activePanel === "unlock" ? "primary" : "secondary"}
              onClick={() => setActivePanel("unlock")}
            >
              口令解锁
            </Button>
            <Button
              size="sm"
              role="tab"
              aria-selected={activePanel === "rotate"}
              variant={activePanel === "rotate" ? "primary" : "secondary"}
              onClick={() => setActivePanel("rotate")}
            >
              轮换口令
            </Button>
          </div>
        ) : null}

        {activePanel === "configure" && canConfigure ? (
          <form
            onSubmit={(event) => {
              event.preventDefault();
              if (configureMutation.isPending) return;
              setNotice(null);
              configureMutation.mutate();
            }}
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 10,
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 12,
            }}
          >
            <label style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 13, fontWeight: 600, color: "var(--lumi-fg-secondary)" }}>
              存储后端
              <select
                aria-label="存储后端"
                value={backend}
                onChange={(event) => setBackend(event.target.value as E2eeBackendKind)}
                className="lumi-focusable"
                style={{
                  minHeight: 44,
                  padding: "8px 12px",
                  borderRadius: "var(--lumi-radius-md)",
                  border: "1px solid var(--lumi-border)",
                  background: "var(--lumi-bg-surface)",
                  color: "var(--lumi-fg-primary)",
                  fontSize: 14,
                }}
              >
                {BACKEND_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </label>

            <TextField
              label="端点 URL"
              value={endpointUrl}
              onChange={(event) => setEndpointUrl(event.target.value)}
              placeholder={
                backend === "s3"
                  ? "https://s3.amazonaws.com"
                  : backend === "memory"
                    ? "memory://local"
                    : "https://dav.example.com/dav"
              }
            />

            <TextField
              label="Bucket / 根目录"
              value={bucketOrRoot}
              onChange={(event) => setBucketOrRoot(event.target.value)}
              placeholder="lumirss-vault"
            />

            <TextField
              label="Region（S3 可选）"
              value={region}
              onChange={(event) => setRegion(event.target.value)}
              placeholder="us-east-1"
            />

            <TextField
              label="Access Key / 用户名"
              value={accessKeyOrUser}
              onChange={(event) => setAccessKeyOrUser(event.target.value)}
              autoComplete="username"
            />

            <TextField
              label="Secret Key / 密码"
              type="password"
              value={secretKeyOrPassword}
              onChange={(event) => setSecretKeyOrPassword(event.target.value)}
              placeholder={status.has_credentials ? "已保存凭据，留空保持不变" : "输入访问密钥或密码"}
              autoComplete="current-password"
            />

            <TextField
              label="主加密口令（至少 10 位）"
              type="password"
              value={passphrase}
              onChange={(event) => setPassphrase(event.target.value)}
              placeholder={
                status.initialized ? "已初始化，留空保持不变" : "至少 10 个字符，请妥善备份"
              }
              autoComplete="new-password"
            />

            <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
              <input
                type="checkbox"
                checked={allowPrivateEndpoint}
                onChange={(event) => setAllowPrivateEndpoint(event.target.checked)}
              />
              允许私有 / 局域网端点（SSRF 白名单）
            </label>

            <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
              <input
                type="checkbox"
                checked={enabled}
                onChange={(event) => setEnabled(event.target.checked)}
              />
              启用 E2EE 加密同步
            </label>

            <Button type="submit" variant="primary" disabled={configureMutation.isPending}>
              {configureMutation.isPending ? "正在保存…" : "保存 E2EE 配置"}
            </Button>
          </form>
        ) : null}

        {activePanel === "unlock" && canUnlock ? (
          <form
            onSubmit={(event) => {
              event.preventDefault();
              if (unlockMutation.isPending) return;
              setNotice(null);
              unlockMutation.mutate();
            }}
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 10,
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 12,
            }}
          >
            <TextField
              label="主加密口令"
              type="password"
              value={unlockPassphrase}
              onChange={(event) => setUnlockPassphrase(event.target.value)}
              placeholder="输入主口令以解封本地主密钥"
              autoComplete="current-password"
            />
            <Button type="submit" variant="primary" disabled={unlockMutation.isPending}>
              {unlockMutation.isPending ? "正在解锁…" : "确认解锁保险库"}
            </Button>
          </form>
        ) : null}

        {activePanel === "rotate" && canRotate ? (
          <form
            onSubmit={(event) => {
              event.preventDefault();
              if (rotateMutation.isPending) return;
              setNotice(null);
              rotateMutation.mutate();
            }}
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 10,
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 12,
            }}
          >
            <TextField
              label="当前主口令"
              type="password"
              value={oldPassphrase}
              onChange={(event) => setOldPassphrase(event.target.value)}
              autoComplete="current-password"
            />
            <TextField
              label="新主口令（至少 10 位）"
              type="password"
              value={newPassphrase}
              onChange={(event) => setNewPassphrase(event.target.value)}
              placeholder="至少 10 个字符"
              autoComplete="new-password"
            />
            <Button type="submit" variant="primary" disabled={rotateMutation.isPending}>
              {rotateMutation.isPending ? "正在轮换…" : "轮换主口令"}
            </Button>
          </form>
        ) : null}
      </div>
    </ModalDialog>
  );
}

function ReportCell({ label, value }: { label: string; value: string }): React.ReactElement {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
      <dt style={{ fontSize: 11, color: "var(--lumi-fg-muted)" }}>{label}</dt>
      <dd style={{ margin: 0, fontSize: 14, fontWeight: 700, color: "var(--lumi-fg-primary)" }}>
        {value}
      </dd>
    </div>
  );
}
