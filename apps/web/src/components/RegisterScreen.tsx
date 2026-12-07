/** Public Account Registration Screen (`/register`, gated by instance policy). */

import { useState } from 'react'
import { Sparkles } from 'lucide-react'
import { registerPublicAccount } from '../api/client'
import { navigateAppRoute } from '../lib/app-route'
import { passwordStrength } from '../lib/password-strength'
import { completeAuthenticatedTransition } from './AuthEntrance'
import { Button } from './ui/Button'
import { PasswordStrengthMeter } from './ui/PasswordStrengthMeter'

export default function RegisterScreen() {
  const [username, setUsername] = useState('')
  const [displayName, setDisplayName] = useState('')
  const [password, setPassword] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    setSubmitting(true)
    setError(null)
    try {
      const res = await registerPublicAccount({
        username: username.trim(),
        password,
        ...(displayName.trim() ? { displayName: displayName.trim() } : {}),
      })
      completeAuthenticatedTransition(res)
    } catch (err) {
      setError(err instanceof Error ? err.message : '注册失败，当前实例可能未开放公开注册。')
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
          <h1 className="text-lg font-bold tracking-tight">创建新账号</h1>
          <p className="mt-1 text-xs text-[var(--lumi-text-secondary)]">
            每个账号的数据与阅读进度完全独立隔离
          </p>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3.5">
          <div className="space-y-1">
            <label
              htmlFor="reg-username"
              className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
            >
              用户名
            </label>
            <input
              id="reg-username"
              type="text"
              autoComplete="username"
              required
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              placeholder="字母、数字或下划线"
              data-lumi-focus-ring=""
              className="h-9.5 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
            />
          </div>

          <div className="space-y-1">
            <label
              htmlFor="reg-display"
              className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
            >
              显示昵称（可选）
            </label>
            <input
              id="reg-display"
              type="text"
              value={displayName}
              onChange={(e) => setDisplayName(e.target.value)}
              placeholder="界面显示名称"
              data-lumi-focus-ring=""
              className="h-9.5 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
            />
          </div>

          <div className="space-y-1">
            <label
              htmlFor="reg-password"
              className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
            >
              密码
            </label>
            <input
              id="reg-password"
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
            完成注册
          </Button>
        </form>

        <div className="mt-4 text-center">
          <button
            type="button"
            onClick={() => navigateAppRoute('app')}
            className="text-xs text-[var(--lumi-text-secondary)] hover:text-[var(--lumi-accent-text)] hover:underline"
          >
            已有账号？返回登录
          </button>
        </div>
      </div>
    </main>
  )
}
