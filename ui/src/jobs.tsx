import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { ArrowDownToLine, ChevronLeft, ChevronRight, Search, X } from 'lucide-react'
import { Pagination, PaginationContent, PaginationItem } from '@/components/ui/pagination'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { NativeSelect, NativeSelectOption } from '@/components/ui/native-select'
import { TableCell, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { Grid, logLimitMessage, SchoolLink, Section, stateInfo, Status, useText } from './common'
import type { Job, LogChunk, Navigate, Page, Section as Nav, Stream } from './api'
import type { DependencyGraph, DependencyProps } from './dependencies'
import { JobReport } from './report'

function Dependencies(props: DependencyProps) {
  const t = useText()
  const [Graph, setGraph] = useState<typeof DependencyGraph>()
  const [failed, setFailed] = useState(false)
  const [open, setOpen] = useState(true)
  useEffect(() => {
    import('./dependencies').then(
      (module) => setGraph(() => module.DependencyGraph),
      () => setFailed(true),
    )
  }, [])
  return (
    <Section
      title={t('作业依赖图', 'Job dependencies')}
      action={
        <Button variant="ghost" size="sm" aria-expanded={open} onClick={() => setOpen(!open)}>
          {open ? t('收起', 'Collapse') : t('展开', 'Expand')}
        </Button>
      }
    >
      {open &&
        (Graph ? (
          <Graph {...props} />
        ) : failed ? (
          <p role="alert">{t('无法加载依赖图。', 'Could not load the dependency graph.')}</p>
        ) : (
          <p role="status">{t('正在加载依赖图…', 'Loading dependency graph…')}</p>
        ))}
    </Section>
  )
}

type Experiment = NonNullable<Job['experiment']>

function ExperimentRecord({ value, compact = false }: { value: Experiment; compact?: boolean }) {
  const t = useText()
  const submitted = new Date(value.submitted_at * 1000).toLocaleString(t('zh-CN', 'en'), {
    dateStyle: 'medium',
    timeStyle: 'medium',
  })
  const fields = [
    [t('提交时间（本地）', 'Submitted (local time)'), submitted],
    [t('提交脚本', 'Submission script'), value.script],
    [t('工作目录', 'Working directory'), value.cwd],
    [t('代码版本', 'Revision'), value.revision],
    [t('输出目录', 'Output directory'), value.output_dir],
    [t('提交时的依赖', 'Requested dependency'), value.dependency],
  ]
  const resources = Object.entries(value.resources)
  return (
    <dl className={compact ? 'mt-2 space-y-2' : 'grid gap-3 rounded-lg border p-4 sm:grid-cols-2'}>
      {fields.map(([name, content]) =>
        content ? (
          <div key={name}>
            <dt className="text-muted-foreground">{name}</dt>
            <dd className="wrap-anywhere whitespace-pre-wrap">{content}</dd>
          </div>
        ) : null,
      )}
      {resources.length > 0 && (
        <div className="col-span-full">
          <dt className="text-muted-foreground">{t('申请资源', 'Requested resources')}</dt>
          <dd className="mt-1 flex flex-wrap gap-1">
            {resources.map(([name, amount]) => (
              <code key={name} className="rounded bg-muted px-1.5 py-0.5 text-xs wrap-anywhere whitespace-pre-wrap">
                --{name}={amount}
              </code>
            ))}
          </dd>
        </div>
      )}
    </dl>
  )
}

function ExperimentSummary({ value }: { value: Experiment }) {
  const t = useText()
  const [open, setOpen] = useState(false)
  return (
    <details className="min-w-28 text-xs" onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary className="cursor-pointer py-1 text-muted-foreground hover:text-foreground">
        {t('实验记录', 'Experiment record')}
      </summary>
      {open && <ExperimentRecord value={value} compact />}
    </details>
  )
}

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
            row.experiment?.script,
            row.experiment?.cwd,
            row.experiment?.revision,
            row.experiment?.output_dir,
            row.experiment?.dependency,
            row.experiment &&
              Object.entries(row.experiment.resources)
                .map(([k, v]) => `--${k}=${v}`)
                .join(' '),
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
  const rows = useMemo(
    () => (pages > 1 ? matches?.slice(start, start + pageSize) : matches),
    [matches, pages, start, pageSize],
  )
  const complete = !!group || !!keyword
  const graphJobs = group ? jobs : keyword ? matches : rows
  useLayoutEffect(() => {
    if (!matches) return
    page.historyPage = current
    if (current !== requestedPage) setRequestedPage(current)
  }, [current, matches, page, requestedPage])
  function changePage(next: number) {
    setRequestedPage(next)
    window.scrollTo(0, 0)
  }
  const lookup = by === 'id' ? t('输入作业号', 'Enter job ID') : t('输入批次或实验名称', 'Enter group or experiment')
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
            <NativeSelectOption value="group">{t('批次 / 实验', 'Group / Experiment')}</NativeSelectOption>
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
      {graphJobs && graphJobs.length > 0 && (complete || graphJobs.some(
        (row) => row.upstream?.length || row.downstream?.length || row.requested_upstream?.length,
      )) && (
        <Dependencies source={graphJobs} jobs={jobs} go={go} complete={complete} />
      )}
      {jobs && rows && (
        <Grid
          headers={[
            t('作业号 / 名称', 'Job ID / Name'),
            t('状态', 'Status'),
            t('分区 / 用时', 'Partition / Time'),
            t('原因 / 依赖', 'Reason / Dependency'),
            t('批次 / 实验', 'Group / Experiment'),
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
              <TableCell className="max-w-64 wrap-anywhere whitespace-normal">
                {row.group ? (
                  <Button
                    variant="link"
                    className="h-auto max-w-full p-0 text-left whitespace-normal"
                    onClick={() => go({ view, group: row.group })}
                  >
                    {row.group}
                  </Button>
                ) : !row.experiment ? (
                  '—'
                ) : null}
                {row.experiment && <ExperimentSummary value={row.experiment} />}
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

export function JobDetails({ job, campus, go, section }: {
  job?: Job
  campus?: string
  go: Navigate
  section: Nav
}) {
  const t = useText()
  if (!job) return <p>{t('找不到此作业，请核对作业号。', 'Job not found. Check the job ID.')}</p>
  const details = job.details
  const schoolJob = (campus === 'SIP' || campus === 'XEC') && !job.array_tasks?.length
  const jobId = encodeURIComponent(job.id)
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
        <div className="ml-auto flex flex-wrap gap-2">
          {schoolJob && job.state !== 'PENDING' && (
            <SchoolLink path={`Prometheus-${campus}/getJobUrl?id=${jobId}`}>
              {t('作业监控', 'Job metrics')} · Grafana
            </SchoolLink>
          )}
          {schoolJob && (
            <SchoolLink path={`Prometheus-${campus}/getJobInfo?id=${jobId}`}>
              {t('脚本与调度信息', 'Script and job info')}
            </SchoolLink>
          )}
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
      {!job.array_tasks?.length && (
        <JobReport key={`${job.id}-${job.state}`} id={job.id} pending={job.state === 'PENDING'} />
      )}
      {job.upstream?.length || job.downstream?.length ? <Dependencies source={job} go={go} /> : null}
      {job.experiment && (
        <Section title={t('实验记录', 'Experiment record')}>
          <ExperimentRecord value={job.experiment} />
        </Section>
      )}
      {links.map(([title, ids]) =>
        ids?.length ? (
          <RelatedJobs key={title} title={title} ids={ids} go={go} />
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
            {log.too_large ? t(...logLimitMessage) : log.error || log.text}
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

function RelatedJobs({ title, ids, go }: { title: string; ids: string[]; go: Navigate }) {
  const t = useText()
  const [page, setPage] = useState(0)
  const size = 20
  const current = Math.min(page, Math.ceil(ids.length / size) - 1)
  const start = current * size
  const end = Math.min(start + size, ids.length)
  return (
    <Section
      title={title}
      action={ids.length > size && (
        <div className="flex items-center gap-2 text-xs">
          <Button
            variant="outline"
            size="icon-sm"
            aria-label={t(`${title}上一页`, `Previous page of ${title}`)}
            disabled={!current}
            onClick={() => setPage(current - 1)}
          >
            <ChevronLeft />
          </Button>
          <span aria-live="polite">{start + 1}–{end} / {ids.length}</span>
          <Button
            variant="outline"
            size="icon-sm"
            aria-label={t(`${title}下一页`, `Next page of ${title}`)}
            disabled={end === ids.length}
            onClick={() => setPage(current + 1)}
          >
            <ChevronRight />
          </Button>
        </div>
      )}
    >
      <div className="flex flex-wrap gap-2">
        {(ids.length > size ? ids.slice(start, end) : ids).map((id, i) => (
          <Button key={`${id}-${i}`} variant="outline" size="sm" onClick={() => go({ view: 'job', id })}>
            {id}
          </Button>
        ))}
      </div>
    </Section>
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
