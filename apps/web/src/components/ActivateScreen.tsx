/** Invite Activation & Password Recovery Screen (`/activate`). */

import { useEffect, useState } from 'react'
import { Sparkles } from 'lucide-react'
import {
  activateAccount,
  getActivationPreview,
  recoverAccountPassword,
} from '../api/client'
import { navigateAppRoute, readActivateToken } from '../lib/app-route'
import { passwordStrength } from '../lib/password-strength'
import { completeAuthenticatedTransition } from './AuthEntrance'
import { Button } from './ui/Button'
import { PasswordStrengthMeter } from './ui/PasswordStrengthMeter'

export default function ActivateScreen() {
  const [token, setToken] = useState(() => readActivateToken() ?? '')
  const [kind, setKind] = useState<'signup' | 'recovery'>('signup')
  const [username, setUsername] = useState('')
  const [displayName, setDisplayName] = useState('')
  const [password, setPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    const trimmed = token.trim()
    if (!trimmed) return
    let cancelled = false
    getActivationPreview(trimmed)
      .then((res) => {
        if (cancelled) return
        if (res.kind === 'recovery') setKind('recovery')
        else setKind('signup')
      })
      .catch(() => {
        /* user may still be typing token */
      })
    return () => {
      cancelled = true
    }
  }, [token])

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    setSubmitting(true)
    setError(null)
    try {
      if (kind === 'recovery') {
        const res = await recoverAccountPassword({
          token: token.trim(),
          newPassword: password,
        })
        completeAuthenticatedTransition(res)
      } else {
        const res = await activateAccount({
          token: token.trim(),
          username: username.trim(),
          password,
          ...(displayName.trim() ? { displayName: displayName.trim() } : {}),
        })
        completeAuthenticatedTransition(res)
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : '激活失败，请检查邀请码是否有效。')
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <main className="flex min-h-dvh items-center justify-center bg-[var(--lumi-canvas)] p-4 text-[var(--lumi-text-primary)]">
      <div className="w-full max-w-sm rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-6 shadow-[var(--lumi-shadow-dialog)]">
        <div className="mb-5 flex flex-col items-center text-center">
          <div className="mb-3 flex size-11 items-center justify-center rounded-2xl bg-[var(--lumi-accent)] text-white">
            <Sparkles className="size-5" />
          </div>
          <h1 className="text-lg font-bold tracking-tight">
            {kind === 'recovery' ? '重置账户密码' : '激活邀请账户'}
          </h1>
          <p className="mt-1 text-xs text-[var(--lumi-text-secondary)]">
            {kind === 'recovery'
              ? '使用管理员发放的一次性恢复令牌重设密码'
              : '凭一次性邀请码创建你的专属独立账户'}
          </p>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3.5">
          <div className="space-y-1">
            <label
              htmlFor="activate-token"
              className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
            >
              邀请码 / 恢复令牌
            </label>
            <input
              id="activate-token"
              type="text"
              required
              value={token}
              onChange={(e) => setToken(e.target.value)}
              placeholder="粘贴邀请令牌"
              data-lumi-focus-ring=""
              className="h-9.5 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 font-mono text-xs"
            />
          </div>

          {kind === 'signup' && (
            <>
              <div className="space-y-1">
                <label
                  htmlFor="activate-username"
                  className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
                >
                  设置用户名
                </label>
                <input
                  id="activate-username"
                  type="text"
                  autoComplete="username"
                  required
                  value={username}
                  onChange={(e) => setUsername(e.target.value)}
                  placeholder="例如：alice"
                  data-lumi-focus-ring=""
                  className="h-9.5 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
                />
              </div>

              <div className="space-y-1">
                <label
                  htmlFor="activate-display"
                  className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
                >
                  显示昵称（可选）
                </label>
                <input
                  id="activate-display"
                  type="text"
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  placeholder="用于界面展示的名称"
                  data-lumi-focus-ring=""
                  className="h-9.5 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
                />
              </div>
            </>
          )}

          <div className="space-y-1">
            <label
              htmlFor="activate-password"
              className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
            >
              {kind === 'recovery' ? '新登录密码' : '设置登录密码'}
            </label>
            <input
              id="activate-password"
              type="password"
              autoComplete="new-password"
              required
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="至少 8 位字符"
              data-lumi-focus-ring=""
              className="h-9.5 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
            />
            <PasswordStrengthMeter strength={passwordStrength(password)} />
          </div>

          {error && (
            <p role="alert" className="text-xs text-[var(--lumi-danger)]">
              {error}
            </p>
          )}

          <Button
            type="submit"
            variant="primary"
            loading={submitting}
            className="w-full"
          >
            {kind === 'recovery' ? '确认重置密码' : '激活并进入阅读'}
          </Button>
        </form>

        <div className="mt-4 text-center">
          <button
            type="button"
            onClick={() => navigateAppRoute('app')}
            className="text-xs text-[var(--lumi-text-secondary)] hover:text-[var(--lumi-accent-text)] hover:underline"
          >
            返回登录页
          </button>
        </div>
      </div>
    </main>
  )
}
