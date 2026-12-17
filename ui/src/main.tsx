import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import {
  AlertCircle,
  ArrowLeft,
  ArrowRightLeft,
  Cpu,
  FolderOpen,
  History,
  Languages,
  LayoutDashboard,
  ListOrdered,
  Monitor,
  Moon,
  Pause,
  Play,
  RefreshCw,
  Sun,
} from 'lucide-react'
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarProvider,
  SidebarTrigger,
  useSidebar,
} from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { Separator } from '@/components/ui/separator'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Skeleton } from '@/components/ui/skeleton'
import { Language, logLimitMessage, useText } from './common'
import {
  useCluster,
  useView,
  type Cluster,
  type Page,
  type Navigate,
  type Query,
  type Section,
} from './api'
import { OverviewPanel, TransferTable } from './overview'
import { JobDetails, Jobs, Logs } from './jobs'
import { ResourcesPanel } from './resources'
import { FileBrowser, FilePreview, type EditControls } from './files'
import './index.css'

const nav = {
  overview: LayoutDashboard,
  queue: ListOrdered,
  history: History,
  resources: Cpu,
  files: FolderOpen,
  transfers: ArrowRightLeft,
}
const titles: Record<Query['view'], [string, string]> = {
  overview: ['概览', 'Overview'],
  queue: ['作业队列', 'Job queue'],
  history: ['历史记录', 'History'],
  resources: ['计算资源', 'Resources'],
  files: ['文件浏览器', 'Files'],
  preview: ['文件预览', 'File preview'],
  transfers: ['文件传输', 'Transfers'],
  job: ['作业详情', 'Job details'],
  logs: ['作业日志', 'Logs'],
}

function usePreference<T extends string>(key: string, options: readonly T[]) {
  const [value, setValue] = useState<T>(() => {
    try {
      return options.find((v) => v === localStorage.getItem(key)) ?? options[0]
    } catch {
      return options[0]
    }
  })
  return [
    value,
    () => {
      const next = options[(options.indexOf(value) + 1) % options.length]
      setValue(next)
      try {
        localStorage.setItem(key, next)
      } catch {
        /* Private browsing may disable storage. */
      }
    },
  ] as const
}

function Navigation({ section, open }: { section: Section; open: (section: Section) => void }) {
  const t = useText()
  const { setOpenMobile } = useSidebar()
  const [theme, cycle] = usePreference('xhpc.theme', ['system', 'light', 'dark'] as const)
  const ThemeIcon = { system: Monitor, light: Sun, dark: Moon }[theme]
  const themeName = {
    system: t('跟随系统', 'System'),
    light: t('浅色', 'Light'),
    dark: t('深色', 'Dark'),
  }[theme]
  useEffect(() => {
    const media = matchMedia('(prefers-color-scheme: dark)')
    const update = () =>
      document.documentElement.classList.toggle(
        'dark',
        theme === 'dark' || (theme === 'system' && media.matches),
      )
    update()
    media.addEventListener('change', update)
    return () => media.removeEventListener('change', update)
  }, [theme])
  return (
    <Sidebar aria-label={t('主导航', 'Navigation')}>
      <SidebarHeader className="h-14 justify-center px-3">
        <div className="flex items-center gap-2.5 text-base font-semibold tracking-tight">
          <svg aria-hidden="true" viewBox="0 0 36 36" className="size-8">
            <rect width="36" height="36" rx="10" fill="#1849ad" />
            <path fill="white" d="M6 12 18 6l12 6-12 6zM6 16l10.5 5.3V30L6 24.7z" />
            <path fill="#80edda" d="M30 16 19.5 21.3V30L30 24.7z" />
          </svg>
          <span className="text-xl font-bold tracking-tight">xhpc</span>
        </div>
      </SidebarHeader>
      <SidebarContent className="px-2 pt-3">
        <nav aria-label={t('主导航', 'Navigation')}>
          <SidebarMenu>
            {(Object.keys(nav) as Section[]).map((key) => {
              const Icon = nav[key]
              return (
                <SidebarMenuItem key={key}>
                  <SidebarMenuButton
                    isActive={section === key}
                    aria-current={section === key ? 'page' : undefined}
                    onClick={() => {
                      setOpenMobile(false)
                      open(key)
                    }}
                  >
                    <Icon />
                    {t(...titles[key])}
                  </SidebarMenuButton>
                </SidebarMenuItem>
              )
            })}
          </SidebarMenu>
        </nav>
      </SidebarContent>
      <SidebarFooter>
        <SidebarMenuButton onClick={cycle}>
          <ThemeIcon />
          {t('主题', 'Theme')}
          <span className="ml-auto text-muted-foreground">{themeName}</span>
        </SidebarMenuButton>
      </SidebarFooter>
    </Sidebar>
  )
}

function ClusterLabel({ campus, login_host, transfer_host }: Cluster) {
  const t = useText()
  return (
    <div className="flex w-full items-center gap-3 pb-2 text-xs sm:gap-4">
      <Badge>
        {campus === 'custom'
          ? t('自定义集群', 'Custom cluster')
          : t(`${campus} 集群`, `${campus} cluster`)}
      </Badge>
      <dl className="flex min-w-0 flex-wrap gap-x-4 gap-y-0.5">
        <div className="flex min-w-0 items-baseline gap-1.5">
          <dt className="shrink-0 text-muted-foreground">{t('登录', 'Login')}</dt>
          <dd className="overflow-x-auto font-mono whitespace-nowrap">{login_host}</dd>
        </div>
        <div className="flex min-w-0 items-baseline gap-1.5">
          <dt className="shrink-0 text-muted-foreground">DTN</dt>
          <dd className="overflow-x-auto font-mono whitespace-nowrap">{transfer_host}</dd>
        </div>
      </dl>
    </div>
  )
}

interface ScreenProps {
  page: Page
  cluster: Cluster | undefined
  go: Navigate
  replace: (query: Query) => void
  auto: boolean
  setAuto: (value: boolean) => void
  switchLanguage: () => void
  editor: EditControls
}
function Screen({ page, cluster, go, replace, auto, setAuto, switchLanguage, editor }: ScreenProps) {
  const t = useText()
  const { query } = page
  const pause = useCallback(() => setAuto(false), [setAuto])
  const editing = editor.status !== 'closed'
  const { data, updated, stale, error, busy, manual, refresh, period } = useView(query, auto, pause, editing)
  const title = editing ? t('编辑文件', 'Edit file') : t(...titles[query.view])
  const running = auto && !editing
  const toggle = running
    ? t('暂停自动刷新', 'Pause auto-refresh')
    : t('开启自动刷新', 'Resume auto-refresh')
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    document.title = `${editor.status === 'dirty' ? '* ' : ''}${title} | XJTLU HPC`
  }, [title, editor.status])
  const ready = !!data
  useLayoutEffect(() => {
    window.scrollTo(0, 0)
    if (history.state) heading.current?.focus({ preventScroll: true })
  }, [])
  useLayoutEffect(() => {
    if (ready && page.scroll) window.scrollTo(0, page.scroll)
  }, [ready, page])
  return (
    <SidebarInset className="min-w-0">
      <header className="sticky top-0 z-10 flex flex-wrap items-center gap-x-2 border-b bg-background px-3 sm:gap-x-3 sm:px-4">
        <SidebarTrigger aria-label={t('切换侧栏', 'Toggle sidebar')} />
        <Separator
          orientation="vertical"
          className="hidden data-vertical:h-4 data-vertical:self-center sm:block"
        />
        {('id' in query || 'group' in query || query.view === 'preview') && (
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t('返回', 'Back')}
            onClick={() => history.back()}
          >
            <ArrowLeft />
          </Button>
        )}
        <h1 ref={heading} tabIndex={-1} className="min-w-0 flex-1 truncate outline-none">
          {title}
          {'id' in query && ` #${query.id}`}
        </h1>
        <div className="flex h-13 shrink-0 items-center gap-1 sm:gap-2">
          {updated && !editing && !error && (
            <span className={`text-xs ${stale ? 'text-amber-700 dark:text-amber-300' : 'hidden text-muted-foreground lg:inline'}`}>
              {stale ? t('数据可能已过期', 'Possibly stale') : t('更新于', 'Updated')}{' '}
              <span className="max-sm:hidden">{new Date(updated).toLocaleTimeString()}</span>
            </span>
          )}
          <Button
            variant="ghost"
            size="sm"
            onClick={switchLanguage}
            aria-label={t('Switch to English', '切换至中文')}
          >
            <Languages />
            <span className="hidden sm:inline">{t('EN', '中文')}</span>
          </Button>
          <Button
            variant="ghost"
            size="sm"
            aria-label={toggle}
            title={toggle}
            aria-pressed={running}
            disabled={editing || error?.status === 403}
            onClick={() => setAuto(!auto)}
            className="text-muted-foreground"
          >
            {running ? <Pause /> : <Play />}
            <span className="hidden sm:inline">
              {running ? t(`每 ${period} 秒`, `Every ${period}s`) : t('已暂停', 'Paused')}
            </span>
          </Button>
          <Button
            variant="outline"
            size="sm"
            disabled={editing || busy || error?.status === 403}
            aria-label={t('立即刷新', 'Refresh now')}
            onClick={refresh}
          >
            <RefreshCw className={manual ? 'motion-safe:animate-spin' : ''} />
            <span className="hidden sm:inline">{t('立即刷新', 'Refresh now')}</span>
          </Button>
        </div>
        {cluster && <ClusterLabel {...cluster} />}
      </header>
      <div
        aria-busy={busy && (!data || manual)}
        className="mx-auto w-full max-w-[1184px] space-y-8 px-4 py-5 sm:px-7 sm:py-6"
      >
        {error && (
          <Alert variant="destructive">
            <AlertCircle />
            <AlertTitle>
              {updated
                ? t('刷新失败，显示上次数据', 'Refresh failed. Showing previous data') +
                  ' ' +
                  new Date(updated).toLocaleTimeString()
                : t('无法读取数据', 'Could not load data')}
            </AlertTitle>
            <AlertDescription className="break-all">
              {error.status === 403
                ? t('请从托盘重新打开看板。', 'Reopen the dashboard from the tray.')
                : error.status === 413
                  ? t(...logLimitMessage)
                  : error.message ||
                    (error.status
                      ? `HTTP ${error.status}`
                      : t(
                          '连接中断，请检查本机服务并刷新。',
                          'Connection lost. Check the local service and refresh.',
                        ))}
            </AlertDescription>
          </Alert>
        )}
        {!data && !error && <Skeleton className="h-24" aria-label={t('加载中', 'Loading')} />}
        {data?.view === 'overview' && <OverviewPanel value={data.value} go={go} />}
        {data?.view === 'transfers' && <TransferTable items={data.value} />}
        {query.view === 'files' && (
          <FileBrowser
            query={query}
            directory={data?.view === 'files' ? data.value : undefined}
            go={go}
            replace={replace}
          />
        )}
        {query.view === 'preview' && data?.view === 'preview' && (
          <FilePreview
            value={data.value}
            offset={query.offset}
            editor={editor}
            change={(offset) => replace({ ...query, offset })}
          />
        )}
        {(query.view === 'queue' || query.view === 'history') && (
          <Jobs
            page={page}
            group={query.group}
            groups={data?.view === query.view ? data.groups : undefined}
            go={go}
            jobs={data?.view === query.view ? data.value : undefined}
          />
        )}
        {data?.view === 'job' && (
          <JobDetails job={data.value[0]} campus={cluster?.campus} go={go} section={page.section} />
        )}
        {query.view === 'logs' && (
          <Logs
            stream={query.stream}
            change={(stream) => replace({ ...query, stream })}
            chunk={data?.view === 'logs' ? data.value : undefined}
            refresh={refresh}
            busy={busy}
          />
        )}
        {query.view === 'resources' && (
          <ResourcesPanel
            kind={query.kind}
            change={(kind) => replace({ ...query, kind })}
            value={data?.view === 'resources' ? data.value : undefined}
          />
        )}
      </div>
    </SidebarInset>
  )
}

function App() {
  const cluster = useCluster()
  const [language, switchLanguage] = usePreference('xhpc.language', ['zh', 'en'] as const)
  const [auto, setAuto] = useState(true)
  const pages = useRef<Page[]>([{ query: { view: 'overview' }, section: 'overview' }])
  const current = useRef(0)
  const [status, setStatus] = useState<EditControls['status']>('closed')
  const close = useCallback(() => {
    if (status === 'dirty' && !window.confirm(
      language === 'zh' ? '放弃未保存的更改并离开编辑器？' : 'Discard unsaved changes and leave the editor?',
    )) return false
    setStatus('closed')
    return true
  }, [status, language])
  useEffect(() => {
    if (status !== 'dirty') return
    const warn = (event: BeforeUnloadEvent) => {
      event.preventDefault()
      event.returnValue = true
    }
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [status])
  const [page, setPage] = useState(pages.current[0])
  const sections = useRef<Partial<Record<Section, Page>>>({})
  useLayoutEffect(() => {
    if (page.query.view === page.section) sections.current[page.section] = page
  }, [page])
  useEffect(() => {
    document.documentElement.lang = language === 'zh' ? 'zh-CN' : 'en'
  }, [language])
  useEffect(() => {
    const back = (e: PopStateEvent) => {
      if (e.state === current.current || !pages.current[e.state]) return
      // popstate arrives after traversal. Cancel by restoring the original entry without remounting.
      if (!close()) return history.go(current.current - e.state)
      pages.current[current.current].scroll = window.scrollY
      current.current = e.state
      setPage(pages.current[e.state])
    }
    window.addEventListener('popstate', back)
    return () => window.removeEventListener('popstate', back)
  }, [close])
  const push = useCallback((next: Page) => {
    if (!close()) return
    pages.current[current.current].scroll = window.scrollY
    const index = ++current.current
    pages.current.splice(index, Infinity, next)
    history.pushState(index, '', '/')
    setPage(next)
  }, [close])
  const go: Navigate = useCallback((query, section = page.section) => {
    push({ query, section })
  }, [page.section, push])
  function open(section: Section) {
    if (page.query.view === section) return
    const saved = sections.current[section]
    if (saved) push({ ...saved })
    else if (section === 'files') go({ view: section, path: '~', offset: 0 }, section)
    else go(section === 'resources' ? { view: section, kind: 'summary' } : { view: section }, section)
  }
  function replace(query: Query) {
    if (!close()) return
    const next = { ...page, query, scroll: 0 }
    pages.current[current.current] = next
    setPage(next)
  }
  return (
    <Language.Provider value={language}>
      <TooltipProvider>
        <SidebarProvider>
          <Navigation section={page.section} open={open} />
          <Screen
            key={`${current.current}-${JSON.stringify(page.query)}`}
            editor={{ status, setStatus, close }}
            {...{ page, cluster, go, replace, auto, setAuto, switchLanguage }}
          />
        </SidebarProvider>
      </TooltipProvider>
    </Language.Provider>
  )
}

createRoot(document.getElementById('root')!).render(<App />)
