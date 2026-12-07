/** Folo 3-Pane Shell, Timeline Navigation & Non-Mutating Open Invariant Tests. */

import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import App from '../App'
import { useAppSettings } from '../store/app-settings'
import { useAuthStore } from '../store/auth'
import { useReaderUi } from '../store/reader-ui'

function stubDesktopViewport() {
  Object.defineProperty(window, 'matchMedia', {
    writable: true,
    value: vi.fn().mockImplementation((query: string) => ({
      matches: query.includes('min-width: 64rem'),
      media: query,
      onchange: null,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  })
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(status === 204 ? null : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

describe('Folo 3-Pane Shell & Timeline Invariants', () => {
  const fetchCalls: Array<{ url: string; method: string; body?: string }> = []

  beforeEach(() => {
    stubDesktopViewport()
    fetchCalls.length = 0
    useReaderUi.getState().resetNavigation()
    useAppSettings.getState().resetSettings()
    useAuthStore.setState({
      status: 'authenticated',
      mode: 'session',
      identity: { userId: 'u1', username: 'zephyr', role: 'owner' },
    })

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString()
        const method = init?.method ?? 'GET'
        const body = typeof init?.body === 'string' ? init.body : undefined
        fetchCalls.push({ url, method, body })

        if (url === '/api/v1/feeds') {
          return jsonResponse([
            {
              title: 'Lumi Tech Blog',
              feedUrl: 'https://tech.example.com/rss.xml',
              category: { id: 'cat-tech', label: '技术博客' },
            },
          ])
        }
        if (url === '/api/v1/subscriptions') {
          return jsonResponse([
            {
              subscriptionRef: 'sub-1',
              title: 'Lumi Tech Blog',
              feedUrl: 'https://tech.example.com/rss.xml',
              category: { id: 'cat-tech', label: '技术博客' },
            },
          ])
        }
        if (url === '/api/v1/categories') {
          return jsonResponse([{ id: 'cat-tech', label: '技术博客' }])
        }
        if (url === '/api/v1/read-later/refs') {
          return jsonResponse({ refs: [] })
        }
        if (url.startsWith('/api/v1/entries?')) {
          return jsonResponse({
            items: [
              {
                entryRef: 'e1.item-alpha',
                title: '深入探索 Folo 三栏信息架构',
                feedTitle: 'Lumi Tech Blog',
                feedUrl: 'https://tech.example.com/rss.xml',
                url: 'https://tech.example.com/alpha',
                author: 'Lin',
                publishedAt: '2026-05-01T10:00:00Z',
                snippet: '轻量而高信噪比的阅读器设计哲学。',
                read: false,
                starred: false,
              },
            ],
            nextCursor: null,
          })
        }
        if (url === '/api/v1/entries/e1.item-alpha') {
          return jsonResponse({
            entryRef: 'e1.item-alpha',
            title: '深入探索 Folo 三栏信息架构',
            feedTitle: 'Lumi Tech Blog',
            feedUrl: 'https://tech.example.com/rss.xml',
            url: 'https://tech.example.com/alpha',
            author: 'Lin',
            publishedAt: '2026-05-01T10:00:00Z',
            read: false,
            starred: false,
            contentText: '正文第一段。',
            contentHtml: '<p>这是干净的正文第一段。</p>',
            enclosure: [],
          })
        }
        if (url === '/api/v1/entries/e1.item-alpha/summary') {
          return jsonResponse({ status: 'not_generated', cached: false })
        }
        if (url === '/api/v1/settings/ai') {
          return jsonResponse({
            provider: 'openai_compatible',
            baseUrl: '',
            model: '',
            summaryLanguage: 'zh-CN',
            translationLanguage: 'zh-CN',
            translationEngine: 'ai',
            configured: false,
            envKeyConfigured: false,
            defaultKeyConfigured: false,
            purposes: {},
            purposeStatus: {},
          })
        }
        if (url === '/api/v1/entries/e1.item-alpha/state' && method === 'PATCH') {
          return jsonResponse(null, 204)
        }
        if (url === '/api/v1/entries/mark-read' && method === 'POST') {
          return jsonResponse({ updated: 1 })
        }
        return jsonResponse({})
      }),
    )
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('renders 3-pane Folo desktop shell and opens entry without auto-marking read', async () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    render(
      <QueryClientProvider client={queryClient}>
        <App />
      </QueryClientProvider>,
    )

    expect(screen.getByRole('complementary', { name: '主导航' })).toBeInTheDocument()
    expect(screen.getByRole('region', { name: '文章列表' })).toBeInTheDocument()
    expect(screen.getByRole('main', { name: '阅读器' })).toBeInTheDocument()

    // Wait for timeline entry row to render
    const entryBtn = await screen.findByRole('button', {
      name: /深入探索 Folo 三栏信息架构/,
    })
    fireEvent.click(entryBtn)

    // Reader displays sanitized body
    const readerMain = screen.getByRole('main', { name: '阅读器' })
    expect(await within(readerMain).findByText('这是干净的正文第一段。')).toBeInTheDocument()

    // Architectural invariant: opening an entry NEVER sends PATCH /state
    const stateMutations = fetchCalls.filter((c) => c.url.endsWith('/state'))
    expect(stateMutations).toHaveLength(0)

    // Explicit set-semantics star & read actions
    const starBtn = within(readerMain).getByRole('button', { name: '收藏' })
    fireEvent.click(starBtn)
    await waitFor(() => {
      expect(
        fetchCalls.some(
          (c) =>
            c.url === '/api/v1/entries/e1.item-alpha/state' &&
            c.method === 'PATCH' &&
            c.body === JSON.stringify({ starred: true }),
        ),
      ).toBe(true)
    })

    // Batch mark-all-read in Timeline header
    const timeline = screen.getByRole('region', { name: '文章列表' })
    fireEvent.click(within(timeline).getByRole('button', { name: '全部标为已读' }))
    await waitFor(() => {
      expect(
        fetchCalls.some(
          (c) =>
            c.url === '/api/v1/entries/mark-read' &&
            c.method === 'POST' &&
            c.body?.includes('e1.item-alpha'),
        ),
      ).toBe(true)
    })
  })
})
