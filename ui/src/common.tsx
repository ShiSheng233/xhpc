import { createContext, useContext, type CSSProperties, type ReactNode } from 'react'
import { Empty, EmptyHeader, EmptyMedia, EmptyTitle } from '@/components/ui/empty'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Table, TableBody, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { ArrowDown, ArrowUp, ArrowUpDown, ExternalLink, Inbox } from 'lucide-react'

export const Language = createContext<'zh' | 'en'>('zh')
export function useText() {
  const language = useContext(Language)
  return (zh: string, en: string) => (language === 'zh' ? zh : en)
}

export const logLimitMessage = [
  '日志超过 32 MiB，可在文件浏览器中分页预览或下载。',
  'Log exceeds 32 MiB. Open Files to preview it by page or download it.',
] as const

export function SchoolLink({ path, children }: { path: string; children: ReactNode }) {
  return (
    <Button asChild variant="outline" size="sm">
      <a href={`https://hpc.xjtlu.edu.cn/${path}`} target="_blank" rel="noopener noreferrer">
        {children}
        <ExternalLink aria-hidden="true" />
      </a>
    </Button>
  )
}

export function Section({
  title,
  action,
  children,
}: {
  title: ReactNode
  action?: ReactNode
  children: ReactNode
}) {
  return (
    <section className="min-w-0 space-y-3">
      <div className="flex min-h-6 items-center justify-between gap-2">
        <h2>{title}</h2>
        {action}
      </div>
      {children}
    </section>
  )
}

export interface SortHeader {
  label: string
  direction: 'ascending' | 'descending' | undefined
  onSort: () => void
}

function SortButton({ header, mobile }: { header: SortHeader; mobile?: boolean }) {
  const t = useText()
  const { label, direction, onSort } = header
  const Icon = direction === 'ascending' ? ArrowUp : direction === 'descending' ? ArrowDown : ArrowUpDown
  return (
    <Button
      variant={mobile && direction ? 'secondary' : 'ghost'}
      size="sm"
      className={`${mobile ? 'h-8' : '-ml-2 max-md:hidden'} ${direction ? 'text-foreground' : 'text-muted-foreground'}`}
      onClick={onSort}
    >
      {label}
      <Icon aria-hidden="true" />
      {mobile && direction && (
        <span className="sr-only">
          {direction === 'ascending' ? t('升序', 'Ascending') : t('降序', 'Descending')}
        </span>
      )}
    </Button>
  )
}

export function Grid({
  headers,
  empty,
  children,
}: {
  headers: (string | SortHeader)[]
  empty?: string
  children: ReactNode
}) {
  const t = useText()
  const labels = headers.map((h) => (typeof h === 'string' ? h : h.label))
  return (
    <div className="overflow-hidden rounded-lg border">
      {headers.some((h) => typeof h !== 'string') && (
        <div
          role="group"
          aria-label={t('排序方式', 'Sort by')}
          className="flex flex-wrap items-center gap-1 border-b p-2 md:hidden"
        >
          {headers.map((h) => typeof h !== 'string' && <SortButton key={h.label} header={h} mobile />)}
        </div>
      )}
      {empty ? (
        <Empty className="min-h-32 gap-2 py-7 md:p-7">
          <EmptyHeader className="gap-2">
            <EmptyMedia className="mb-0 text-muted-foreground">
              <Inbox className="size-5" />
            </EmptyMedia>
            <EmptyTitle className="text-sm font-normal text-muted-foreground">{empty}</EmptyTitle>
          </EmptyHeader>
        </Empty>
      ) : (
        <Table
          style={
            Object.fromEntries(
              labels.map((title, i) => [`--column-${i + 1}`, JSON.stringify(title)]),
            ) as CSSProperties
          }
        >
          <TableHeader>
            <TableRow className="hover:bg-transparent">
              {headers.map((h, i) => (
                <TableHead key={labels[i]} aria-sort={typeof h === 'string' ? undefined : h.direction}>
                  {typeof h === 'string' ? h : (
                    <>
                      <span className="md:hidden">{h.label}</span>
                      <SortButton header={h} />
                    </>
                  )}
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>{children}</TableBody>
        </Table>
      )}
    </div>
  )
}

const states: Record<string, [string, string, 'running' | 'pending' | 'success' | 'failed' | 'other']> =
  {
    RUNNING: ['运行中', 'Running', 'running'],
    PENDING: ['排队中', 'Pending', 'pending'],
    COMPLETED: ['已完成', 'Completed', 'success'],
    CANCELLED: ['已取消', 'Cancelled', 'failed'],
    FAILED: ['失败', 'Failed', 'failed'],
    OUT_OF_MEMORY: ['内存不足', 'Out of memory', 'failed'],
    TIMEOUT: ['已超时', 'Timed out', 'failed'],
    PREEMPTED: ['被抢占', 'Preempted', 'failed'],
    NODE_FAIL: ['节点故障', 'Node failure', 'failed'],
    BOOT_FAIL: ['启动失败', 'Boot failure', 'failed'],
    DEADLINE: ['超出期限', 'Deadline missed', 'failed'],
    REVOKED: ['已撤销', 'Revoked', 'failed'],
    COMPLETING: ['收尾中', 'Completing', 'other'],
    CONFIGURING: ['配置中', 'Configuring', 'other'],
    SUSPENDED: ['已挂起', 'Suspended', 'other'],
    UNKNOWN: ['待确认', 'Unknown', 'other'],
    ready: ['已就绪', 'Ready', 'success'],
    exited: ['已退出', 'Exited', 'other'],
    disconnected: ['已断开', 'Disconnected', 'other'],
    pending: ['申请中', 'Allocating', 'pending'],
    queued: ['等待中', 'Queued', 'pending'],
    cancelled: ['已取消', 'Cancelled', 'other'],
    interrupted: ['已中断', 'Interrupted', 'failed'],
  }
const colors = {
  running: 'bg-blue-50 text-blue-700 dark:bg-blue-400/15 dark:text-blue-300',
  success: 'bg-emerald-50 text-emerald-700 dark:bg-emerald-400/15 dark:text-emerald-300',
  pending: 'bg-amber-50 text-amber-800 dark:bg-amber-400/15 dark:text-amber-300',
  failed: 'bg-rose-50 text-rose-700 dark:bg-rose-400/15 dark:text-rose-300',
  other: 'bg-muted text-muted-foreground',
}
export function stateInfo(state: string) {
  return states[state] ?? states[state.toUpperCase()] ?? ([state, state, 'other'] as const)
}
export function Status({ state }: { state: string }) {
  const t = useText()
  const [zh, en, tone] = stateInfo(state)
  return (
    <Badge title={state} variant="secondary" className={`rounded-full ${colors[tone]}`}>
      {t(zh, en)}
    </Badge>
  )
}
