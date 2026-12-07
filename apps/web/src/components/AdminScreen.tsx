/** Folo-inspired Multi-Account Operator Console (`/admin`, lazy-loaded). */

import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ArrowLeft, Copy, Plus, Shield, Trash2 } from 'lucide-react'
import {
  ApiError,
  createAdminInvite,
  getAdminSystem,
  getFreshRssPool,
  getRegistrationPolicy,
  listAdminAudit,
  listAdminInvites,
  listAdminUsers,
  pauseAdminUser,
  registerFreshRssPool,
  resetAdminUserPassword,
  resumeAdminUser,
  revokeAdminInvite,
  revokeAdminUserSessions,
  setAdminUserRole,
  updateRegistrationPolicy,
} from '../api/client'
import { navigateAppRoute } from '../lib/app-route'
import { formatTimestamp } from '../lib/date-format'
import {
  clearStepUpToken,
  isStepUpRequiredError,
  mintAdminStepUp,
  type StepUpScope,
} from '../lib/step-up'
import { Button } from './ui/Button'
import { Dialog } from './ui/Dialog'
import { Select } from './ui/Select'
import { Switch } from './ui/Switch'
import { Tabs } from './ui/Tabs'

type AdminTab = 'members' | 'pool' | 'system'

export default function AdminScreen() {
  const [tab, setTab] = useState<AdminTab>('members')
  const [notice, setNotice] = useState<string | null>(null)
  const [createdToken, setCreatedToken] = useState<string | null>(null)
  const [inviteLabel, setInviteLabel] = useState('')
  const [inviteTtl, setInviteTtl] = useState('72')

  // FreshRSS Pool Registration Form
  const [poolUser, setPoolUser] = useState('')
  const [poolBaseUrl, setPoolBaseUrl] = useState('')
  const [poolPassword, setPoolPassword] = useState('')

  // Step-Up Re-Authentication State
  const [stepUpPending, setStepUpPending] = useState<{
    scope: StepUpScope
    retry: () => Promise<void>
  } | null>(null)
  const [stepUpPassword, setStepUpPassword] = useState('')
  const [stepUpError, setStepUpError] = useState<string | null>(null)
  const [stepUpBusy, setStepUpBusy] = useState(false)

  const usersQuery = useQuery({
    queryKey: ['admin-users'],
    queryFn: () => listAdminUsers(),
  })
  const invitesQuery = useQuery({
    queryKey: ['admin-invites'],
    queryFn: () => listAdminInvites(),
  })
  const policyQuery = useQuery({
    queryKey: ['admin-reg-policy'],
    queryFn: () => getRegistrationPolicy(),
  })
  const poolQuery = useQuery({
    queryKey: ['admin-pool'],
    queryFn: () => getFreshRssPool(),
    enabled: tab === 'pool',
  })
  const systemQuery = useQuery({
    queryKey: ['admin-system'],
    queryFn: () => getAdminSystem(),
    enabled: tab === 'system',
  })
  const auditQuery = useQuery({
    queryKey: ['admin-audit'],
    queryFn: () => listAdminAudit(60),
    enabled: tab === 'system',
  })

  const runWithStepUp = async (fn: () => Promise<void>) => {
    try {
      await fn()
    } catch (err) {
      if (isStepUpRequiredError(err) && err instanceof ApiError) {
        setStepUpError(null)
        setStepUpPassword('')
        setStepUpPending({
          scope: {
            operation: err.extra?.operation ?? null,
            targetUserId: err.extra?.targetUserId ?? null,
          },
          retry: fn,
        })
        return
      }
      setNotice(err instanceof Error ? err.message : '管理操作失败')
    }
  }

  const handleConfirmStepUp = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!stepUpPending) return
    setStepUpBusy(true)
    setStepUpError(null)
    try {
      await mintAdminStepUp(stepUpPassword, stepUpPending.scope)
      const retryFn = stepUpPending.retry
      setStepUpPending(null)
      setStepUpPassword('')
      await retryFn()
    } catch (err) {
      setStepUpError(err instanceof Error ? err.message : '管理员密码验证失败')
    } finally {
      setStepUpBusy(false)
    }
  }

  const handleCreateInvite = async (e: React.FormEvent) => {
    e.preventDefault()
    try {
      const created = await createAdminInvite({
        label: inviteLabel.trim() || undefined,
        ttlHours: Number(inviteTtl) || 72,
        kind: 'signup',
      })
      const link = `${window.location.origin}/activate?token=${encodeURIComponent(created.token)}`
      setCreatedToken(link)
      setInviteLabel('')
      await invitesQuery.refetch()
    } catch (err) {
      setNotice(err instanceof Error ? err.message : '生成邀请链接失败')
    }
  }

  const handleAddPoolMember = async (e: React.FormEvent) => {
    e.preventDefault()
    try {
      await registerFreshRssPool({
        freshrssUsername: poolUser.trim(),
        freshrssBaseUrl: poolBaseUrl.trim(),
        apiPassword: poolPassword,
      })
      setPoolUser('')
      setPoolPassword('')
      await poolQuery.refetch()
      setNotice('FreshRSS 账号已加入预置池')
    } catch (err) {
      setNotice(err instanceof Error ? err.message : '添加 FreshRSS 账号失败')
    }
  }

  return (
    <div className="min-h-dvh bg-[var(--lumi-canvas)] text-[var(--lumi-text-primary)]">
      <header className="lumi-glass sticky top-0 z-10 border-b border-[var(--lumi-border)]">
        <div className="mx-auto flex h-14 max-w-5xl items-center justify-between px-4">
          <div className="flex items-center gap-2.5">
            <Shield className="size-5 text-[var(--lumi-accent)]" />
            <h1 className="text-base font-bold tracking-tight">LumiRSS 运营管理台</h1>
          </div>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => navigateAppRoute('app')}
          >
            <ArrowLeft className="size-4" />
            返回阅读器
          </Button>
        </div>
      </header>

      <main className="mx-auto max-w-5xl space-y-6 px-4 py-6">
        {notice && (
          <div className="rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-accent-soft)] px-4 py-2.5 text-xs text-[var(--lumi-accent-text)]">
            {notice}
          </div>
        )}

        {createdToken && (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-accent)]/40 bg-[var(--lumi-surface-elevated)] p-4 text-xs">
            <div className="min-w-0 flex-1">
              <div className="font-semibold text-[var(--lumi-accent-text)]">
                一次性激活链接已生成（仅显示本次，请立即复制发送给受邀成员）：
              </div>
              <div className="mt-1 break-all font-mono text-[var(--lumi-text-primary)]">
                {createdToken}
              </div>
            </div>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => {
                void navigator.clipboard?.writeText(createdToken)
                setNotice('邀请链接已复制到剪贴板')
              }}
            >
              <Copy className="size-3.5" />
              复制链接
            </Button>
          </div>
        )}

        <Tabs
          aria-label="管理台视图"
          value={tab}
          onValueChange={setTab}
          options={[
            { value: 'members', label: '成员与邀请' },
            { value: 'pool', label: 'FreshRSS 账号池' },
            { value: 'system', label: '系统状态与审计日志' },
          ]}
          panels={{
            members: (
              <div className="space-y-6">
                {/* Instance Public Registration Policy */}
                <section className="flex items-center justify-between rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                  <div>
                    <div className="text-sm font-semibold">允许公开自助注册</div>
                    <p className="text-xs text-[var(--lumi-text-secondary)]">
                      默认关闭（仅限邀请码激活）；开启后登录页将展示「注册新账号」入口
                    </p>
                  </div>
                  <Switch
                    label="允许公开自助注册"
                    checked={Boolean(policyQuery.data?.allowPublicRegistration)}
                    onCheckedChange={(v) => {
                      void runWithStepUp(async () => {
                        await updateRegistrationPolicy(v)
                        await policyQuery.refetch()
                      })
                    }}
                  />
                </section>

                {/* Create Invite */}
                <section className="space-y-3 rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                  <h2 className="text-sm font-semibold">签发新成员邀请码</h2>
                  <form
                    onSubmit={(e) => void handleCreateInvite(e)}
                    className="flex flex-wrap gap-2"
                  >
                    <input
                      type="text"
                      value={inviteLabel}
                      onChange={(e) => setInviteLabel(e.target.value)}
                      placeholder="邀请备注（如：给朋友的邀请）"
                      className="h-9 min-w-52 flex-1 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-xs"
                    />
                    <Select
                      aria-label="邀请有效期"
                      value={inviteTtl}
                      onChange={(e) => setInviteTtl(e.target.value)}
                      options={[
                        { value: '24', label: '24 小时有效' },
                        { value: '72', label: '3 天有效' },
                        { value: '168', label: '7 天有效' },
                      ]}
                    />
                    <Button type="submit" variant="primary" size="sm">
                      <Plus className="size-3.5" />
                      生成邀请链接
                    </Button>
                  </form>

                  {(invitesQuery.data ?? []).length > 0 && (
                    <div className="divide-y divide-[var(--lumi-separator)] pt-2 text-xs">
                      {(invitesQuery.data ?? []).slice(0, 12).map((inv) => (
                        <div
                          key={inv.id}
                          className="flex flex-wrap items-center justify-between gap-2 py-2"
                        >
                          <div>
                            <span className="font-medium">
                              {inv.label || (inv.kind === 'recovery' ? '密码恢复码' : '注册邀请')}
                            </span>
                            <span className="ml-2 text-[var(--lumi-text-tertiary)]">
                              {inv.usedAt
                                ? `已由 ${inv.usedBy ?? ''} 使用`
                                : inv.revokedAt
                                  ? '已撤销'
                                  : `过期于 ${formatTimestamp(inv.expiresAt)}`}
                            </span>
                          </div>
                          {!inv.usedAt && !inv.revokedAt && (
                            <Button
                              variant="ghost"
                              size="sm"
                              onClick={() => {
                                void revokeAdminInvite(inv.id).then(() =>
                                  invitesQuery.refetch(),
                                )
                              }}
                            >
                              <Trash2 className="size-3.5 text-[var(--lumi-danger)]" />
                              撤销
                            </Button>
                          )}
                        </div>
                      ))}
                    </div>
                  )}
                </section>

                {/* Users Table */}
                <section className="space-y-3 rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                  <h2 className="text-sm font-semibold">
                    注册成员 ({usersQuery.data?.length ?? 0})
                  </h2>
                  <div className="divide-y divide-[var(--lumi-separator)] text-xs">
                    {(usersQuery.data ?? []).map((user) => (
                      <div
                        key={user.id}
                        className="flex flex-wrap items-center justify-between gap-3 py-3"
                      >
                        <div>
                          <div className="flex items-center gap-2">
                            <span className="text-sm font-semibold">{user.username}</span>
                            <span className="rounded bg-[var(--lumi-surface)] px-1.5 py-0.5 font-mono text-[10px] uppercase">
                              {user.role}
                            </span>
                            {user.status === 'paused' && (
                              <span className="rounded bg-[var(--lumi-danger)]/15 px-1.5 py-0.5 text-[10px] text-[var(--lumi-danger)]">
                                已暂停
                              </span>
                            )}
                          </div>
                          <div className="mt-0.5 text-[11px] text-[var(--lumi-text-tertiary)]">
                            创建于 {formatTimestamp(user.createdAt)} · 最近登录{' '}
                            {formatTimestamp(user.lastLoginAt) || '从未'}
                          </div>
                        </div>

                        {user.role !== 'owner' && (
                          <div className="flex flex-wrap items-center gap-1.5">
                            <Select
                              aria-label={`修改 ${user.username} 角色`}
                              value={user.role}
                              onChange={(e) => {
                                const nextRole = e.target.value as 'member' | 'admin'
                                void runWithStepUp(async () => {
                                  await setAdminUserRole(user.id, nextRole)
                                  await usersQuery.refetch()
                                })
                              }}
                              options={[
                                { value: 'member', label: '成员' },
                                { value: 'admin', label: '管理员' },
                              ]}
                            />
                            <Button
                              variant="secondary"
                              size="sm"
                              onClick={() => {
                                void runWithStepUp(async () => {
                                  if (user.status === 'paused') {
                                    await resumeAdminUser(user.id)
                                  } else {
                                    await pauseAdminUser(user.id)
                                  }
                                  await usersQuery.refetch()
                                })
                              }}
                            >
                              {user.status === 'paused' ? '恢复账号' : '暂停账号'}
                            </Button>
                            <Button
                              variant="ghost"
                              size="sm"
                              onClick={() => {
                                void revokeAdminUserSessions(user.id).then(() =>
                                  setNotice(`已吊销 ${user.username} 的全部登录会话`),
                                )
                              }}
                            >
                              下线会话
                            </Button>
                            <Button
                              variant="ghost"
                              size="sm"
                              onClick={() => {
                                void runWithStepUp(async () => {
                                  const res = await resetAdminUserPassword(user.id)
                                  setCreatedToken(
                                    `${window.location.origin}/activate?token=${encodeURIComponent(res.recoveryToken)}`,
                                  )
                                })
                              }}
                            >
                              生成重置密码链接
                            </Button>
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                </section>
              </div>
            ),

            pool: (
              <div className="space-y-6">
                <section className="space-y-3 rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                  <h2 className="text-sm font-semibold">FreshRSS 独立账号池</h2>
                  <p className="text-xs text-[var(--lumi-text-secondary)]">
                    可用：{poolQuery.data?.ready ?? 0} · 预留：{poolQuery.data?.held ?? 0} · 已分配：
                    {poolQuery.data?.assigned ?? 0}
                  </p>
                  <form
                    onSubmit={(e) => void handleAddPoolMember(e)}
                    className="grid gap-2.5 sm:grid-cols-3"
                  >
                    <input
                      type="url"
                      required
                      value={poolBaseUrl}
                      onChange={(e) => setPoolBaseUrl(e.target.value)}
                      placeholder="FreshRSS Base URL (http://freshrss:80)"
                      className="h-9 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-xs"
                    />
                    <input
                      type="text"
                      required
                      value={poolUser}
                      onChange={(e) => setPoolUser(e.target.value)}
                      placeholder="FreshRSS 用户名"
                      className="h-9 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-xs"
                    />
                    <input
                      type="password"
                      required
                      autoComplete="new-password"
                      value={poolPassword}
                      onChange={(e) => setPoolPassword(e.target.value)}
                      placeholder="FreshRSS API 密码"
                      className="h-9 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-xs"
                    />
                    <div className="flex justify-end sm:col-span-3">
                      <Button type="submit" variant="primary" size="sm">
                        登记到账号池
                      </Button>
                    </div>
                  </form>
                </section>
              </div>
            ),

            system: (
              <div className="space-y-6">
                {systemQuery.data && (
                  <section className="grid gap-3 sm:grid-cols-3">
                    <div className="rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                      <div className="text-xs text-[var(--lumi-text-tertiary)]">版本与运行时</div>
                      <div className="mt-1 font-mono text-sm font-semibold">
                        v{systemQuery.data.version} ({systemQuery.data.commit})
                      </div>
                      <div className="mt-0.5 text-xs text-[var(--lumi-text-secondary)]">
                        Python {systemQuery.data.python}
                      </div>
                    </div>
                    <div className="rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                      <div className="text-xs text-[var(--lumi-text-tertiary)]">活跃账户 / 会话</div>
                      <div className="mt-1 font-mono text-sm font-semibold">
                        {systemQuery.data.counts.activeUsers} / {systemQuery.data.counts.sessions}
                      </div>
                    </div>
                    <div className="rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                      <div className="text-xs text-[var(--lumi-text-tertiary)]">已索引条目 / 资料</div>
                      <div className="mt-1 font-mono text-sm font-semibold">
                        {systemQuery.data.counts.entriesIndexed} /{' '}
                        {systemQuery.data.counts.libraryItems}
                      </div>
                    </div>
                  </section>
                )}

                <section className="space-y-2 rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-4">
                  <h2 className="text-sm font-semibold">安全审计日志</h2>
                  <div className="max-h-96 divide-y divide-[var(--lumi-separator)] overflow-y-auto text-xs">
                    {(auditQuery.data ?? []).map((entry) => (
                      <div key={entry.id} className="flex flex-wrap justify-between gap-2 py-2">
                        <span>
                          <strong className="font-mono">{entry.actor}</strong> · {entry.action} (
                          {entry.objectType}:{entry.objectId})
                        </span>
                        <span className="font-mono text-[11px] text-[var(--lumi-text-tertiary)]">
                          {formatTimestamp(entry.at)}
                        </span>
                      </div>
                    ))}
                  </div>
                </section>
              </div>
            ),
          }}
        />
      </main>

      {/* Admin Step-Up Password Confirmation Dialog */}
      <Dialog
        open={stepUpPending !== null}
        onClose={() => {
          if (stepUpBusy) return
          clearStepUpToken()
          setStepUpPending(null)
        }}
        title="管理员身份二次验证"
      >
        <form onSubmit={(e) => void handleConfirmStepUp(e)} className="space-y-3.5">
          <p className="text-xs text-[var(--lumi-text-secondary)]">
            此项为敏感管理操作，请输入您当前的管理员密码以确认执行。
          </p>
          <input
            type="password"
            required
            autoComplete="current-password"
            value={stepUpPassword}
            onChange={(e) => setStepUpPassword(e.target.value)}
            placeholder="当前管理员密码"
            data-lumi-focus-ring=""
            className="h-9.5 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
          />
          {stepUpError && <p className="text-xs text-[var(--lumi-danger)]">{stepUpError}</p>}
          <div className="flex justify-end gap-2 pt-2">
            <Button
              variant="secondary"
              size="sm"
              onClick={() => {
                clearStepUpToken()
                setStepUpPending(null)
              }}
            >
              取消
            </Button>
            <Button type="submit" variant="primary" size="sm" loading={stepUpBusy}>
              验证并继续
            </Button>
          </div>
        </form>
      </Dialog>
    </div>
  )
}
