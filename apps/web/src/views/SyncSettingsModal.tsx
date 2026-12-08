import React, { useState } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import type { LumiTransport, SyncStatusSnapshot } from "@lumi/contracts";
import { Button, ModalDialog, StatusBanner, TextField } from "@lumi/ui";

export interface SyncSettingsModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  status: SyncStatusSnapshot | undefined;
}

function errorText(err: unknown): string {
  if (err instanceof Error && err.message.trim()) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "未知错误";
}

export function SyncSettingsModal({
  open,
  onOpenChange,
  transport,
  status,
}: SyncSettingsModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [serverUrl, setServerUrl] = useState(status?.server_url ?? "");
  const [username, setUsername] = useState(status?.remote_username ?? "");
  const [password, setPassword] = useState("");
  const [sessionToken, setSessionToken] = useState("");
  const [enabled, setEnabled] = useState(status?.enabled ?? false);
  const [formError, setFormError] = useState<string | null>(null);

  const configureMutation = useMutation({
    mutationFn: () =>
      transport.configureSync({
        server_url: serverUrl.trim(),
        username: username.trim() || null,
        password: password.length > 0 ? password : null,
        session_token: sessionToken.trim() || null,
        enabled,
      }),
    onSuccess: (snap) => {
      setFormError(null);
      setPassword("");
      queryClient.setQueryData(["sync-status"], snap);
      void queryClient.invalidateQueries({ queryKey: ["sync-status"] });
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
    onError: (err) => {
      setFormError(errorText(err));
    },
  });

  const shown = configureMutation.data ?? status;

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="远端同步设置"
      description="桌面端把本地事件日志与自托管 lumid 增量对齐"
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (configureMutation.isPending) return;
          if (!serverUrl.trim()) {
            setFormError("请填写远端 lumid 地址");
            return;
          }
          setFormError(null);
          configureMutation.mutate();
        }}
        style={{ display: "flex", flexDirection: "column", gap: 12 }}
      >
        <TextField
          label="远端 lumid 地址"
          value={serverUrl}
          onChange={(event) => setServerUrl(event.target.value)}
          placeholder="https://rss.example.com"
          required
        />
        <TextField
          label="用户名"
          value={username}
          onChange={(event) => setUsername(event.target.value)}
          autoComplete="username"
        />
        <TextField
          label="密码"
          type="password"
          value={password}
          onChange={(event) => setPassword(event.target.value)}
          autoComplete="current-password"
        />
        <TextField
          label="会话令牌（可选）"
          value={sessionToken}
          onChange={(event) => setSessionToken(event.target.value)}
          placeholder="已有 session 时可代替密码"
        />
        <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
          <input
            type="checkbox"
            checked={enabled}
            onChange={(event) => setEnabled(event.target.checked)}
          />
          启用远端同步
        </label>
        {formError ? <StatusBanner tone="danger" message={formError} /> : null}
        {configureMutation.isSuccess ? (
          <StatusBanner tone="success" message="远端同步配置已保存" />
        ) : null}
        <Button type="submit" variant="primary" disabled={configureMutation.isPending}>
          {configureMutation.isPending ? "正在保存…" : "保存同步设置"}
        </Button>
        {shown ? (
          <div
            style={{
              borderTop: "1px solid var(--lumi-border)",
              paddingTop: 12,
              display: "flex",
              flexDirection: "column",
              gap: 4,
              fontSize: 12,
              color: "var(--lumi-fg-secondary)",
            }}
          >
            <div>远端账号：{shown.remote_username ?? "—"}</div>
            <div>已拉取远端序号：{shown.last_pulled_remote_seq}</div>
            <div>已推送本地序号：{shown.last_pushed_local_seq}</div>
            <div>远端头序号：{shown.remote_head_seq ?? "—"}</div>
            <div>最近错误：{shown.last_error ?? "无"}</div>
          </div>
        ) : null}
      </form>
    </ModalDialog>
  );
}
