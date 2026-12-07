/** Folo-inspired Two-Column Settings Center (`SettingsModal`).
 *
 * Lazy-loaded from `App.tsx` (verified by `scripts/check-bundle-size.mjs`).
 * Covers the 9 clean core categories:
 * 外观 · 阅读 · 翻译 · 订阅与来源 · AI · RSSHub · 账户 · 数据控制 · 关于
 */

import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  BookOpen,
  Compass,
  Database,
  Info,
  KeyRound,
  Languages,
  Palette,
  Plus,
  Rss,
  ShieldCheck,
  Sparkles,
  Trash2,
  User,
  X,
} from 'lucide-react'
import { renderSVG } from 'uqr'
import { NUMERIC_RANGES } from '../api/generated/settings-meta'
import {
  applyRssHubConfig,
  beginPasskeyRegistration,
  changePassword,
  createAiProfile,
  createBackupJob,
  createFeedFilterRule,
  deleteAiProfile,
  deleteDefaultAiKey,
  deleteFeedFilterRule,
  deletePasskey,
  detectRssHub,
  disableTotp,
  downloadOpmlExport,
  enableTotp,
  executeRestorePackage,
  finishPasskeyRegistration,
  getApiVersion,
  getFreshRssUi,
  getRssHubConfig,
  getTotpStatus,
  getWebDavSettings,
  importOpml,
  listAuthSessions,
  listBackups,
  listFeedFilterRules,
  listPasskeys,
  patchRssHubConfig,
  previewOpmlImport,
  previewRestorePackage,
  putAiProfileSecret,
  putAiPurposes,
  putAiSettings,
  putDefaultAiKey,
  putRssHubSecret,
  putWebDavSettings,
  renameCategory,
  resetPortableSettings,
  revokeAuthSession,
  setupTotp,
  testWebDavConnection,
  toggleFeedFilterRule,
  verifyBackupPackage,
} from '../api/client'
import {
  queryKeys,
  useAiProfilesQuery,
  useAiSettingsQuery,
  useCategoriesQuery,
  useFeedsQuery,
  useOperationsStatusQuery,
} from '../api/queries'
import type { OpmlImportPreview, RestorePreview } from '../api/types'
import { formatTimestamp } from '../lib/date-format'
import { passwordStrength } from '../lib/password-strength'
import { safeExternalHttpUrl } from '../lib/safe-external-http-url'
import {
  decodeCreationOptions,
  encodeRegistrationResponse,
  webauthnSupported,
} from '../lib/webauthn'
import {
  ACCENT_PRESETS,
  useAppSettings,
  type GlassEffect,
  type ListDensity,
  type ReaderBackground,
  type ReaderChineseConversion,
  type ReaderFontFamily,
  type ReaderImageMode,
  type ThemeMode,
  type UiFontSize,
  type UiFontStack,
} from '../store/app-settings'
import { useAuthStore } from '../store/auth'
import { useReaderUi, type SettingsCategory } from '../store/reader-ui'
import { Button } from './ui/Button'
import { cx } from './ui/cx'
import { Dialog } from './ui/Dialog'
import { IconButton } from './ui/IconButton'
import { PasswordStrengthMeter } from './ui/PasswordStrengthMeter'
import { Select } from './ui/Select'
import { Slider } from './ui/Slider'
import { Switch } from './ui/Switch'

const CATEGORIES: Array<{
  id: SettingsCategory
  label: string
  icon: React.ReactNode
}> = [
  { id: 'appearance', label: '外观', icon: <Palette className="size-4" /> },
  { id: 'reader', label: '阅读', icon: <BookOpen className="size-4" /> },
  { id: 'translation', label: '翻译', icon: <Languages className="size-4" /> },
  { id: 'sources', label: '订阅与来源', icon: <Rss className="size-4" /> },
  { id: 'ai', label: 'AI', icon: <Sparkles className="size-4" /> },
  { id: 'rsshub', label: 'RSSHub', icon: <Compass className="size-4" /> },
  { id: 'account', label: '账户', icon: <User className="size-4" /> },
  { id: 'data', label: '数据控制', icon: <Database className="size-4" /> },
  { id: 'about', label: '关于', icon: <Info className="size-4" /> },
]

export default function SettingsModal({
  open,
  onClose,
}: {
  open: boolean
  onClose: () => void
}) {
  const activeCategory = useReaderUi((s) => s.settingsCategory)
  const openSettings = useReaderUi((s) => s.openSettings)

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="设置"
      hideTitle
      fullscreenOnMobile
      panelClassName="max-w-4xl h-[min(680px,86dvh)] p-0 overflow-hidden"
    >
      <div className="flex h-full min-h-0 flex-col md:flex-row">
        {/* Left Category Rail */}
        <nav
          aria-label="设置分类"
          className="flex shrink-0 gap-1 overflow-x-auto border-b border-[var(--lumi-border)] bg-[var(--lumi-sidebar)] p-2.5 md:w-52 md:flex-col md:overflow-y-auto md:border-r md:border-b-0 md:p-3"
        >
          <div className="mb-2 hidden items-center justify-between px-2 md:flex">
            <span className="text-sm font-semibold text-[var(--lumi-text-primary)]">
              偏好设置
            </span>
          </div>
          {CATEGORIES.map((cat) => {
            const active = activeCategory === cat.id
            return (
              <button
                key={cat.id}
                type="button"
                onClick={() => openSettings(cat.id)}
                data-lumi-focus-ring=""
                aria-current={active ? 'page' : undefined}
                className={cx(
                  'flex shrink-0 items-center gap-2.5 rounded-[var(--lumi-radius-md)] px-2.5 py-2 text-left text-[13px] font-medium transition-colors',
                  active
                    ? 'bg-[var(--lumi-accent-soft)] font-semibold text-[var(--lumi-accent-text)]'
                    : 'text-[var(--lumi-text-secondary)] hover:bg-[var(--lumi-surface-hover)] hover:text-[var(--lumi-text-primary)]',
                )}
              >
                <span className={cx(active ? 'text-[var(--lumi-accent)]' : 'opacity-80')}>
                  {cat.icon}
                </span>
                <span>{cat.label}</span>
              </button>
            )
          })}
        </nav>

        {/* Right Detail Panel */}
        <div className="flex min-h-0 flex-1 flex-col bg-[var(--lumi-surface-elevated)]">
          <header className="flex h-12 shrink-0 items-center justify-between border-b border-[var(--lumi-border)] px-5">
            <h2 className="text-sm font-semibold text-[var(--lumi-text-primary)]">
              {CATEGORIES.find((c) => c.id === activeCategory)?.label ?? '设置'}
            </h2>
            <IconButton
              icon={<X className="size-4" />}
              label="关闭设置"
              onClick={onClose}
            />
          </header>

          <div className="min-h-0 flex-1 overflow-y-auto px-6 py-5">
            {activeCategory === 'appearance' && <AppearanceSection />}
            {activeCategory === 'reader' && <ReaderSection />}
            {activeCategory === 'translation' && <TranslationSection />}
            {activeCategory === 'sources' && <SourcesSection />}
            {activeCategory === 'ai' && <AiSection />}
            {activeCategory === 'rsshub' && <RssHubSection />}
            {activeCategory === 'account' && <AccountSection />}
            {activeCategory === 'data' && <DataControlSection />}
            {activeCategory === 'about' && <AboutSection />}
          </div>
        </div>
      </div>
    </Dialog>
  )
}

function SettingRow({
  title,
  description,
  children,
}: {
  title: string
  description?: string
  children: React.ReactNode
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-4 border-b border-[var(--lumi-separator)] py-3.5 last:border-b-0">
      <div className="min-w-44 flex-1">
        <div className="text-sm font-medium text-[var(--lumi-text-primary)]">{title}</div>
        {description && (
          <p className="mt-0.5 text-xs text-[var(--lumi-text-tertiary)]">{description}</p>
        )}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 1. 外观 (Appearance)
// ---------------------------------------------------------------------------
function AppearanceSection() {
  const settings = useAppSettings((s) => s.settings)
  const updateSettings = useAppSettings((s) => s.updateSettings)

  return (
    <div className="space-y-2">
      <SettingRow title="主题模式" description="跟随系统明暗或固定浅色 / 深色界面">
        <Select
          aria-label="主题模式"
          value={settings.themeMode}
          onChange={(e) => updateSettings({ themeMode: e.target.value as ThemeMode })}
          options={[
            { value: 'system', label: '跟随系统' },
            { value: 'light', label: '浅色模式' },
            { value: 'dark', label: '深色模式' },
          ]}
        />
      </SettingRow>

      <SettingRow title="主题强调色" description="Folo 活力橙或其他高对比点缀色">
        <div className="flex items-center gap-2">
          {ACCENT_PRESETS.map((preset) => {
            const active = settings.accentColor.toLowerCase() === preset.hex
            return (
              <button
                key={preset.id}
                type="button"
                aria-label={preset.label}
                title={preset.label}
                onClick={() => updateSettings({ accentColor: preset.hex })}
                data-lumi-focus-ring=""
                className={cx(
                  'size-6.5 rounded-full border transition-transform',
                  active
                    ? 'scale-110 border-white ring-2 ring-[var(--lumi-text-primary)]'
                    : 'border-black/10 hover:scale-105',
                )}
                style={{ backgroundColor: preset.hex }}
              />
            )
          })}
          <input
            type="color"
            aria-label="自定义强调色"
            value={settings.accentColor}
            onChange={(e) => updateSettings({ accentColor: e.target.value })}
            className="size-7 cursor-pointer rounded border-0 bg-transparent p-0"
          />
        </div>
      </SettingRow>

      <SettingRow title="界面字体" description="导航栏、列表与控制面板的全局字体栈">
        <Select
          aria-label="界面字体"
          value={settings.uiFontStack}
          onChange={(e) => updateSettings({ uiFontStack: e.target.value as UiFontStack })}
          options={[
            { value: 'default', label: '系统无衬线' },
            { value: 'serif', label: '人文衬线体' },
            { value: 'mono', label: '等宽字体' },
          ]}
        />
      </SettingRow>

      <SettingRow title="界面字号基准" description="调整整体 UI 文字缩放比例">
        <Select
          aria-label="界面字号基准"
          value={String(settings.uiFontSize)}
          onChange={(e) =>
            updateSettings({ uiFontSize: Number(e.target.value) as UiFontSize })
          }
          options={[
            { value: '14', label: '紧凑 (14px)' },
            { value: '15', label: '柔和 (15px)' },
            { value: '16', label: '标准 (16px)' },
            { value: '17', label: '舒展 (17px)' },
            { value: '18', label: '大字号 (18px)' },
          ]}
        />
      </SettingRow>

      <SettingRow title="毛玻璃顶栏材质" description="列表与阅读器吸顶栏的半透明模糊效果">
        <Select
          aria-label="毛玻璃顶栏材质"
          value={settings.glassEffect}
          onChange={(e) => updateSettings({ glassEffect: e.target.value as GlassEffect })}
          options={[
            { value: 'auto', label: '开启（自动降级）' },
            { value: 'off', label: '关闭（纯色不透明）' },
          ]}
        />
      </SettingRow>

      <SettingRow title="减弱界面动效" description="关闭非必要的过渡动画">
        <Switch
          label="减弱界面动效"
          checked={settings.reduceMotion}
          onCheckedChange={(v) => updateSettings({ reduceMotion: v })}
        />
      </SettingRow>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 2. 阅读 (Reader & Timeline Preferences)
// ---------------------------------------------------------------------------
function ReaderSection() {
  const settings = useAppSettings((s) => s.settings)
  const updateSettings = useAppSettings((s) => s.updateSettings)

  return (
    <div className="space-y-4">
      <div className="space-y-2">
        <h3 className="text-xs font-semibold tracking-wider text-[var(--lumi-text-tertiary)] uppercase">
          正文排版
        </h3>

        <SettingRow title="阅读正文字体">
          <Select
            aria-label="阅读正文字体"
            value={settings.readerFontFamily}
            onChange={(e) =>
              updateSettings({ readerFontFamily: e.target.value as ReaderFontFamily })
            }
            options={[
              { value: 'system', label: '系统默认' },
              { value: 'sans', label: '现代无衬线' },
              { value: 'serif', label: '经典衬线体' },
              { value: 'lxgw-wenkai', label: '霞鹜文楷' },
              { value: 'source-han-serif', label: '思源宋体' },
              { value: 'source-han-sans', label: '思源黑体' },
              { value: 'zhuque-fangsong', label: '朱雀仿宋' },
              { value: 'mono', label: '等宽代码体' },
            ]}
          />
        </SettingRow>

        <div className="grid gap-4 py-2 sm:grid-cols-2">
          <Slider
            label="正文字号"
            steppers
            value={settings.readerFontSize}
            min={NUMERIC_RANGES.readerFontSize.min}
            max={NUMERIC_RANGES.readerFontSize.max}
            step={NUMERIC_RANGES.readerFontSize.step}
            formatValue={(v) => `${v}px`}
            onChange={(v) => updateSettings({ readerFontSize: v })}
          />
          <Slider
            label="正文行高"
            value={settings.readerLineHeight}
            min={NUMERIC_RANGES.readerLineHeight.min}
            max={NUMERIC_RANGES.readerLineHeight.max}
            step={NUMERIC_RANGES.readerLineHeight.step}
            onChange={(v) => updateSettings({ readerLineHeight: v })}
          />
          <Slider
            label="段落间距"
            value={settings.readerParagraphSpacing}
            min={NUMERIC_RANGES.readerParagraphSpacing.min}
            max={NUMERIC_RANGES.readerParagraphSpacing.max}
            step={NUMERIC_RANGES.readerParagraphSpacing.step}
            formatValue={(v) => `${v}em`}
            onChange={(v) => updateSettings({ readerParagraphSpacing: v })}
          />
          <Slider
            label="阅读版心宽度"
            value={settings.readerContentWidth}
            min={NUMERIC_RANGES.readerContentWidth.min}
            max={NUMERIC_RANGES.readerContentWidth.max}
            step={NUMERIC_RANGES.readerContentWidth.step}
            formatValue={(v) => `${v}px`}
            onChange={(v) => updateSettings({ readerContentWidth: v })}
          />
        </div>

        <SettingRow title="阅读纸张底色">
          <Select
            aria-label="阅读纸张底色"
            value={settings.readerBackground}
            onChange={(e) =>
              updateSettings({ readerBackground: e.target.value as ReaderBackground })
            }
            options={[
              { value: 'follow', label: '跟随应用主题' },
              { value: 'paper', label: '纯白纸张' },
              { value: 'warm', label: '暖白信笺' },
              { value: 'sepia', label: '复古羊皮' },
              { value: 'mint', label: '清新护眼' },
            ]}
          />
        </SettingRow>

        <SettingRow title="繁简中文自动转换">
          <Select
            aria-label="繁简中文自动转换"
            value={settings.readerChineseConversion}
            onChange={(e) =>
              updateSettings({
                readerChineseConversion: e.target.value as ReaderChineseConversion,
              })
            }
            options={[
              { value: 'off', label: '保持原文' },
              { value: 't2s', label: '繁体转简体' },
              { value: 's2t', label: '简体转繁体' },
              { value: 'tw', label: '台湾正体习惯' },
              { value: 'hk', label: '香港繁体习惯' },
            ]}
          />
        </SettingRow>

        <SettingRow title="正文图片显示">
          <Select
            aria-label="正文图片显示"
            value={settings.readerImageMode}
            onChange={(e) =>
              updateSettings({ readerImageMode: e.target.value as ReaderImageMode })
            }
            options={[
              { value: 'auto', label: '自适应圆角' },
              { value: 'compact', label: '限制高度（紧凑）' },
              { value: 'hide', label: '隐藏正文图片' },
            ]}
          />
        </SettingRow>

        <SettingRow title="段首缩进两字符">
          <Switch
            label="段首缩进两字符"
            checked={settings.readerTextIndent === '2em'}
            onCheckedChange={(v) =>
              updateSettings({ readerTextIndent: v ? '2em' : 'off' })
            }
          />
        </SettingRow>

        <SettingRow title="显示阅读进度细条">
          <Switch
            label="显示阅读进度细条"
            checked={settings.readerShowReadingProgress}
            onCheckedChange={(v) => updateSettings({ readerShowReadingProgress: v })}
          />
        </SettingRow>

        <SettingRow
          title="读到底部自动标为已读"
          description="默认关闭；打开文章本身永远不会自动标为已读"
        >
          <Switch
            label="读到底部自动标为已读"
            checked={settings.readerAutoMarkRead}
            onCheckedChange={(v) => updateSettings({ readerAutoMarkRead: v })}
          />
        </SettingRow>
      </div>

      <div className="space-y-2 pt-3">
        <h3 className="text-xs font-semibold tracking-wider text-[var(--lumi-text-tertiary)] uppercase">
          文章列表
        </h3>

        <SettingRow title="列表排版密度">
          <Select
            aria-label="列表排版密度"
            value={settings.listDensity}
            onChange={(e) =>
              updateSettings({ listDensity: e.target.value as ListDensity })
            }
            options={[
              { value: 'compact', label: '紧凑' },
              { value: 'default', label: '标准' },
              { value: 'comfortable', label: '舒展' },
            ]}
          />
        </SettingRow>

        <SettingRow title="显示摘要预览">
          <Switch
            label="显示摘要预览"
            checked={settings.listShowSnippet}
            onCheckedChange={(v) => updateSettings({ listShowSnippet: v })}
          />
        </SettingRow>

        <SettingRow title="显示右侧缩略图">
          <Switch
            label="显示右侧缩略图"
            checked={settings.listShowCover}
            onCheckedChange={(v) => updateSettings({ listShowCover: v })}
          />
        </SettingRow>

        <SettingRow title="淡化已读文章">
          <Switch
            label="淡化已读文章"
            checked={settings.dimRead}
            onCheckedChange={(v) => updateSettings({ dimRead: v })}
          />
        </SettingRow>

        <SettingRow title="按日期分组显示">
          <Switch
            label="按日期分组显示"
            checked={settings.groupByDate}
            onCheckedChange={(v) => updateSettings({ groupByDate: v })}
          />
        </SettingRow>

        <SettingRow title="启动时默认进入「未读」">
          <Switch
            label="启动时默认进入「未读」"
            checked={settings.unreadOnly}
            onCheckedChange={(v) => updateSettings({ unreadOnly: v })}
          />
        </SettingRow>
      </div>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 3. 翻译 (Translation)
// ---------------------------------------------------------------------------
function TranslationSection() {
  const queryClient = useQueryClient()
  const aiQuery = useAiSettingsQuery()
  const [saving, setSaving] = useState(false)

  const engine = aiQuery.data?.translationEngine ?? 'ai'
  const targetLang = aiQuery.data?.translationLanguage ?? 'zh-CN'

  const handlePatch = async (patch: {
    translationEngine?: 'ai' | 'browser'
    translationLanguage?: 'zh-CN' | 'en'
  }) => {
    setSaving(true)
    try {
      const updated = await putAiSettings(patch)
      queryClient.setQueryData(queryKeys.aiSettings, updated)
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="space-y-2">
      <SettingRow
        title="翻译方式"
        description="选择使用服务端 AI 大模型逐段翻译，或使用 Chrome 内置本机翻译引擎"
      >
        <Select
          aria-label="翻译方式"
          disabled={saving}
          value={engine}
          onChange={(e) =>
            void handlePatch({
              translationEngine: e.target.value as 'ai' | 'browser',
            })
          }
          options={[
            { value: 'ai', label: 'AI 模型翻译（服务端缓存）' },
            { value: 'browser', label: '浏览器本机翻译 (Translator API)' },
          ]}
        />
      </SettingRow>

      <SettingRow title="目标译文语言" description="双语对照与全文翻译的输出语言">
        <Select
          aria-label="目标译文语言"
          disabled={saving}
          value={targetLang}
          onChange={(e) =>
            void handlePatch({
              translationLanguage: e.target.value as 'zh-CN' | 'en',
            })
          }
          options={[
            { value: 'zh-CN', label: '简体中文 (zh-CN)' },
            { value: 'en', label: 'English (en)' },
          ]}
        />
      </SettingRow>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 4. 订阅与来源 (Sources, OPML & Feed Filter Rules)
// ---------------------------------------------------------------------------
function SourcesSection() {
  const queryClient = useQueryClient()
  const categoriesQuery = useCategoriesQuery()
  const feedsQuery = useFeedsQuery()

  const rulesQuery = useQuery({
    queryKey: ['feed-filter-rules'],
    queryFn: () => listFeedFilterRules(),
  })
  const freshrssUiQuery = useQuery({
    queryKey: ['freshrss-ui'],
    queryFn: () => getFreshRssUi(),
  })

  const [renamingId, setRenamingId] = useState<string | null>(null)
  const [renameText, setRenameText] = useState('')
  const [opmlContent, setOpmlContent] = useState<string | null>(null)
  const [opmlPreview, setOpmlPreview] = useState<OpmlImportPreview | null>(null)
  const [opmlNotice, setOpmlNotice] = useState<string | null>(null)
  const [opmlBusy, setOpmlBusy] = useState(false)

  // New Filter Rule Form
  const [ruleFeedUrl, setRuleFeedUrl] = useState('*')
  const [ruleField, setRuleField] = useState('title')
  const [ruleValue, setRuleValue] = useState('')

  const handleExportOpml = async () => {
    const xml = await downloadOpmlExport()
    const blob = new Blob([xml], { type: 'application/xml;charset=utf-8' })
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    a.download = `lumirss-subscriptions-${new Date().toISOString().slice(0, 10)}.opml`
    a.click()
    URL.revokeObjectURL(url)
  }

  const handleOpmlFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    if (!file) return
    setOpmlBusy(true)
    setOpmlNotice(null)
    try {
      const text = await file.text()
      setOpmlContent(text)
      setOpmlPreview(await previewOpmlImport(text))
    } catch (err) {
      setOpmlNotice(err instanceof Error ? err.message : 'OPML 解析失败')
    } finally {
      setOpmlBusy(false)
    }
  }

  const handleConfirmOpml = async () => {
    if (!opmlContent) return
    setOpmlBusy(true)
    try {
      const res = await importOpml(opmlContent)
      setOpmlPreview(null)
      setOpmlContent(null)
      setOpmlNotice(`导入完成：新增 ${res.added.length} 个订阅源`)
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: queryKeys.feeds }),
        queryClient.invalidateQueries({ queryKey: queryKeys.subscriptions }),
        queryClient.invalidateQueries({ queryKey: queryKeys.categories }),
      ])
    } catch (err) {
      setOpmlNotice(err instanceof Error ? err.message : 'OPML 导入失败')
    } finally {
      setOpmlBusy(false)
    }
  }

  const handleAddRule = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!ruleValue.trim()) return
    await createFeedFilterRule({
      feedUrl: ruleFeedUrl,
      field: ruleField,
      op: 'contains',
      value: ruleValue.trim(),
      enabled: true,
    })
    setRuleValue('')
    await rulesQuery.refetch()
    await queryClient.invalidateQueries({ queryKey: ['entries'] })
  }

  const safeFreshUrl = safeExternalHttpUrl(freshrssUiQuery.data?.url)

  return (
    <div className="space-y-6">
      {/* OPML Import / Export */}
      <section className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h3 className="text-sm font-semibold">OPML 导入与导出</h3>
            <p className="text-xs text-[var(--lumi-text-tertiary)]">
              与其他阅读器无损迁移订阅列表与分类目录
            </p>
          </div>
          <Button variant="secondary" size="sm" onClick={() => void handleExportOpml()}>
            导出 OPML
          </Button>
        </div>

        <div className="pt-1">
          <input
            type="file"
            aria-label="选择 OPML 文件"
            accept=".opml,.xml,text/xml,application/xml"
            onChange={(e) => void handleOpmlFile(e)}
            className="block w-full text-xs text-[var(--lumi-text-secondary)] file:mr-3 file:rounded-[var(--lumi-radius-md)] file:border-0 file:bg-[var(--lumi-surface-elevated)] file:px-3 file:py-1.5 file:text-xs file:font-medium"
          />
        </div>

        {opmlPreview && (
          <div className="flex items-center justify-between gap-2 rounded-[var(--lumi-radius-md)] bg-[var(--lumi-surface-elevated)] p-3 text-xs">
            <span>
              解析到 {opmlPreview.totalFeeds} 个订阅源（新增 {opmlPreview.newFeeds} 个）
            </span>
            <Button
              variant="primary"
              size="sm"
              loading={opmlBusy}
              onClick={() => void handleConfirmOpml()}
            >
              确认导入
            </Button>
          </div>
        )}
        {opmlNotice && (
          <p className="text-xs text-[var(--lumi-accent-text)]">{opmlNotice}</p>
        )}
      </section>

      {/* Category Rename */}
      <section className="space-y-2">
        <h3 className="text-sm font-semibold">分类重命名</h3>
        {(categoriesQuery.data ?? []).length === 0 ? (
          <p className="text-xs text-[var(--lumi-text-tertiary)]">暂无自定义分类</p>
        ) : (
          <div className="divide-y divide-[var(--lumi-separator)] rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)]">
            {(categoriesQuery.data ?? []).map((cat) => (
              <div key={cat.id} className="flex items-center justify-between gap-2 px-3.5 py-2.5 text-sm">
                {renamingId === cat.id ? (
                  <div className="flex flex-1 items-center gap-2">
                    <input
                      type="text"
                      value={renameText}
                      onChange={(e) => setRenameText(e.target.value)}
                      className="h-8 flex-1 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
                    />
                    <Button
                      variant="primary"
                      size="sm"
                      onClick={() => {
                        if (!renameText.trim()) return
                        void renameCategory(cat.id, renameText.trim()).then(() => {
                          setRenamingId(null)
                          void queryClient.invalidateQueries({ queryKey: queryKeys.categories })
                          void queryClient.invalidateQueries({ queryKey: queryKeys.subscriptions })
                        })
                      }}
                    >
                      保存
                    </Button>
                    <Button variant="ghost" size="sm" onClick={() => setRenamingId(null)}>
                      取消
                    </Button>
                  </div>
                ) : (
                  <>
                    <span>{cat.label}</span>
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={() => {
                        setRenamingId(cat.id)
                        setRenameText(cat.label)
                      }}
                    >
                      重命名
                    </Button>
                  </>
                )}
              </div>
            ))}
          </div>
        )}
      </section>

      {/* Feed Filter Rules */}
      <section className="space-y-3">
        <div>
          <h3 className="text-sm font-semibold">文章静音过滤规则</h3>
          <p className="text-xs text-[var(--lumi-text-tertiary)]">
            按标题或作者关键词自动隐藏不想看到的噪音条目
          </p>
        </div>

        <form onSubmit={(e) => void handleAddRule(e)} className="flex flex-wrap gap-2">
          <Select
            aria-label="生效订阅源"
            value={ruleFeedUrl}
            onChange={(e) => setRuleFeedUrl(e.target.value)}
            options={[
              { value: '*', label: '全部订阅源' },
              ...(feedsQuery.data ?? []).map((f) => ({
                value: f.feedUrl,
                label: f.title,
              })),
            ]}
          />
          <Select
            aria-label="匹配字段"
            value={ruleField}
            onChange={(e) => setRuleField(e.target.value)}
            options={[
              { value: 'title', label: '标题包含' },
              { value: 'author', label: '作者包含' },
            ]}
          />
          <input
            type="text"
            value={ruleValue}
            onChange={(e) => setRuleValue(e.target.value)}
            placeholder="输入屏蔽关键词…"
            aria-label="屏蔽关键词"
            className="h-9 min-w-44 flex-1 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-3 text-xs"
          />
          <Button type="submit" variant="secondary" size="sm" disabled={!ruleValue.trim()}>
            <Plus className="size-3.5" />
            添加规则
          </Button>
        </form>

        {(rulesQuery.data?.items ?? []).length > 0 && (
          <div className="divide-y divide-[var(--lumi-separator)] rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)]">
            {(rulesQuery.data?.items ?? []).map((rule) => (
              <div key={rule.id} className="flex items-center justify-between gap-2 px-3.5 py-2 text-xs">
                <div className="min-w-0 flex-1">
                  <span className="font-medium text-[var(--lumi-text-primary)]">
                    [{rule.field === 'author' ? '作者' : '标题'}] 包含「{rule.value}」
                  </span>
                  <span className="ml-2 text-[var(--lumi-text-tertiary)]">
                    ({rule.feedUrl === '*' ? '全局' : rule.feedUrl})
                  </span>
                </div>
                <div className="flex items-center gap-2">
                  <Switch
                    label="启用规则"
                    checked={rule.enabled}
                    onCheckedChange={(v) => {
                      void toggleFeedFilterRule(rule.id, v).then(() => rulesQuery.refetch())
                    }}
                  />
                  <IconButton
                    size="sm"
                    icon={<Trash2 className="size-3.5 text-[var(--lumi-danger)]" />}
                    label="删除规则"
                    onClick={() => {
                      void deleteFeedFilterRule(rule.id).then(() => rulesQuery.refetch())
                    }}
                  />
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      {safeFreshUrl && (
        <div className="pt-2 text-xs">
          <a
            href={safeFreshUrl}
            target="_blank"
            rel="noopener noreferrer"
            className="text-[var(--lumi-accent-text)] underline"
          >
            打开底层 FreshRSS 原生管理页面 →
          </a>
        </div>
      )}
    </div>
  )
}

// ---------------------------------------------------------------------------
// 5. AI (On-Demand Summary & Translation Provider Config)
// ---------------------------------------------------------------------------
function AiSection() {
  const queryClient = useQueryClient()
  const aiQuery = useAiSettingsQuery()
  const profilesQuery = useAiProfilesQuery()

  const [baseUrlDraft, setBaseUrlDraft] = useState<string | null>(null)
  const [modelDraft, setModelDraft] = useState<string | null>(null)
  const [summaryLangDraft, setSummaryLangDraft] = useState<'zh-CN' | 'en' | null>(null)
  const [apiKeyInput, setApiKeyInput] = useState('')
  const [saving, setSaving] = useState(false)
  const [savedBanner, setSavedBanner] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const baseUrl = baseUrlDraft ?? aiQuery.data?.baseUrl ?? ''
  const model = modelDraft ?? aiQuery.data?.model ?? ''
  const summaryLanguage = summaryLangDraft ?? aiQuery.data?.summaryLanguage ?? 'zh-CN'

  // Optional Profile Creator
  const [newProfileLabel, setNewProfileLabel] = useState('')
  const [newProfileProvider, setNewProfileProvider] = useState<'openai_compatible' | 'gemini'>('openai_compatible')
  const [newProfileBaseUrl, setNewProfileBaseUrl] = useState('')
  const [newProfileModel, setNewProfileModel] = useState('')
  const [newProfileKey, setNewProfileKey] = useState('')

  const handleSaveDefaultAi = async (e: React.FormEvent) => {
    e.preventDefault()
    setSaving(true)
    setSavedBanner(false)
    setError(null)
    try {
      const updated = await putAiSettings({
        baseUrl: baseUrl.trim(),
        model: model.trim(),
        summaryLanguage,
      })
      if (apiKeyInput.trim()) {
        await putDefaultAiKey(apiKeyInput.trim())
        setApiKeyInput('')
      }
      queryClient.setQueryData(queryKeys.aiSettings, updated)
      await aiQuery.refetch()
      setSavedBanner(true)
      window.setTimeout(() => setSavedBanner(false), 2500)
    } catch (err) {
      setError(err instanceof Error ? err.message : '保存 AI 配置失败')
    } finally {
      setSaving(false)
    }
  }

  const handleCreateProfile = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!newProfileLabel.trim()) return
    const created = await createAiProfile({
      label: newProfileLabel.trim(),
      provider: newProfileProvider,
      baseUrl: newProfileProvider === 'gemini' ? undefined : newProfileBaseUrl.trim(),
      model: newProfileModel.trim(),
      enabled: true,
    })
    if (newProfileKey.trim()) {
      await putAiProfileSecret(created.id, newProfileKey.trim())
    }
    setNewProfileLabel('')
    setNewProfileBaseUrl('')
    setNewProfileModel('')
    setNewProfileKey('')
    await profilesQuery.refetch()
    await aiQuery.refetch()
  }

  return (
    <div className="space-y-6">
      <form
        onSubmit={(e) => void handleSaveDefaultAi(e)}
        className="space-y-4 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4"
      >
        <div>
          <h3 className="text-sm font-semibold">默认 OpenAI 兼容接口</h3>
          <p className="text-xs text-[var(--lumi-text-tertiary)]">
            供按需 AI 摘要与双语翻译共用；API Key 仅单向写入服务端密钥库，绝不回传浏览器
          </p>
        </div>

        <div className="space-y-1">
          <label htmlFor="ai-default-baseurl" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
            默认 Base URL
          </label>
          <input
            id="ai-default-baseurl"
            type="url"
            value={baseUrl}
            onChange={(e) => setBaseUrlDraft(e.target.value)}
            placeholder="https://api.openai.com/v1"
            data-lumi-focus-ring=""
            className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-3 text-sm"
          />
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          <div className="space-y-1">
            <label htmlFor="ai-default-model" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              默认 Model
            </label>
            <input
              id="ai-default-model"
              type="text"
              value={model}
              onChange={(e) => setModelDraft(e.target.value)}
              placeholder="gpt-4o-mini / deepseek-chat"
              data-lumi-focus-ring=""
              className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-3 text-sm"
            />
          </div>

          <div className="space-y-1">
            <label htmlFor="ai-summary-lang" className="block text-xs font-medium text-[var(--lumi-text-secondary)]">
              AI 摘要语言
            </label>
            <Select
              id="ai-summary-lang"
              className="w-full"
              value={summaryLanguage}
              onChange={(e) => setSummaryLangDraft(e.target.value as 'zh-CN' | 'en')}
              options={[
                { value: 'zh-CN', label: '简体中文' },
                { value: 'en', label: 'English' },
              ]}
            />
          </div>
        </div>

        <div className="space-y-1">
          <div className="flex items-center justify-between">
            <label htmlFor="ai-default-key" className="text-xs font-medium text-[var(--lumi-text-secondary)]">
              API Key（单向写入）
            </label>
            {aiQuery.data?.defaultKeyConfigured && (
              <button
                type="button"
                onClick={() => void deleteDefaultAiKey().then(() => aiQuery.refetch())}
                className="text-[11px] text-[var(--lumi-danger)] hover:underline"
              >
                清除已存密钥
              </button>
            )}
          </div>
          <input
            id="ai-default-key"
            type="password"
            autoComplete="new-password"
            value={apiKeyInput}
            onChange={(e) => setApiKeyInput(e.target.value)}
            placeholder={
              aiQuery.data?.defaultKeyConfigured
                ? '已配置密钥（留空保持不变，输入新值则覆盖）'
                : 'sk-...'
            }
            data-lumi-focus-ring=""
            className="h-9 w-full rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-3 text-sm"
          />
        </div>

        {error && <p className="text-xs text-[var(--lumi-danger)]">{error}</p>}

        <div className="flex items-center justify-end gap-3">
          {savedBanner && (
            <span role="status" className="text-xs font-medium text-[var(--lumi-accent-text)]">
              已保存
            </span>
          )}
          <Button type="submit" variant="primary" size="sm" loading={saving}>
            保存
          </Button>
        </div>
      </form>

      {/* Purpose Routing & Named Profiles */}
      <section className="space-y-3">
        <h3 className="text-sm font-semibold">多模型档案与用途分配</h3>
        {(profilesQuery.data ?? []).length > 0 && (
          <div className="space-y-2 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3.5">
            <div className="grid gap-3 sm:grid-cols-2">
              <div>
                <label className="mb-1 block text-xs text-[var(--lumi-text-secondary)]">
                  摘要使用档案
                </label>
                <Select
                  aria-label="摘要使用档案"
                  className="w-full"
                  value={aiQuery.data?.purposes?.summary ?? 'default'}
                  onChange={(e) => {
                    void putAiPurposes({
                      ...aiQuery.data?.purposes,
                      summary: e.target.value,
                    }).then(() => aiQuery.refetch())
                  }}
                  options={[
                    { value: 'default', label: '默认接口配置' },
                    ...(profilesQuery.data ?? []).map((p) => ({
                      value: p.id,
                      label: `${p.label} (${p.model || p.provider})`,
                    })),
                  ]}
                />
              </div>
              <div>
                <label className="mb-1 block text-xs text-[var(--lumi-text-secondary)]">
                  翻译使用档案
                </label>
                <Select
                  aria-label="翻译使用档案"
                  className="w-full"
                  value={aiQuery.data?.purposes?.translation ?? 'default'}
                  onChange={(e) => {
                    void putAiPurposes({
                      ...aiQuery.data?.purposes,
                      translation: e.target.value,
                    }).then(() => aiQuery.refetch())
                  }}
                  options={[
                    { value: 'default', label: '默认接口配置' },
                    ...(profilesQuery.data ?? []).map((p) => ({
                      value: p.id,
                      label: `${p.label} (${p.model || p.provider})`,
                    })),
                  ]}
                />
              </div>
            </div>

            <div className="divide-y divide-[var(--lumi-separator)] pt-2">
              {(profilesQuery.data ?? []).map((prof) => (
                <div key={prof.id} className="flex items-center justify-between py-2 text-xs">
                  <div>
                    <span className="font-semibold">{prof.label}</span>
                    <span className="ml-2 text-[var(--lumi-text-tertiary)]">
                      {prof.provider} · {prof.model || '未填模型'}
                    </span>
                  </div>
                  <IconButton
                    size="sm"
                    icon={<Trash2 className="size-3.5 text-[var(--lumi-danger)]" />}
                    label={`删除档案 ${prof.label}`}
                    onClick={() => {
                      void deleteAiProfile(prof.id).then(() => {
                        void profilesQuery.refetch()
                        void aiQuery.refetch()
                      })
                    }}
                  />
                </div>
              ))}
            </div>
          </div>
        )}

        <form
          onSubmit={(e) => void handleCreateProfile(e)}
          className="grid gap-2.5 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-3.5 sm:grid-cols-2"
        >
          <input
            type="text"
            value={newProfileLabel}
            onChange={(e) => setNewProfileLabel(e.target.value)}
            placeholder="新档案名称（如 Gemini Flash）"
            className="h-8.5 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
          />
          <Select
            aria-label="新档案提供商"
            value={newProfileProvider}
            onChange={(e) =>
              setNewProfileProvider(e.target.value as 'openai_compatible' | 'gemini')
            }
            options={[
              { value: 'openai_compatible', label: 'OpenAI 兼容接口' },
              { value: 'gemini', label: 'Google Gemini 原生' },
            ]}
          />
          {newProfileProvider === 'openai_compatible' && (
            <input
              type="url"
              value={newProfileBaseUrl}
              onChange={(e) => setNewProfileBaseUrl(e.target.value)}
              placeholder="Base URL"
              className="h-8.5 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
            />
          )}
          <input
            type="text"
            value={newProfileModel}
            onChange={(e) => setNewProfileModel(e.target.value)}
            placeholder="模型名称"
            className="h-8.5 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
          />
          <input
            type="password"
            autoComplete="new-password"
            value={newProfileKey}
            onChange={(e) => setNewProfileKey(e.target.value)}
            placeholder="专属 API Key"
            className="h-8.5 rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
          />
          <div className="flex items-center justify-end sm:col-span-2">
            <Button
              type="submit"
              variant="secondary"
              size="sm"
              disabled={!newProfileLabel.trim()}
            >
              添加模型档案
            </Button>
          </div>
        </form>
      </section>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 6. RSSHub
// ---------------------------------------------------------------------------
function RssHubSection() {
  const configQuery = useQuery({
    queryKey: ['rsshub-config'],
    queryFn: ({ signal }) => getRssHubConfig(signal),
  })
  const [detecting, setDetecting] = useState(false)
  const [detectInfo, setDetectInfo] = useState<string | null>(null)
  const [secretInputs, setSecretInputs] = useState<Record<string, string>>({})

  const handleDetect = async () => {
    setDetecting(true)
    try {
      const res = await detectRssHub()
      const ok = (res.candidates ?? []).filter((c) => c.reachable)
      setDetectInfo(
        ok.length > 0
          ? `探测成功：${ok.map((c) => `${c.url} (${c.latencyMs ?? 0}ms)`).join('，')}`
          : '未探测到可达的本地/容器 RSSHub 实例',
      )
    } finally {
      setDetecting(false)
    }
  }

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
        <div>
          <div className="text-sm font-semibold">
            RSSHub 实例状态：{configQuery.data?.configured ? '已连接' : '未配置'}
          </div>
          {detectInfo && (
            <p className="mt-1 text-xs text-[var(--lumi-text-secondary)]">{detectInfo}</p>
          )}
        </div>
        <div className="flex items-center gap-2">
          <Button
            variant="secondary"
            size="sm"
            loading={detecting}
            onClick={() => void handleDetect()}
          >
            自动探测
          </Button>
          {(configQuery.data?.pendingCount ?? 0) > 0 && (
            <Button
              variant="primary"
              size="sm"
              onClick={() =>
                void applyRssHubConfig().then(() => configQuery.refetch())
              }
            >
              标记配置已生效 ({configQuery.data?.pendingCount})
            </Button>
          )}
        </div>
      </div>

      {(configQuery.data?.groups ?? []).map((group) => (
        <div
          key={group.id}
          className="space-y-2 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4"
        >
          <h3 className="text-xs font-semibold text-[var(--lumi-text-tertiary)] uppercase">
            {group.label}
          </h3>
          <div className="divide-y divide-[var(--lumi-separator)]">
            {group.items.map((item) => (
              <div key={item.key} className="flex flex-wrap items-center justify-between gap-3 py-2.5 text-xs">
                <div className="min-w-48 flex-1">
                  <div className="font-medium text-[var(--lumi-text-primary)]">{item.label}</div>
                  <div className="text-[11px] text-[var(--lumi-text-tertiary)]">{item.description}</div>
                </div>
                {item.secret ? (
                  <div className="flex items-center gap-1.5">
                    <input
                      type="password"
                      autoComplete="new-password"
                      value={secretInputs[item.key] ?? ''}
                      onChange={(e) =>
                        setSecretInputs((prev) => ({ ...prev, [item.key]: e.target.value }))
                      }
                      placeholder={item.configured ? '已配置密钥' : '输入密钥值'}
                      className="h-8 w-44 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2"
                    />
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={!(secretInputs[item.key] ?? '').trim()}
                      onClick={() => {
                        const val = (secretInputs[item.key] ?? '').trim()
                        if (!val) return
                        void putRssHubSecret(item.key, val).then(() => {
                          setSecretInputs((prev) => ({ ...prev, [item.key]: '' }))
                          void configQuery.refetch()
                        })
                      }}
                    >
                      保存
                    </Button>
                  </div>
                ) : item.type === 'bool' ? (
                  <Switch
                    label={item.label}
                    checked={Boolean(item.value ?? item.default)}
                    onCheckedChange={(v) => {
                      void patchRssHubConfig({ [item.key]: v }).then(() =>
                        configQuery.refetch(),
                      )
                    }}
                  />
                ) : (
                  <input
                    type="text"
                    defaultValue={String(item.value ?? item.default ?? '')}
                    onBlur={(e) => {
                      const raw = e.target.value
                      const parsed = item.type === 'int' ? Number(raw) : raw
                      void patchRssHubConfig({ [item.key]: parsed }).then(() =>
                        configQuery.refetch(),
                      )
                    }}
                    className="h-8 w-44 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2"
                  />
                )}
              </div>
            ))}
          </div>
        </div>
      ))}
    </div>
  )
}

// ---------------------------------------------------------------------------
// 7. 账户 (Password, TOTP 2FA, Passkeys & Active Sessions)
// ---------------------------------------------------------------------------
function AccountSection() {
  const identity = useAuthStore((s) => s.identity)
  const authMode = useAuthStore((s) => s.mode)

  const totpQuery = useQuery({
    queryKey: ['totp-status'],
    queryFn: () => getTotpStatus(),
    enabled: authMode === 'session',
  })
  const passkeysQuery = useQuery({
    queryKey: ['passkeys'],
    queryFn: () => listPasskeys(),
    enabled: authMode === 'session',
  })
  const sessionsQuery = useQuery({
    queryKey: ['auth-sessions'],
    queryFn: () => listAuthSessions(),
    enabled: authMode === 'session',
  })

  const [curPw, setCurPw] = useState('')
  const [newPw, setNewPw] = useState('')
  const [pwNotice, setPwNotice] = useState<string | null>(null)

  const [totpSetupData, setTotpSetupData] = useState<{
    secret: string
    otpauthUri: string
  } | null>(null)
  const [totpCode, setTotpCode] = useState('')
  const [recoveryCodes, setRecoveryCodes] = useState<string[] | null>(null)
  const [disablePw, setDisablePw] = useState('')
  const [disableCode, setDisableCode] = useState('')
  const [passkeyNotice, setPasskeyNotice] = useState<string | null>(null)

  if (authMode !== 'session') {
    return (
      <p className="text-sm text-[var(--lumi-text-secondary)]">
        当前实例使用反向代理 Basic 认证模式，账户凭据由网关层统一管理。
      </p>
    )
  }

  const handlePasswordChange = async (e: React.FormEvent) => {
    e.preventDefault()
    try {
      await changePassword(curPw, newPw)
      setCurPw('')
      setNewPw('')
      setPwNotice('密码已更新')
    } catch (err) {
      setPwNotice(err instanceof Error ? err.message : '修改密码失败')
    }
  }

  const handleRegisterPasskey = async () => {
    setPasskeyNotice(null)
    try {
      const options = await beginPasskeyRegistration()
      const decoded = decodeCreationOptions(
        (options.publicKey as Record<string, unknown>) ?? options,
      )
      const cred = (await navigator.credentials.create({
        publicKey: decoded,
      })) as PublicKeyCredential | null
      if (!cred) return
      await finishPasskeyRegistration({
        label: navigator.platform || '通行密钥',
        credential: encodeRegistrationResponse(cred),
      })
      await passkeysQuery.refetch()
      setPasskeyNotice('通行密钥已绑定')
    } catch (err) {
      setPasskeyNotice(err instanceof Error ? err.message : '绑定通行密钥失败')
    }
  }

  return (
    <div className="space-y-6">
      <div className="rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
        <div className="text-sm font-semibold">{identity?.username ?? '当前用户'}</div>
        <div className="mt-0.5 text-xs text-[var(--lumi-text-tertiary)]">
          角色：{identity?.role ?? 'member'}
        </div>
      </div>

      {/* Password Change */}
      <form
        onSubmit={(e) => void handlePasswordChange(e)}
        className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4"
      >
        <h3 className="text-sm font-semibold">修改登录密码</h3>
        <input
          type="password"
          required
          autoComplete="current-password"
          value={curPw}
          onChange={(e) => setCurPw(e.target.value)}
          placeholder="当前密码"
          className="h-9 w-full rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-3 text-sm"
        />
        <div>
          <input
            type="password"
            required
            autoComplete="new-password"
            value={newPw}
            onChange={(e) => setNewPw(e.target.value)}
            placeholder="新密码（至少 8 位）"
            className="h-9 w-full rounded-[var(--lumi-radius-md)] border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-3 text-sm"
          />
          <PasswordStrengthMeter strength={passwordStrength(newPw)} />
        </div>
        {pwNotice && <p className="text-xs text-[var(--lumi-accent-text)]">{pwNotice}</p>}
        <div className="flex justify-end">
          <Button type="submit" variant="secondary" size="sm">
            更新密码
          </Button>
        </div>
      </form>

      {/* TOTP 2FA */}
      <section className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-2">
            <ShieldCheck className="size-4 text-[var(--lumi-accent)]" />
            <h3 className="text-sm font-semibold">两步验证 (TOTP)</h3>
          </div>
          {!totpQuery.data?.enabled && !totpSetupData && (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void setupTotp().then(setTotpSetupData)}
            >
              开启两步验证
            </Button>
          )}
        </div>

        {totpSetupData && (
          <div className="space-y-3 pt-2">
            <div
              className="mx-auto size-40 rounded bg-white p-2"
              dangerouslySetInnerHTML={{
                __html: renderSVG(totpSetupData.otpauthUri),
              }}
            />
            <p className="font-mono text-xs break-all text-[var(--lumi-text-secondary)]">
              密钥：{totpSetupData.secret}
            </p>
            <div className="flex gap-2">
              <input
                type="text"
                inputMode="numeric"
                value={totpCode}
                onChange={(e) => setTotpCode(e.target.value)}
                placeholder="输入验证器 6 位动态码"
                className="h-9 flex-1 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-3 text-sm"
              />
              <Button
                variant="primary"
                size="sm"
                onClick={() => {
                  void enableTotp(totpCode).then((res) => {
                    setRecoveryCodes(res.recoveryCodes)
                    setTotpSetupData(null)
                    setTotpCode('')
                    void totpQuery.refetch()
                  })
                }}
              >
                验证并启用
              </Button>
            </div>
          </div>
        )}

        {recoveryCodes && (
          <div className="rounded bg-[var(--lumi-canvas)] p-3 text-xs">
            <div className="mb-1 font-semibold">请妥善保存一次性恢复码：</div>
            <div className="grid grid-cols-2 gap-1 font-mono">
              {recoveryCodes.map((c) => (
                <span key={c}>{c}</span>
              ))}
            </div>
          </div>
        )}

        {totpQuery.data?.enabled && (
          <div className="space-y-2 pt-1 text-xs">
            <p className="text-[var(--lumi-text-secondary)]">
              已启用（剩余恢复码：{totpQuery.data.recoveryCodesRemaining} 个）
            </p>
            <div className="flex flex-wrap gap-2">
              <input
                type="password"
                value={disablePw}
                onChange={(e) => setDisablePw(e.target.value)}
                placeholder="当前密码"
                className="h-8 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5"
              />
              <input
                type="text"
                value={disableCode}
                onChange={(e) => setDisableCode(e.target.value)}
                placeholder="TOTP 验证码"
                className="h-8 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5"
              />
              <Button
                variant="danger"
                size="sm"
                onClick={() => {
                  void disableTotp(disablePw, disableCode).then(() => {
                    setDisablePw('')
                    setDisableCode('')
                    void totpQuery.refetch()
                  })
                }}
              >
                关闭两步验证
              </Button>
            </div>
          </div>
        )}
      </section>

      {/* Passkeys */}
      {webauthnSupported() && (
        <section className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2">
              <KeyRound className="size-4 text-[var(--lumi-accent)]" />
              <h3 className="text-sm font-semibold">通行密钥 (Passkeys)</h3>
            </div>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void handleRegisterPasskey()}
            >
              添加通行密钥
            </Button>
          </div>
          {passkeyNotice && (
            <p className="text-xs text-[var(--lumi-accent-text)]">{passkeyNotice}</p>
          )}
          {(passkeysQuery.data ?? []).map((pk) => (
            <div key={pk.id} className="flex items-center justify-between text-xs">
              <span>
                {pk.label} · 创建于 {formatTimestamp(pk.createdAt)}
              </span>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => {
                  const pw = window.prompt('请输入当前密码以确认删除通行密钥：')
                  if (!pw) return
                  void deletePasskey(pk.id, pw).then(() => passkeysQuery.refetch())
                }}
              >
                移除
              </Button>
            </div>
          ))}
        </section>
      )}

      {/* Active Sessions */}
      <section className="space-y-2 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
        <h3 className="text-sm font-semibold">活跃登录会话</h3>
        <div className="divide-y divide-[var(--lumi-separator)] text-xs">
          {(sessionsQuery.data ?? []).map((sess) => (
            <div key={sess.id} className="flex items-center justify-between py-2">
              <div className="min-w-0 flex-1">
                <div className="truncate font-medium">
                  {sess.userAgent || '浏览器会话'}
                  {sess.current && (
                    <span className="ml-2 text-[var(--lumi-accent-text)]">（当前设备）</span>
                  )}
                </div>
                <div className="text-[11px] text-[var(--lumi-text-tertiary)]">
                  创建于 {formatTimestamp(sess.createdAt)}
                </div>
              </div>
              {!sess.current && (
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() =>
                    void revokeAuthSession(sess.id).then(() => sessionsQuery.refetch())
                  }
                >
                  下线
                </Button>
              )}
            </div>
          ))}
        </div>
      </section>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 8. 数据控制 (Backups, WebDAV, Restore & Portable Settings Reset)
// ---------------------------------------------------------------------------
function DataControlSection() {
  const opsQuery = useOperationsStatusQuery()
  const backupsQuery = useQuery({
    queryKey: ['backups'],
    queryFn: ({ signal }) => listBackups(signal),
  })
  const webdavQuery = useQuery({
    queryKey: ['webdav-settings'],
    queryFn: ({ signal }) => getWebDavSettings(signal),
  })

  const resetLocalSettings = useAppSettings((s) => s.resetSettings)

  const [creatingBackup, setCreatingBackup] = useState(false)
  const [dataNotice, setDataNotice] = useState<string | null>(null)
  const [wdUrlDraft, setWdUrlDraft] = useState<string | null>(null)
  const [wdUserDraft, setWdUserDraft] = useState<string | null>(null)
  const [wdPass, setWdPass] = useState('')
  const [wdDirDraft, setWdDirDraft] = useState<string | null>(null)
  const [restorePreview, setRestorePreview] = useState<RestorePreview | null>(null)
  const [restoreConfirm, setRestoreConfirm] = useState('')

  const wdUrl = wdUrlDraft ?? webdavQuery.data?.serverUrl ?? ''
  const wdUser = wdUserDraft ?? webdavQuery.data?.username ?? ''
  const wdDir = wdDirDraft ?? webdavQuery.data?.remoteDir ?? '/lumirss'

  const handleCreateBackup = async (target: 'local' | 'webdav') => {
    setCreatingBackup(true)
    setDataNotice(null)
    try {
      await createBackupJob(target)
      await backupsQuery.refetch()
      setDataNotice(target === 'webdav' ? '已发起 WebDAV 云端备份' : '本地备份已创建')
    } catch (err) {
      setDataNotice(err instanceof Error ? err.message : '备份失败')
    } finally {
      setCreatingBackup(false)
    }
  }

  return (
    <div className="space-y-6">
      <section className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h3 className="text-sm font-semibold">备份概览</h3>
            <p className="text-xs text-[var(--lumi-text-tertiary)]">
              SQLite: {opsQuery.data?.sqlite.status ?? '—'} · FreshRSS:{' '}
              {opsQuery.data?.freshrss.status ?? '—'}
            </p>
          </div>
          <div className="flex items-center gap-2">
            <Button
              variant="primary"
              size="sm"
              loading={creatingBackup}
              onClick={() => void handleCreateBackup('local')}
            >
              立即本地备份
            </Button>
            {webdavQuery.data?.configured && (
              <Button
                variant="secondary"
                size="sm"
                loading={creatingBackup}
                onClick={() => void handleCreateBackup('webdav')}
              >
                备份至 WebDAV
              </Button>
            )}
          </div>
        </div>

        {dataNotice && (
          <p className="text-xs text-[var(--lumi-accent-text)]">{dataNotice}</p>
        )}

        {(backupsQuery.data ?? []).length > 0 && (
          <div className="divide-y divide-[var(--lumi-separator)] pt-2 text-xs">
            {(backupsQuery.data ?? []).slice(0, 8).map((job) => (
              <div key={job.id} className="flex flex-wrap items-center justify-between gap-2 py-2">
                <div>
                  <span className="font-mono font-medium">
                    {job.summary?.filename ?? job.id}
                  </span>
                  <span className="ml-2 text-[var(--lumi-text-tertiary)]">
                    {job.status} · {formatTimestamp(job.createdAt)}
                  </span>
                </div>
                {job.status === 'succeeded' && (
                  <div className="flex items-center gap-1.5">
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={() => {
                        void verifyBackupPackage({
                          source: 'local',
                          jobId: job.id,
                        }).then((rep) =>
                          setDataNotice(rep.ok ? '备份包校验通过 ✓' : '备份包校验发现异常'),
                        )
                      }}
                    >
                      校验
                    </Button>
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        void previewRestorePackage({
                          source: 'local',
                          jobId: job.id,
                        }).then(setRestorePreview)
                      }}
                    >
                      恢复预览
                    </Button>
                  </div>
                )}
              </div>
            ))}
          </div>
        )}

        {restorePreview && (
          <div className="space-y-2 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] p-3 text-xs">
            <div className="font-semibold">
              确认恢复备份（包含组件：{(restorePreview.components ?? []).join(', ')}）
            </div>
            <div className="flex gap-2">
              <input
                type="text"
                value={restoreConfirm}
                onChange={(e) => setRestoreConfirm(e.target.value)}
                placeholder="输入 RESTORE 确认覆盖恢复"
                className="h-8 flex-1 rounded border border-[var(--lumi-border)] bg-[var(--lumi-surface)] px-2.5"
              />
              <Button
                variant="danger"
                size="sm"
                disabled={restoreConfirm !== 'RESTORE'}
                onClick={() => {
                  void executeRestorePackage({
                    restoreSessionId: restorePreview.restoreSessionId,
                    confirmation: restoreConfirm,
                    decisions: { 'lumi.sqlite': 'overwrite' },
                  }).then(() => {
                    setRestorePreview(null)
                    setRestoreConfirm('')
                    setDataNotice('数据恢复已完成')
                  })
                }}
              >
                执行恢复
              </Button>
            </div>
          </div>
        )}
      </section>

      {/* WebDAV Configuration */}
      <section className="space-y-3 rounded-[var(--lumi-radius-lg)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-4">
        <h3 className="text-sm font-semibold">WebDAV 远端备份存储</h3>
        <div className="grid gap-2.5 sm:grid-cols-2">
          <input
            type="url"
            value={wdUrl}
            onChange={(e) => setWdUrlDraft(e.target.value)}
            placeholder="https://dav.example.com/dav/"
            aria-label="WebDAV 地址"
            className="h-8.5 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs sm:col-span-2"
          />
          <input
            type="text"
            value={wdUser}
            onChange={(e) => setWdUserDraft(e.target.value)}
            placeholder="用户名"
            aria-label="WebDAV 用户名"
            className="h-8.5 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
          />
          <input
            type="password"
            autoComplete="new-password"
            value={wdPass}
            onChange={(e) => setWdPass(e.target.value)}
            placeholder={webdavQuery.data?.passwordConfigured ? '密码已保存' : '密码'}
            aria-label="WebDAV 密码"
            className="h-8.5 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs"
          />
          <input
            type="text"
            value={wdDir}
            onChange={(e) => setWdDirDraft(e.target.value)}
            placeholder="/lumirss"
            aria-label="WebDAV 远端目录"
            className="h-8.5 rounded border border-[var(--lumi-border)] bg-[var(--lumi-canvas)] px-2.5 text-xs sm:col-span-2"
          />
        </div>
        <div className="flex justify-end gap-2">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => {
              void testWebDavConnection().then((res) =>
                setDataNotice(
                  res.status === 'ok'
                    ? 'WebDAV 连接测试通过 ✓'
                    : `WebDAV 连接失败：${res.message ?? ''}`,
                ),
              )
            }}
          >
            测试连接
          </Button>
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              void putWebDavSettings({
                serverUrl: wdUrl.trim(),
                username: wdUser.trim(),
                remoteDir: wdDir.trim(),
                ...(wdPass ? { password: wdPass } : {}),
              }).then(() => {
                setWdPass('')
                void webdavQuery.refetch()
                setDataNotice('WebDAV 配置已保存')
              })
            }}
          >
            保存 WebDAV
          </Button>
        </div>
      </section>

      {/* Reset Portable Settings */}
      <SettingRow
        title="重置界面与阅读偏好"
        description="将主题、字号、分栏宽度等个人偏好恢复为出厂默认值"
      >
        <Button
          variant="secondary"
          size="sm"
          onClick={() => {
            resetLocalSettings()
            void resetPortableSettings().catch(() => {})
            setDataNotice('偏好设置已恢复默认')
          }}
        >
          恢复默认偏好
        </Button>
      </SettingRow>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 9. 关于 (About)
// ---------------------------------------------------------------------------
function AboutSection() {
  const versionQuery = useQuery({
    queryKey: ['api-version'],
    queryFn: ({ signal }) => getApiVersion(signal),
  })

  return (
    <div className="space-y-4">
      <div className="flex items-center gap-3.5 rounded-[var(--lumi-radius-xl)] border border-[var(--lumi-border)] bg-[var(--lumi-surface)] p-5">
        <div className="flex size-12 items-center justify-center rounded-2xl bg-[var(--lumi-accent)] text-white shadow-sm">
          <Sparkles className="size-6" />
        </div>
        <div>
          <h3 className="text-base font-bold">LumiRSS</h3>
          <p className="text-xs text-[var(--lumi-text-secondary)]">
            轻量、纯净、信息源优先的自托管多账户阅读器
          </p>
          {versionQuery.data && (
            <p className="mt-1 font-mono text-[11px] text-[var(--lumi-text-tertiary)]">
              Version {versionQuery.data.version} · Commit {versionQuery.data.commit} · API v
              {versionQuery.data.apiVersion}
            </p>
          )}
        </div>
      </div>
    </div>
  )
}
