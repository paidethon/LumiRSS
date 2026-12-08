import React, { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { LumiTransport } from "@lumi/contracts";
import { Button, ModalDialog, TextField } from "@lumi/ui";

export interface AdminConsoleModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  transport: LumiTransport;
  allowPublicRegistration: boolean;
}

export function AdminConsoleModal({
  open,
  onOpenChange,
  transport,
  allowPublicRegistration,
}: AdminConsoleModalProps): React.ReactElement {
  const queryClient = useQueryClient();
  const [inviteNote, setInviteNote] = useState("");
  const [latestInviteCode, setLatestInviteCode] = useState<string | null>(null);
  const [rebuildMsg, setRebuildMsg] = useState<string | null>(null);

  const usersQuery = useQuery({
    queryKey: ["admin-users"],
    queryFn: () => transport.listUsers(),
  });

  const createInviteMutation = useMutation({
    mutationFn: () =>
      transport.createInvite({
        note: inviteNote.trim() || null,
        expires_in_hours: 72,
      }),
    onSuccess: (res) => {
      setLatestInviteCode(res.invite_code);
      setInviteNote("");
    },
  });

  const policyMutation = useMutation({
    mutationFn: (allow: boolean) => transport.setRegistrationPolicy(allow),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["bootstrap"] });
    },
  });

  const rebuildMutation = useMutation({
    mutationFn: () => transport.rebuildProjections(),
    onSuccess: (report) => {
      setRebuildMsg(
        `投影确定性重放完成：共重放 ${report.replayed_events} 条事件，校验文档 ${report.documents_count} 篇 / 批注 ${report.annotations_count} 条。`,
      );
      void queryClient.invalidateQueries({ queryKey: ["workspace"] });
    },
  });

  return (
    <ModalDialog
      open={open}
      onOpenChange={onOpenChange}
      title="lumid 实例管理与多账号隔离"
      description="每个账号独占独立的 data/users/<uid>/lumi.sqlite，无需外部 FreshRSS 账号池"
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 16 }}>
        <div style={{ display: "flex", gap: 8, alignItems: "flex-end", flexWrap: "wrap" }}>
          <div style={{ flex: "1 1 220px" }}>
            <TextField
              label="生成一次性邀请码（72 小时有效）"
              value={inviteNote}
              onChange={(e) => setInviteNote(e.target.value)}
              placeholder="备注：例如 家人 iPad / 团队成员"
            />
          </div>
          <Button variant="primary" onClick={() => createInviteMutation.mutate()}>
            生成邀请码
          </Button>
        </div>

        {latestInviteCode ? (
          <div
            style={{
              padding: 12,
              background: "var(--lumi-accent-soft)",
              borderRadius: "var(--lumi-radius-md)",
              fontSize: 13,
              wordBreak: "break-all",
            }}
          >
            <strong>一次性邀请码（请立即复制，服务端仅存 SHA-256）：</strong>
            <div style={{ marginTop: 4, fontFamily: "monospace" }}>{latestInviteCode}</div>
          </div>
        ) : null}

        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 8,
            flexWrap: "wrap",
          }}
        >
          <span style={{ fontSize: 13 }}>允许公开自助注册（默认关闭）</span>
          <Button
            size="sm"
            variant={allowPublicRegistration ? "primary" : "secondary"}
            onClick={() => policyMutation.mutate(!allowPublicRegistration)}
          >
            {allowPublicRegistration ? "已开启（点击关闭）" : "已关闭（点击开启）"}
          </Button>
        </div>

        <div style={{ borderTop: "1px solid var(--lumi-border)", paddingTop: 12 }}>
          <div style={{ fontSize: 13, fontWeight: 700, marginBottom: 6 }}>
            已激活成员 ({usersQuery.data?.length ?? 0})
          </div>
          {usersQuery.data?.map((u) => (
            <div
              key={u.id}
              style={{
                fontSize: 12,
                padding: "6px 0",
                borderBottom: "1px solid var(--lumi-border)",
                display: "flex",
                justifyContent: "space-between",
                gap: 8,
                flexWrap: "wrap",
              }}
            >
              <span>
                {u.username} ({u.role})
              </span>
              <span style={{ color: "var(--lumi-fg-muted)", fontFamily: "monospace" }}>
                users/{u.id.slice(0, 8)}…/lumi.sqlite
              </span>
            </div>
          ))}
        </div>

        <div style={{ borderTop: "1px solid var(--lumi-border)", paddingTop: 12 }}>
          <Button size="sm" onClick={() => rebuildMutation.mutate()}>
            验证从事件日志重放并重建当前账号投影
          </Button>
          {rebuildMsg ? (
            <div style={{ marginTop: 8, fontSize: 12, color: "var(--lumi-success)" }}>
              {rebuildMsg}
            </div>
          ) : null}
        </div>
      </div>
    </ModalDialog>
  );
}
