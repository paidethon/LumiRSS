/** Single-pass Article HTML Presentation Pipeline.
 *
 * Security & Performance Contract:
 * 1. Parse untrusted HTML ONCE into an inert `DOMParser` document.
 * 2. Run controlled transforms on the inert DOM:
 *    - External anchor hardening (`http`/`https` only, `target="_blank"`, `rel="noopener noreferrer"`).
 *    - Image lazy-loading (`loading="lazy"`, `decoding="async"`, `data-lumi-lightbox-ready`).
 *    - Heading IDs (`toc-0`, `toc-1`, ...) for clean in-article outline navigation.
 *    - Optional OpenCC Chinese conversion (lazy-loaded only when enabled).
 *    - Optional Shiki syntax highlighting (lazy-loaded only when `<pre><code>` exists).
 * 3. Pass the final serialized HTML through `sanitizeArticleHtml()` (`DOMPurify.sanitize`)
 *    as the non-negotiable final render boundary.
 */

import { containsCodeBlock, highlightCodeBlocks } from './code-highlight'
import { safeExternalHttpUrl } from './safe-external-http-url'
import { sanitizeArticleHtml } from './sanitize-article-html'

export type ChineseConversionMode = 'off' | 's2t' | 't2s' | 'tw' | 'hk'

export interface ArticleTocItem {
  id: string
  text: string
  level: 2 | 3 | 4
}

export interface PipelineOptions {
  chineseConversion: ChineseConversionMode
  codeHighlight: 'auto' | 'off'
  codeTheme: string
  resolvedTheme: 'light' | 'dark'
}

export interface PipelineOutput {
  html: string
  toc: ArticleTocItem[]
}

const converterCache = new Map<ChineseConversionMode, Promise<(text: string) => string>>()

async function getChineseConverter(
  mode: Exclude<ChineseConversionMode, 'off'>,
): Promise<(text: string) => string> {
  const cached = converterCache.get(mode)
  if (cached) return cached
  const promise = import('opencc-js').then((OpenCC) => {
    switch (mode) {
      case 's2t':
        return OpenCC.Converter({ from: 'cn', to: 't' })
      case 't2s':
        return OpenCC.Converter({ from: 't', to: 'cn' })
      case 'tw':
        return OpenCC.Converter({ from: 'cn', to: 'twp' })
      case 'hk':
        return OpenCC.Converter({ from: 'cn', to: 'hk' })
    }
  })
  converterCache.set(mode, promise)
  return promise
}

function convertDomText(root: HTMLElement, convert: (s: string) => string): void {
  const doc = root.ownerDocument
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT)
  const nodes: Text[] = []
  let cur = walker.nextNode()
  while (cur !== null) {
    const parent = cur.parentElement
    if (parent && !parent.closest('pre, code, script, style')) {
      nodes.push(cur as Text)
    }
    cur = walker.nextNode()
  }
  for (const textNode of nodes) {
    const raw = textNode.nodeValue
    if (raw && raw.trim() !== '') {
      textNode.nodeValue = convert(raw)
    }
  }
}

function decorateLinksImagesAndHeadings(body: HTMLElement): ArticleTocItem[] {
  for (const anchor of body.querySelectorAll('a')) {
    const rawHref = anchor.getAttribute('href')
    if (rawHref && rawHref.startsWith('#')) {
      continue
    }
    const safe = safeExternalHttpUrl(rawHref)
    if (safe === null) {
      anchor.removeAttribute('href')
      continue
    }
    anchor.setAttribute('href', safe)
    anchor.setAttribute('target', '_blank')
    anchor.setAttribute('rel', 'noopener noreferrer')
  }

  for (const img of body.querySelectorAll('img')) {
    const safeSrc = safeExternalHttpUrl(img.getAttribute('src'))
    if (safeSrc === null) {
      img.remove()
      continue
    }
    img.setAttribute('src', safeSrc)
    img.setAttribute('loading', 'lazy')
    img.setAttribute('decoding', 'async')
    img.setAttribute('referrerpolicy', 'no-referrer')
    img.setAttribute('data-lumi-lightbox-ready', '1')
  }

  const toc: ArticleTocItem[] = []
  let idx = 0
  for (const heading of body.querySelectorAll('h2, h3, h4')) {
    const text = (heading.textContent ?? '').replace(/\s+/g, ' ').trim()
    if (!text) continue
    const id = `toc-${idx}`
    idx += 1
    heading.setAttribute('id', id)
    const level = heading.tagName === 'H2' ? 2 : heading.tagName === 'H3' ? 3 : 4
    toc.push({ id, text, level })
  }
  return toc
}

/** Synchronous fast pass (immediate safe render before async Shiki/OpenCC finishes). */
export function renderArticleSync(rawHtml: string): PipelineOutput {
  if (typeof DOMParser === 'undefined') {
    return { html: sanitizeArticleHtml(rawHtml), toc: [] }
  }
  const cleanFirst = sanitizeArticleHtml(rawHtml)
  const doc = new DOMParser().parseFromString(cleanFirst, 'text/html')
  const toc = decorateLinksImagesAndHeadings(doc.body)
  return {
    html: sanitizeArticleHtml(doc.body.innerHTML),
    toc,
  }
}

/** Async enhanced pass when OpenCC or Shiki syntax highlighting is active. */
export async function renderArticleAsync(
  rawHtml: string,
  options: PipelineOptions,
): Promise<PipelineOutput | null> {
  const needsChinese = options.chineseConversion !== 'off'
  const needsCode =
    options.codeHighlight === 'auto' && containsCodeBlock(rawHtml)
  if (!needsChinese && !needsCode) {
    return null
  }
  if (typeof DOMParser === 'undefined') {
    return null
  }
  const cleanFirst = sanitizeArticleHtml(rawHtml)
  const doc = new DOMParser().parseFromString(cleanFirst, 'text/html')

  if (needsChinese && options.chineseConversion !== 'off') {
    try {
      const converter = await getChineseConverter(options.chineseConversion)
      convertDomText(doc.body, converter)
    } catch {
      /* graceful fallback */
    }
  }

  if (needsCode) {
    const shikiTheme =
      options.codeTheme === 'auto'
        ? options.resolvedTheme === 'dark'
          ? 'github-dark'
          : 'github-light'
        : options.codeTheme
    await highlightCodeBlocks(doc.body, shikiTheme)
  }

  const toc = decorateLinksImagesAndHeadings(doc.body)
  return {
    html: sanitizeArticleHtml(doc.body.innerHTML),
    toc,
  }
}

export function plainTextToHtml(text: string): string {
  if (!text.trim()) return ''
  const escaped = text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
  const paragraphs = escaped
    .split(/\n{2,}/)
    .map((p) => p.trim())
    .filter(Boolean)
    .map((p) => `<p>${p.replace(/\n/g, '<br>')}</p>`)
    .join('')
  return sanitizeArticleHtml(paragraphs)
}
