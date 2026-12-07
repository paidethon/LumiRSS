/** Clean Folo-inspired Authentication Entrance (`Login` + lazy `/activate` & `/register`). */

import { lazy, Suspense, useEffect, useState } from 'react'
import { KeyRound, Sparkles } from 'lucide-react'
import {
  beginPasskeyLogin,
  finishPasskeyLogin,
  getPublicRegistrationPolicy,
  loginWithPassword,
  verifyTotpLogin,
} from '../api/client'
import {
  navigateAppRoute,
  navigateToPath,
  readAuthRedirectTarget,
  useAppRoute,
} from '../lib/app-route'
import {
  decodeRequestOptions,
  encodeAssertionResponse,
  webauthnSupported,
} from '../lib/webauthn'
import { bumpAuthEpoch, identityFromSession, useAuthStore } from '../store/auth'
import { Button } from './ui/Button'

const ActivateScreen = lazy(() => import('./ActivateScreen'))
const RegisterScreen = lazy(() => import('./RegisterScreen'))

export function completeAuthenticatedTransition(sessionPayload?: unknown): void {
  const auth = useAuthStore.getState()
  const identity = identityFromSession(sessionPayload)
  if (identity) auth.setIdentity(identity)
  auth.setStatus('authenticated')
  auth.requestProbe()
  bumpAuthEpoch()
  const redirect = readAuthRedirectTarget()
  if (redirect) {
    navigateToPath(redirect, true)
  } else {
    navigateAppRoute('app', true)
  }
}

export default function AuthEntrance() {
  const route = useAppRoute()

  if (route === 'activate') {
    return (
      <Suspense fallback={<AuthLoadingShell />}>
        <ActivateScreen />
      </Suspense>
    )
  }

  if (route === 'register') {
    return (
      <Suspense fallback={<AuthLoadingShell />}>
        <RegisterScreen />
      </Suspense>
    )
  }

  return <LoginScreen />
}

function AuthLoadingShell() {
  return (
    <div className="flex min-h-dvh items-center justify-center bg-[var(--lumi-canvas)]">
      <div className="flex size-11 items-center justify-center rounded-2xl bg-[var(--lumi-accent)] text-white">
        <Sparkles className="size-5" />
      </div>
    </div>
  )
}

function LoginScreen() {
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [pendingTotpToken, setPendingTotpToken] = useState<string | null>(null)
  const [totpCode, setTotpCode] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [passkeyBusy, setPasskeyBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [allowPublicReg, setAllowPublicReg] = useState(false)

  useEffect(() => {
    let cancelled = false
    getPublicRegistrationPolicy()
      .then((res) => {
        if (!cancelled) setAllowPublicReg(Boolean(res.allowPublicRegistration))
      })
      .catch(() => {
        /* public registration stays hidden on probe failure */
      })
    return () => {
      cancelled = true
    }
  }, [])

  const handlePasswordSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    setSubmitting(true)
    setError(null)
    try {
      const res = await loginWithPassword(username.trim(), password)
      if ('totpRequired' in res && res.totpRequired) {
        setPendingTotpToken(res.pendingToken)
        return
      }
      completeAuthenticatedTransition(res)
    } catch (err) {
      setError(err instanceof Error ? err.message : '登录失败，请检查账号或密码。')
    } finally {
      setSubmitting(false)
    }
  }

  const handleTotpSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!pendingTotpToken) return
    setSubmitting(true)
    setError(null)
    try {
      const res = await verifyTotpLogin(pendingTotpToken, totpCode.trim())
      completeAuthenticatedTransition(res)
    } catch (err) {
      setError(err instanceof Error ? err.message : '两步验证码错误。')
    } finally {
      setSubmitting(false)
    }
  }

  const handlePasskeyLogin = async () => {
    setPasskeyBusy(true)
    setError(null)
    try {
      const options = await beginPasskeyLogin(username.trim() || undefined)
      const decoded = decodeRequestOptions(
        (options.publicKey as Record<string, unknown>) ?? options,
      )
      const assertion = (await navigator.credentials.get({
        publicKey: decoded,
      })) as PublicKeyCredential | null
      if (!assertion) return
      const res = await finishPasskeyLogin({
        credential: encodeAssertionResponse(assertion),
      })
      completeAuthenticatedTransition(res)
    } catch (err) {
      setError(err instanceof Error ? err.message : '通行密钥验证未完成。')
    } finally {
      setPasskeyBusy(false)
    }
  }

  return (
    <main className="flex min-h-dvh items-center justify-center bg-[var(--lumi-canvas)] p-4 text-[var(--lumi-text-primary)]">
      <div className="w-full max-w-sm rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface-elevated)] p-6 shadow-[var(--lumi-shadow-dialog)]">
        <div className="mb-6 flex flex-col items-center text-center">
          <div className="mb-3 flex size-11 items-center justify-center rounded-2xl bg-[var(--lumi-accent)] text-white shadow-sm">
            <Sparkles className="size-5" />
          </div>
          <h1 className="text-lg font-bold tracking-tight">登录 LumiRSS</h1>
          <p className="mt-1 text-xs text-[var(--lumi-text-secondary)]">
            纯净专注的个人信息源阅读空间
          </p>
        </div>

        {pendingTotpToken ? (
          <form onSubmit={(e) => void handleTotpSubmit(e)} className="space-y-4">
            <div className="space-y-1.5">
              <label
                htmlFor="login-totp"
                className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
              >
                两步验证码 / 恢复码
              </label>
              <input
                id="login-totp"
                type="text"
                inputMode="numeric"
                autoComplete="one-time-code"
                required
                value={totpCode}
                onChange={(e) => setTotpCode(e.target.value)}
                placeholder="输入 6 位动态验证码"
                data-lumi-focus-ring=""
                className="h-10 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
              />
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
              完成验证
            </Button>
            <Button
              variant="ghost"
              size="sm"
              className="w-full"
              onClick={() => {
                setPendingTotpToken(null)
                setTotpCode('')
                setError(null)
              }}
            >
              返回密码登录
            </Button>
          </form>
        ) : (
          <form onSubmit={(e) => void handlePasswordSubmit(e)} className="space-y-4">
            <div className="space-y-1.5">
              <label
                htmlFor="login-username"
                className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
              >
                用户名
              </label>
              <input
                id="login-username"
                type="text"
                autoComplete="username"
                required
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                placeholder="输入用户名"
                data-lumi-focus-ring=""
                className="h-10 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
              />
            </div>

            <div className="space-y-1.5">
              <label
                htmlFor="login-password"
                className="block text-xs font-medium text-[var(--lumi-text-secondary)]"
              >
                密码
              </label>
              <input
                id="login-password"
                type="password"
                autoComplete="current-password"
                required
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="输入登录密码"
                data-lumi-focus-ring=""
                className="h-10 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-sm"
              />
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
              登录
            </Button>

            {webauthnSupported() && (
              <Button
                type="button"
                variant="secondary"
                loading={passkeyBusy}
                className="w-full"
                onClick={() => void handlePasskeyLogin()}
              >
                <KeyRound className="size-4" />
                使用通行密钥登录
              </Button>
            )}
          </form>
        )}

        <div className="mt-5 flex items-center justify-center gap-4 border-t border-[var(--lumi-separator)] pt-4 text-xs text-[var(--lumi-text-secondary)]">
          <button
            type="button"
            onClick={() => navigateAppRoute('activate')}
            className="hover:text-[var(--lumi-accent-text)] hover:underline"
          >
            使用邀请码激活
          </button>
          {allowPublicReg && (
            <button
              type="button"
              onClick={() => navigateAppRoute('register')}
              className="font-medium text-[var(--lumi-accent-text)] hover:underline"
            >
              注册新账号
            </button>
          )}
        </div>
      </div>
    </main>
  )
}
