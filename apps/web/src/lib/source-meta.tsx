/** Source metadata & Folo-style monogram badge (zero third-party network leak). */

import { memo } from 'react'
import { cx } from '../components/ui/cx'
import { useReaderUi } from '../store/reader-ui'

export function resolveSourceName(name: string | null | undefined): string {
  const trimmed = name?.trim()
  return trimmed ? trimmed : '来源未知'
}

function sourceGlyphChar(name: string): string {
  const trimmed = name.trim()
  if (!trimmed) return '·'
  const first = [...trimmed][0] ?? '·'
  return /[a-z]/.test(first) ? first.toUpperCase() : first
}

const MONOGRAM_TONES = [
  'bg-orange-500/14 text-orange-600 dark:text-orange-400',
  'bg-blue-500/14 text-blue-600 dark:text-blue-400',
  'bg-emerald-500/14 text-emerald-600 dark:text-emerald-400',
  'bg-violet-500/14 text-violet-600 dark:text-violet-400',
  'bg-rose-500/14 text-rose-600 dark:text-rose-400',
  'bg-cyan-500/14 text-cyan-600 dark:text-cyan-400',
  'bg-amber-500/14 text-amber-700 dark:text-amber-400',
] as const

function hashTone(name: string): string {
  let h = 0
  for (let i = 0; i < name.length; i += 1) {
    h = (h * 31 + name.charCodeAt(i)) | 0
  }
  return MONOGRAM_TONES[Math.abs(h) % MONOGRAM_TONES.length]
}

export const SourceGlyph = memo(function SourceGlyph({
  name,
  size = 'sm',
}: {
  name: string
  size?: 'sm' | 'md'
}) {
  const resolved = resolveSourceName(name)
  return (
    <span
      aria-hidden="true"
      data-source-glyph=""
      className={cx(
        'inline-flex shrink-0 select-none items-center justify-center font-semibold leading-tight',
        size === 'md'
          ? 'size-5 rounded-[6px] text-[11px]'
          : 'size-4 rounded-[5px] text-[9.5px]',
        hashTone(resolved),
      )}
    >
      {sourceGlyphChar(resolved)}
    </span>
  )
})

export function useGoToFeed() {
  const selectScope = useReaderUi((s) => s.selectScope)
  const selectSection = useReaderUi((s) => s.selectSection)
  return (feedUrl: string | null | undefined) => {
    if (!feedUrl) return
    selectSection('home')
    selectScope({ kind: 'rss-feed', feedUrl })
  }
}

export function SourceLabel({
  feedTitle,
  feedUrl,
  className,
  interactiveClassName,
}: {
  feedTitle: string | null | undefined
  feedUrl?: string | null
  className?: string
  interactiveClassName?: string
}) {
  const name = resolveSourceName(feedTitle)
  const goToFeed = useGoToFeed()
  const clickable = Boolean(feedUrl)
  if (!clickable) {
    return <span className={cx('truncate', className)}>{name}</span>
  }
  return (
    <button
      type="button"
      onClick={(event) => {
        event.stopPropagation()
        goToFeed(feedUrl)
      }}
      title={`查看「${name}」的文章`}
      className={cx(
        'truncate rounded-[var(--lumi-radius-xs)] underline-offset-2 hover:text-[var(--lumi-text-primary)] hover:underline focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--lumi-focus-ring)]',
        className,
        interactiveClassName,
      )}
    >
      {name}
    </button>
  )
}
