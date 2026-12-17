import { useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { requestReport } from './api'
import { Section, useText } from './common'
import { size } from './overview'

type Usage = {
  finished: boolean
  allocated_cpus: number | null
  elapsed_seconds: number | null
  queue_seconds: number | null
  total_cpu_seconds: number | null
  cpu_efficiency_percent: number | null
  time_limit_seconds: number | null
  time_limit_percent: number | null
  peak_task_rss_bytes: number | null
  allocated_gpus: number | null
  gpu_hours: number | null
  gpu_tres: { id: string; gpumem: string | null; gpuutil: string | null }[]
}

type Diagnosis = {
  explanation: string
  explanation_zh: string
  advice: string
  advice_zh: string
  reason: string | null
  estimated_start: string | null
  qos: string | null
  running_same_qos: number | null
  gpu_request: string | null
  gpu_partitions: { partition: string; gres: string }[]
  matching_partitions: { name: string; availability: string; nodes: { idle: number | null; total: number | null } }[]
  upstream: { id: string; state: string }[]
  warnings: string[]
}

function duration(seconds: number | null) {
  if (seconds === null) return '—'
  if (seconds < 60) return `${+seconds.toFixed(2)} s`
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, Math.floor(seconds % 60)]
    .map(n => String(n).padStart(2, '0')).join(':')
}

function percent(value: number | null) {
  return value === null ? '—' : `${+value.toFixed(1)}%`
}

function Accounting({ data }: { data: Usage }) {
  const t = useText()
  const items = [
    [t('CPU 效率', 'CPU efficiency'), percent(data.cpu_efficiency_percent)],
    [t('单任务内存峰值', 'Peak RSS per task'), data.peak_task_rss_bytes === null ? '—' : size(data.peak_task_rss_bytes)],
    [t('GPU 卡时', 'GPU-hours'), data.gpu_hours === null ? '—' : +data.gpu_hours.toFixed(3)],
    [t('时限使用率', 'Time limit used'), percent(data.time_limit_percent)],
    [t('分配的 CPU / GPU', 'Allocated CPUs / GPUs'), `${data.allocated_cpus ?? '—'} / ${data.allocated_gpus ?? '—'}`],
    [t('累计 CPU 时间', 'Total CPU time'), duration(data.total_cpu_seconds)],
    [t('排队时间', 'Queue time'), duration(data.queue_seconds)],
    [t('用时 / 时限', 'Elapsed / limit'), `${duration(data.elapsed_seconds)} / ${duration(data.time_limit_seconds)}`],
  ]
  return (
    <div className="space-y-3">
      <dl className="grid grid-cols-2 gap-px overflow-hidden rounded-lg border bg-border lg:grid-cols-4">
        {items.map(([label, value]) => (
          <div key={label} className="bg-card px-4 py-3">
            <dt className="text-xs text-muted-foreground">{label}</dt>
            <dd className="mt-1 font-medium tabular-nums wrap-anywhere">{value}</dd>
          </div>
        ))}
      </dl>
      {data.gpu_tres.length > 0 && (
        <details>
          <summary className="cursor-pointer">{t('GPU 峰值', 'GPU peaks')}</summary>
          {data.gpu_tres.map(step => (
            <p key={step.id} className="mt-2 flex flex-wrap gap-x-3 font-mono text-xs wrap-anywhere">
              <span>{step.id}</span>
              <span>gpumem {step.gpumem ?? '—'}</span>
              <span>gpuutil {step.gpuutil ?? '—'}</span>
            </p>
          ))}
        </details>
      )}
      {!data.finished && (
        <p className="text-xs text-muted-foreground">
          {t('作业结束后计算 CPU 效率', 'CPU efficiency is calculated when the job ends.')}
        </p>
      )}
    </div>
  )
}

function QueueReason({ data }: { data: Diagnosis }) {
  const t = useText()
  const hasDetails = data.estimated_start || data.qos || data.upstream.length ||
    data.matching_partitions.length || data.gpu_request || data.gpu_partitions.length || data.warnings.length
  return (
    <div className="space-y-2 rounded-lg border p-4 wrap-anywhere">
      <p className="font-medium">{data.reason && <code className="mr-2">{data.reason}</code>}{t(data.explanation_zh, data.explanation)}</p>
      <p>{t(data.advice_zh, data.advice)}</p>
      {!!hasDetails && (
        <details className="space-y-1 text-muted-foreground">
          <summary className="cursor-pointer hover:text-foreground">{t('详细信息', 'Details')}</summary>
          {data.estimated_start && <p>{t('预计开始', 'Estimated start')} {data.estimated_start}</p>}
          {data.qos && <p>QoS {data.qos} <span className="ml-2">{t('本人运行中', 'Your running jobs')} {data.running_same_qos}</span></p>}
          {data.upstream.length > 0 && <p>{t('上游作业', 'Upstream')} {data.upstream.map(job => `${job.id} (${job.state})`).join(', ')}</p>}
          {data.matching_partitions.map((row, i) => (
            <p key={i}>{row.name} ({row.availability}) <span className="ml-2">{t('空闲节点', 'Idle nodes')} {row.nodes.idle ?? '—'} / {row.nodes.total ?? '—'}</span></p>
          ))}
          {data.gpu_request && <p>{t('GPU 申请', 'GPU request')} {data.gpu_request}</p>}
          {data.gpu_partitions.length > 0 && <p>{t('GPU 配置（不代表可用）', 'GPU configuration (availability varies)')} {data.gpu_partitions.map(p => `${p.partition} (${p.gres})`).join(', ')}</p>}
          {data.warnings.map((warning, i) => <p key={i}>{warning}</p>)}
        </details>
      )}
    </div>
  )
}

export function JobReport({ id, pending }: { id: string; pending: boolean }) {
  const t = useText()
  const [report, setReport] = useState<Usage | Diagnosis>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string>()
  const [updated, setUpdated] = useState<Date>()
  const controller = useRef<AbortController | undefined>(undefined)
  useEffect(() => () => controller.current?.abort(), [])
  async function load() {
    const request = new AbortController()
    controller.current = request
    setBusy(true)
    setError(undefined)
    try {
      const response = await requestReport(pending ? 'why' : 'usage', id, request.signal)
      if (!response.ok) {
        setError(response.status === 502 ? await response.text() : `HTTP ${response.status}`)
        return
      }
      setReport(await response.json())
      setUpdated(new Date())
    } catch {
      if (!request.signal.aborted) setError(t('报告加载失败，请重试。', 'Could not load the report. Try again.'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Section
      title={pending ? t('排队诊断', 'Queue diagnosis') : t('资源利用报告', 'Resource usage')}
      action={
        <div className="flex items-center gap-2">
          {updated && <span className="text-xs text-muted-foreground">{updated.toLocaleTimeString()}</span>}
          <Button variant="outline" size="sm" disabled={busy} onClick={load}>
            {busy ? t('查询中…', 'Loading…') : report ? t('更新报告', 'Refresh report') : t('查看报告', 'View report')}
          </Button>
        </div>
      }
    >
      {error && <p role="alert" className="text-destructive wrap-anywhere">{error}</p>}
      {report && ('finished' in report ? <Accounting data={report} /> : <QueueReason data={report} />)}
    </Section>
  )
}
