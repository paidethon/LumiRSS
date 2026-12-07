import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import './styles/fonts.css'
import App from './App.tsx'
import AuthEntrance from './components/AuthEntrance.tsx'
import { ApiError } from './api/client'
import { useAuthGate } from './lib/auth-gate.ts'
import { initAppSettings, useAppSettings, watchSystemTheme } from './store/app-settings.ts'
import { useReaderUi } from './store/reader-ui.ts'
import { initSettingsSync } from './store/settings-sync.ts'

initAppSettings()
watchSystemTheme()
initSettingsSync()

if (useAppSettings.getState().settings.unreadOnly) {
  useReaderUi.setState({ view: 'unread' })
}

if (import.meta.env.PROD && 'serviceWorker' in navigator) {
  window.addEventListener('load', () => {
    navigator.serviceWorker.register('/sw.js').catch(() => {
      /* ignore SW registration failure in private browsing */
    })
  })
}

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      refetchOnWindowFocus: false,
      staleTime: 30_000,
      retry: (failureCount, error) => {
        if (error instanceof ApiError && error.status >= 400 && error.status < 500) {
          return false
        }
        return failureCount < 2
      },
    },
  },
})

function AuthGate({ children }: { children: React.ReactNode }) {
  const status = useAuthGate(queryClient)

  if (status === 'checking') {
    return (
      <div className="flex min-h-dvh items-center justify-center bg-[var(--lumi-canvas)]">
        <img src="/icons/lumirss-icon.svg" alt="LumiRSS" className="size-12" decoding="async" />
      </div>
    )
  }
  if (status === 'unauthenticated') {
    return <AuthEntrance />
  }
  return children
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <AuthGate>
        <App />
      </AuthGate>
    </QueryClientProvider>
  </StrictMode>,
)
