import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import { ArrowDownToLine, ChevronLeft, ChevronRight, Search, X } from 'lucide-react'
import { Pagination, PaginationContent, PaginationItem } from '@/components/ui/pagination'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { NativeSelect, NativeSelectOption } from '@/components/ui/native-select'
import { TableCell, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { fileLimitMessage, Grid, Section, stateInfo, Status, useText } from './common'
import type { Job, LogChunk, Navigate, Page, Section as Nav, Stream } from './api'

export function Jobs({
  page,
  group,
  jobs,
  go,
}: {
  page: Page
  group?: string
  jobs?: Job[]
  go: Navigate
}) {
  const t = useText()
  const [search, setSearch] = useState(page.search || '')
  const [filter, setFilter] = useState(page.filter || '')
  const [by, setBy] = useState('id')
  const view = page.section === 'history' ? 'history' : 'queue'
  const [pageSize, setPageSize] = useState(page.pageSize ?? 10)
  const [requestedPage, setRequestedPage] = useState(page.historyPage ?? 1)
  const filters = {
    all: t('全部状态', 'All states'),
    running: t('运行中', 'Running'),
    pending: t('排队中', 'Pending'),
    success: t('已完成', 'Completed'),
    failed: t('异常结束', 'Unsuccessful'),
    other: t('其他状态', 'Other'),
  }
  const keyword = search.trim().toLowerCase()
  const matches = useMemo(() => {
    if (!filter && !keyword) return jobs
    return jobs?.filter((row) => {
      const [zh, en, tone] = stateInfo(row.state)
      return (
        (filter === '' || tone === filter) &&
        (!keyword ||
          [
            row.id,
            row.name,
            row.partition,
            row.group,
            row.state,
            zh,
            en,
            row.dependency,
            row.reason,
            row.exit_code,
            row.duration,
          ]
            .join(' ')
            .toLowerCase()
            .includes(keyword))
      )
    })
  }, [jobs, filter, keyword])
  const pages = view === 'history' ? Math.max(1, Math.ceil((matches?.length ?? 0) / pageSize)) : 1
  const current = Math.min(requestedPage, pages)
  const start = (current - 1) * pageSize
  const rows = pages > 1 ? matches?.slice(start, start + pageSize) : matches
  useLayoutEffect(() => {
    if (!matches) return
    page.historyPage = current
    if (current !== requestedPage) setRequestedPage(current)
  }, [current, matches, page, requestedPage])
  function changePage(next: number) {
    setRequestedPage(next)
    window.scrollTo(0, 0)
  }
  const lookup = by === 'id' ? t('输入作业号', 'Enter job ID') : t('输入批次名称', 'Enter group')
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 grow gap-2 sm:max-w-md">
          <Input
            type="search"
            placeholder={t('筛选作业', 'Filter jobs')}
            aria-label={t('筛选作业', 'Filter jobs')}
            value={search}
            onChange={(e) => {
              setSearch((page.search = e.target.value))
              setRequestedPage(1)
            }}
          />
          <NativeSelect
            className="shrink-0"
            aria-label={t('按状态筛选', 'Filter by state')}
            value={filter}
            onChange={(e) => {
              setFilter((page.filter = e.target.value))
              setRequestedPage(1)
            }}
          >
            {Object.entries(filters).map(([key, label]) => (
              <NativeSelectOption key={key} value={key === 'all' ? '' : key}>
                {label}
              </NativeSelectOption>
            ))}
          </NativeSelect>
          {matches && jobs && (
            <span className="self-center whitespace-nowrap text-xs text-muted-foreground">
              {matches.length} / {jobs.length}
            </span>
          )}
        </div>
        <form
          className="flex min-w-0 gap-2 max-sm:w-full"
          onSubmit={(e) => {
            e.preventDefault()
            const value = String(new FormData(e.currentTarget).get('lookup')).trim()
            if (value) go(by === 'id' ? { view: 'job', id: value } : { view, group: value })
          }}
        >
          <NativeSelect
            className="shrink-0"
            aria-label={t('查询方式', 'Look up by')}
            value={by}
            onChange={(e) => setBy(e.target.value)}
          >
            <NativeSelectOption value="id">{t('作业号', 'Job ID')}</NativeSelectOption>
            <NativeSelectOption value="group">{t('批次', 'Group')}</NativeSelectOption>
          </NativeSelect>
          <Input
            required
            name="lookup"
            aria-label={lookup}
            placeholder={lookup}
            autoComplete="off"
            className="sm:w-40"
          />
          <Button type="submit">
            <Search />
            {t('查询', 'Find')}
          </Button>
        </form>
      </div>
      {group && (
        <Button variant="secondary" size="sm" onClick={() => go({ view })}>
          {group}
          <X />
        </Button>
      )}
      {jobs && rows && (
        <Grid
          headers={[
            t('作业号 / 名称', 'Job ID / Name'),
            t('状态', 'Status'),
            t('分区 / 用时', 'Partition / Time'),
            t('原因 / 依赖', 'Reason / Dependency'),
            t('批次', 'Group'),
            t('退出码', 'Exit code'),
            t('日志', 'Logs'),
          ]}
          empty={
            rows.length
              ? undefined
              : jobs.length
                ? t('没有匹配的作业', 'No matches')
                : t('暂无作业', 'No jobs')
          }
        >
          {rows.map((row) => (
            <TableRow key={row.id}>
              <TableCell>
                <Button
                  variant="link"
                  className="h-auto p-0"
                  onClick={() => go({ view: 'job', id: row.id })}
                >
                  {row.id}
                </Button>
                <div className="max-w-56 truncate text-xs text-muted-foreground" title={row.name}>
                  {row.name}
                </div>
              </TableCell>
              <TableCell>
                <Status state={row.state} />
              </TableCell>
              <TableCell>
                {row.partition || '—'}
                <div className="text-xs text-muted-foreground">{row.duration}</div>
              </TableCell>
              <TableCell className="max-w-64 wrap-anywhere whitespace-normal">
                {row.reason || '—'}
                <div className="text-xs text-muted-foreground">{row.dependency}</div>
              </TableCell>
              <TableCell>
                {row.group ? (
                  <Button variant="link" className="p-0" onClick={() => go({ view, group: row.group })}>
                    {row.group}
                  </Button>
                ) : (
                  '—'
                )}
              </TableCell>
              <TableCell>{row.exit_code || '—'}</TableCell>
              <TableCell>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => go({ view: 'logs', id: row.id, stream: 'stdout' })}
                >
                  {t('日志', 'Logs')}
                </Button>
              </TableCell>
            </TableRow>
          ))}
        </Grid>
      )}
      {view === 'history' && matches && matches.length > 10 && (
        <Pagination
          aria-label={t('历史记录分页', 'History pagination')}
          className="flex-wrap items-center justify-between gap-2"
        >
          <NativeSelect
            aria-label={t('每页条数', 'Rows per page')}
            value={pageSize}
            onChange={(e) => {
              setPageSize((page.pageSize = Number(e.target.value)))
              changePage(1)
            }}
          >
            {[10, 20, 50].map((size) => (
              <NativeSelectOption key={size} value={size}>
                {t(`每页 ${size} 条`, `${size} per page`)}
              </NativeSelectOption>
            ))}
          </NativeSelect>
          <PaginationContent>
            <PaginationItem>
              <Button
                variant="outline"
                size="icon"
                aria-label={t('上一页', 'Previous page')}
                disabled={current === 1}
                onClick={() => changePage(current - 1)}
              >
                <ChevronLeft />
              </Button>
            </PaginationItem>
            <PaginationItem>
              <NativeSelect
                aria-label={t('页码', 'Page')}
                value={current}
                onChange={(e) => changePage(Number(e.target.value))}
              >
                {Array.from({ length: pages }, (_, i) => (
                  <NativeSelectOption key={i} value={i + 1}>
                    {i + 1} / {pages}
                  </NativeSelectOption>
                ))}
              </NativeSelect>
            </PaginationItem>
            <PaginationItem>
              <Button
                variant="outline"
                size="icon"
                aria-label={t('下一页', 'Next page')}
                disabled={current === pages}
                onClick={() => changePage(current + 1)}
              >
                <ChevronRight />
              </Button>
            </PaginationItem>
          </PaginationContent>
        </Pagination>
      )}
    </div>
  )
}

export function JobDetails({ job, go, section }: { job?: Job; go: Navigate; section: Nav }) {
  const t = useText()
  if (!job) return <p>{t('找不到此作业，请核对作业号。', 'Job not found. Check the job ID.')}</p>
  const details = job.details
  const streams = { stdout: t('标准输出', 'Standard output'), stderr: t('标准错误', 'Standard error') }
  const fields = [
    [t('分区', 'Partition'), job.partition],
    [t('用时', 'Elapsed'), job.duration],
    [t('退出码', 'Exit code'), job.exit_code],
    [t('状态原因', 'Reason'), job.reason],
    [t('依赖', 'Dependency'), job.dependency],
    [streams.stdout, details?.stdout || details?.stdout_error],
    [streams.stderr, details?.stderr || details?.stderr_error],
    ...Object.entries(details?.fields || {}),
  ]
  const links = [
    [t('数组任务', 'Array tasks'), job.array_tasks],
    [t('上游作业', 'Upstream jobs'), job.upstream],
    [t('下游作业', 'Downstream jobs'), job.downstream],
  ] as const
  return (
    <>
      <div className="flex flex-wrap items-center gap-3">
        <h2 className="wrap-anywhere">{job.name || job.id}</h2>
        <Status state={job.state} />
        {job.group && (
          <Button
            size="sm"
            variant="secondary"
            onClick={() => go({ view: section === 'history' ? 'history' : 'queue', group: job.group })}
          >
            {job.group}
          </Button>
        )}
        <div className="ml-auto flex gap-2">
          {(['stdout', 'stderr'] as const).map((stream) => (
            <Button
              key={stream}
              size="sm"
              variant="outline"
              onClick={() => go({ view: 'logs', id: job.id, stream })}
            >
              {streams[stream]}
            </Button>
          ))}
        </div>
      </div>
      {links.map(([title, ids]) =>
        ids?.length ? (
          <Section key={title} title={title}>
            <div className="flex flex-wrap gap-2">
              {ids.map((id, i) => (
                <Button
                  key={`${id}-${i}`}
                  variant="outline"
                  size="sm"
                  onClick={() => go({ view: 'job', id })}
                >
                  {id}
                </Button>
              ))}
            </div>
          </Section>
        ) : null,
      )}
      {(details?.error || details?.warning) && (
        <p className="wrap-anywhere text-destructive">{details.error || details.warning}</p>
      )}
      {details?.diagnosis && (
        <Section title={t('失败诊断', 'Failure diagnosis')}>
          <p className="whitespace-pre-wrap">{details.diagnosis}</p>
        </Section>
      )}
      {details?.logs?.map((log) => (
        <Section key={log.stream} title={streams[log.stream]}>
          <code className="wrap-anywhere">{log.path}</code>
          <pre className="max-h-56 rounded-lg border p-4">
            {log.too_large ? t(...fileLimitMessage) : log.error || log.text}
          </pre>
        </Section>
      ))}
      <Section title={t('调度信息', 'Scheduler details')} action={details?.source}>
        <dl className="divide-y rounded-lg border">
          {fields.map(
            ([name, value], i) =>
              value && (
                <div key={i} className="grid gap-1 px-4 py-2 sm:grid-cols-[12rem_1fr]">
                  <dt className="text-muted-foreground">{name}</dt>
                  <dd className="wrap-anywhere">{value}</dd>
                </div>
              ),
          )}
        </dl>
      </Section>
    </>
  )
}

interface LogProps {
  stream: Stream
  change: (value: Stream) => void
  chunk?: LogChunk
  refresh: () => void
  busy: boolean
}
export function Logs({ stream, change, chunk, refresh, busy }: LogProps) {
  const t = useText()
  const output = useRef<HTMLPreElement>(null)
  const follow = useRef(true)
  useLayoutEffect(() => {
    const log = output.current
    if (log && (follow.current || chunk?.reset)) log.scrollTop = log.scrollHeight
  }, [chunk])
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Tabs value={stream} onValueChange={(value) => change(value as Stream)}>
          <TabsList aria-label={t('日志类型', 'Log stream')}>
            <TabsTrigger value="stdout">{t('标准输出', 'Standard output')}</TabsTrigger>
            <TabsTrigger value="stderr">{t('标准错误', 'Standard error')}</TabsTrigger>
          </TabsList>
        </Tabs>
        {chunk && !chunk.waiting && (
          <div className="flex gap-2">
            {!chunk.eof && (
              <Button disabled={busy} onClick={refresh}>
                {t('读取下一段', 'Load more')}
              </Button>
            )}
            <Button
              variant="outline"
              onClick={() => output.current?.scrollTo(0, output.current.scrollHeight)}
            >
              <ArrowDownToLine />
              {t('滚到末行', 'Go to end')}
            </Button>
          </div>
        )}
      </div>
      {chunk && (
        <>
          <code className="text-xs wrap-anywhere">{chunk.path}</code>
          {chunk.waiting && (
            <p role="status" className="mt-3 text-muted-foreground">
              {t('正在等待作业创建日志文件。', 'Waiting for the job to create its log file.')}
            </p>
          )}
          {chunk.warning && (
            <p>
              {t(
                '调度器未记录路径，当前使用默认文件名。',
                'No path recorded by Slurm. Using the default filename.',
              )}
            </p>
          )}
          {chunk.note && (
            <p role="status">
              {chunk.note === 'reset'
                ? t('文件已替换或截断，已重新读取。', 'File replaced or truncated. Reloaded log.')
                : t('仅显示最近的日志内容。', 'Showing only the latest log content.')}
            </p>
          )}
          {!chunk.waiting && (
            <pre
              ref={output}
              tabIndex={0}
              aria-label={t('日志内容', 'Log output')}
              className="mt-3 h-[65vh] rounded-lg border bg-sidebar p-4"
              onScroll={(e) => {
                const log = e.currentTarget
                follow.current = log.scrollHeight - log.scrollTop - log.clientHeight < 24
              }}
            >
              {chunk.text}
            </pre>
          )}
        </>
      )}
    </div>
  )
}
