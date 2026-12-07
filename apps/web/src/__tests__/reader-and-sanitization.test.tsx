/** Reader XSS Sanitization Boundary, Bilingual textContent Overlay & On-Demand AI Summary Tests. */

import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ReaderPane } from '../components/ReaderPane'
import { renderArticleSync } from '../lib/article-pipeline'
import { annotateBlocks, applyOverlay } from '../lib/translation-blocks'
import { useReaderUi } from '../store/reader-ui'

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(status === 204 ? null : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  })
}

describe('Article HTML Pipeline & Translation Security Boundary', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('strips scripts, event handlers, javascript: URLs, and inline styles via DOMPurify', () => {
    const hostileHtml = `
      <h2 id="evil">Section One</h2>
      <p style="color:red" bgcolor="#000" onclick="alert(1)">Clean paragraph</p>
      <script>window.__xss = true</script>
      <a href="javascript:alert(2)">Bad Link</a>
      <a href="https://folo.is/docs">Safe Link</a>
      <img src="https://cdn.example.com/pic.png" onerror="alert(3)">
      <img src="javascript:alert(4)">
    `
    const { html, toc } = renderArticleSync(hostileHtml)

    expect(html).not.toContain('<script')
    expect(html).not.toContain('onclick')
    expect(html).not.toContain('onerror')
    expect(html).not.toContain('javascript:')
    expect(html).not.toContain('style=')
    expect(html).not.toContain('bgcolor')
    expect(html).toContain('rel="noopener noreferrer"')
    expect(html).toContain('target="_blank"')
    expect(html).toContain('loading="lazy"')
    expect(toc).toEqual([{ id: 'toc-0', text: 'Section One', level: 2 }])
  })

  it('injects bilingual translations strictly via textContent (never parses HTML)', () => {
    const root = document.createElement('div')
    root.innerHTML = '<p>Original paragraph.</p>'

    const blocks = annotateBlocks(root)
    expect(blocks).toEqual([{ index: 0, text: 'Original paragraph.' }])

    const hostileModelOutput = '<img src=x onerror=alert("xss")>译文内容'
    applyOverlay(root, {
      mode: 'bilingual',
      texts: new Map([[0, hostileModelOutput]]),
    })

    expect(root.querySelectorAll('img')).toHaveLength(0)
    const injected = root.querySelector('.lb-translation')
    expect(injected?.textContent).toBe(hostileModelOutput)
  })

  it('triggers AI summary only when user explicitly clicks AI 摘要', async () => {
    let postSummaryCount = 0
    useReaderUi.setState({ selectedEntryRef: 'e1.summary-test' })

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString()
        const method = init?.method ?? 'GET'

        if (url === '/api/v1/entries/e1.summary-test') {
          return jsonResponse({
            entryRef: 'e1.summary-test',
            title: 'AI Summary Test Entry',
            feedTitle: 'Feed A',
            read: false,
            starred: false,
            contentText: 'Article body text.',
            contentHtml: '<p>Article body text.</p>',
            enclosure: [],
          })
        }
        if (url === '/api/v1/entries/e1.summary-test/summary' && method === 'GET') {
          return jsonResponse({ status: 'not_generated', cached: false })
        }
        if (url === '/api/v1/entries/e1.summary-test/summary' && method === 'POST') {
          postSummaryCount += 1
          return jsonResponse({
            status: 'success',
            summary: '这是一段精炼的 AI 导读摘要。',
            cached: false,
          })
        }
        if (url === '/api/v1/read-later/refs') {
          return jsonResponse({ refs: [] })
        }
        return jsonResponse({})
      }),
    )

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    render(
      <QueryClientProvider client={queryClient}>
        <ReaderPane isMobile={false} />
      </QueryClientProvider>,
    )

    expect(await screen.findByText('Article body text.')).toBeInTheDocument()
    expect(postSummaryCount).toBe(0)

    fireEvent.click(screen.getByRole('button', { name: /AI 摘要/ }))
    expect(await screen.findByText('这是一段精炼的 AI 导读摘要。')).toBeInTheDocument()
    await waitFor(() => expect(postSummaryCount).toBe(1))
  })
})
