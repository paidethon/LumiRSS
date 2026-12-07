/** Add Source Modal, Global Command Search & Two-Column Settings Center Tests. */

import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AddSourceDialog from '../components/AddSourceDialog'
import SearchDialog from '../components/SearchDialog'
import SettingsModal from '../components/SettingsModal'
import { useAppSettings } from '../store/app-settings'
import { useReaderUi } from '../store/reader-ui'

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(status === 204 ? null : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

describe('AddSourceDialog, SearchDialog & SettingsModal', () => {
  beforeEach(() => {
    useReaderUi.getState().resetNavigation()
    useAppSettings.getState().resetSettings()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('previews and subscribes to an RSS feed in AddSourceDialog', async () => {
    let subscribedUrl = ''
    const onClose = vi.fn()

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString()
        const method = init?.method ?? 'GET'
        if (url === '/api/v1/categories') return jsonResponse([])
        if (url === '/api/v1/rsshub/routes') {
          return jsonResponse({ configured: true, routes: [] })
        }
        if (url === '/api/v1/feed-preview' && method === 'POST') {
          return jsonResponse({
            title: 'Rust Official Blog',
            feedUrl: 'https://blog.rust-lang.org/feed.xml',
            description: 'Empowering everyone to build reliable software.',
            format: 'atom',
            alreadySubscribed: false,
          })
        }
        if (url === '/api/v1/subscriptions' && method === 'POST') {
          const parsed = JSON.parse(String(init?.body)) as { feedUrl: string }
          subscribedUrl = parsed.feedUrl
          return jsonResponse({
            subscriptionRef: 'sub-rust',
            title: 'Rust Official Blog',
            feedUrl: parsed.feedUrl,
            category: null,
          })
        }
        return jsonResponse({})
      }),
    )

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    render(
      <QueryClientProvider client={qc}>
        <AddSourceDialog open onClose={onClose} />
      </QueryClientProvider>,
    )

    const input = screen.getByLabelText('RSS / Atom 地址')
    fireEvent.change(input, {
      target: { value: 'https://blog.rust-lang.org/feed.xml' },
    })
    fireEvent.click(screen.getByRole('button', { name: '获取预览' }))

    expect(await screen.findByText('Rust Official Blog')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '订阅' }))

    await waitFor(() => {
      expect(subscribedUrl).toBe('https://blog.rust-lang.org/feed.xml')
      expect(onClose).toHaveBeenCalledTimes(1)
    })
  })

  it('renders unified RSS and Library hits in SearchDialog', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === 'string' ? input : input.toString()
        if (url === '/api/v1/search/status') {
          return jsonResponse({ entryCount: 42, partial: false })
        }
        if (url.startsWith('/api/v1/search?')) {
          return jsonResponse({
            items: [
              {
                entryRef: 'e1.hit-1',
                title: 'SQLite FTS5 Trigram 索引加速指南',
                feedTitle: 'DB Weekly',
                feedUrl: 'https://db.example.com/rss',
                publishedAt: '2026-05-02T10:00:00Z',
                read: false,
                starred: true,
                snippet: '毫秒级中文全文检索。',
                matchedFields: ['title'],
              },
            ],
            nextCursor: null,
            hasMore: false,
            elapsedMs: 3,
            index: { entryCount: 42, partial: false },
            library: [
              {
                ref: 'library:bm-123',
                kind: 'bookmark',
                title: 'SQLite Official FTS5 Reference',
                snippet: 'Trigram tokenizer documentation',
                updatedAt: '2026-05-02T10:00:00Z',
              },
            ],
          })
        }
        return jsonResponse({})
      }),
    )

    const onClose = vi.fn()
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    render(
      <QueryClientProvider client={qc}>
        <SearchDialog open onClose={onClose} />
      </QueryClientProvider>,
    )

    fireEvent.change(screen.getByLabelText('全局搜索关键词'), {
      target: { value: 'SQLite' },
    })

    expect(
      await screen.findByText((_, el) => el?.textContent === 'SQLite FTS5 Trigram 索引加速指南'),
    ).toBeInTheDocument()
    expect(
      await screen.findByText((_, el) => el?.textContent === 'SQLite Official FTS5 Reference'),
    ).toBeInTheDocument()
  })

  it('applies theme mode & saves AI configuration in SettingsModal', async () => {
    let savedAiModel = ''

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString()
        const method = init?.method ?? 'GET'
        if (url === '/api/v1/settings/ai' && method === 'GET') {
          return jsonResponse({
            provider: 'openai_compatible',
            baseUrl: 'https://api.openai.com/v1',
            model: 'gpt-4o-mini',
            summaryLanguage: 'zh-CN',
            translationLanguage: 'zh-CN',
            translationEngine: 'ai',
            configured: true,
            envKeyConfigured: false,
            defaultKeyConfigured: true,
            purposes: {},
            purposeStatus: {},
          })
        }
        if (url === '/api/v1/settings/ai' && method === 'PUT') {
          const parsed = JSON.parse(String(init?.body)) as { model: string }
          savedAiModel = parsed.model
          return jsonResponse({
            provider: 'openai_compatible',
            baseUrl: 'https://api.openai.com/v1',
            model: parsed.model,
            summaryLanguage: 'zh-CN',
            translationLanguage: 'zh-CN',
            translationEngine: 'ai',
            configured: true,
            envKeyConfigured: false,
            defaultKeyConfigured: true,
            purposes: {},
            purposeStatus: {},
          })
        }
        if (url === '/api/v1/settings/ai/profiles') {
          return jsonResponse([])
        }
        return jsonResponse({})
      }),
    )

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    render(
      <QueryClientProvider client={qc}>
        <SettingsModal open onClose={vi.fn()} />
      </QueryClientProvider>,
    )

    // Switch theme to dark in Appearance section
    const themeSelect = screen.getByLabelText('主题模式')
    fireEvent.change(themeSelect, { target: { value: 'dark' } })
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark')
    expect(useAppSettings.getState().settings.accentColor).toBe('#ff5c00')

    // Switch to AI category and save model
    fireEvent.click(screen.getByRole('button', { name: 'AI' }))
    const modelInput = await screen.findByLabelText('默认 Model')
    fireEvent.change(modelInput, { target: { value: 'deepseek-chat' } })
    fireEvent.click(screen.getByRole('button', { name: '保存' }))

    expect(await screen.findByText('已保存')).toBeInTheDocument()
    expect(savedAiModel).toBe('deepseek-chat')
  })
})
