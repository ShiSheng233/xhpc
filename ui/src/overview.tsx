import { ArrowRight, ChevronDown, Network, Server } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Card, CardTitle } from '@/components/ui/card'
import { Badge } from '@/components/ui/badge'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Progress } from '@/components/ui/progress'
import { TableCell, TableRow } from '@/components/ui/table'
import { Grid, Section, Status, useText } from './common'
import type { Navigate, Overview, Transfer } from './api'

export function OverviewPanel({ value, go }: { value: Overview; go: Navigate }) {
  const t = useText()
  const { login, dtn, shells, transfers, operations } = value
  const active = transfers.filter((row) => row.status === 'running' || row.status === 'queued')
  const terminals = shells.filter((s) => s.status === 'ready' || s.status === 'pending').length
  const offline = t('未连接', 'Disconnected')
  const endpoints = [
    {
      name: t('登录节点', 'SSH login'),
      status: login ? t('已连接', 'Connected') : offline,
      connected: login,
      Icon: Server,
    },
    {
      name: t('数据传输节点', 'Data transfer node'),
      status: dtn ? t(`${dtn} 个连接`, `${dtn} ${dtn === 1 ? 'connection' : 'connections'}`) : offline,
      connected: dtn > 0,
      Icon: Network,
    },
  ]
  return (
    <>
      <Card className="grid gap-0 divide-y rounded-xl border py-0 shadow-none ring-0 lg:grid-cols-2 lg:divide-x lg:divide-y-0">
        {endpoints.map(({ name, status, connected, Icon }) => (
          <div key={name} className="flex items-center gap-3 px-5 py-5">
            <Icon className="size-5 shrink-0 text-muted-foreground" />
            <CardTitle className="text-sm font-medium">{name}</CardTitle>
            <span className="ml-auto flex items-center gap-2 text-sm text-muted-foreground">
              <span className={`size-2 rounded-full ${connected ? 'bg-emerald-500' : 'bg-zinc-400'}`} />
              {status}
            </span>
          </div>
        ))}
      </Card>
      {operations.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          {t('登录通道', 'Login channels')}
          {operations.map((name, i) => (
            <Badge key={i} variant="outline">
              {name}
            </Badge>
          ))}
        </div>
      )}
      {value.tunnels.length > 0 && (
        <Section title={t('端口转发', 'Port forwarding')}>
          <Grid headers={[t('作业号', 'Job ID'), t('本机地址', 'Local address'), t('计算节点', 'Compute node')]}>
            {value.tunnels.map((tunnel) => (
              <TableRow key={tunnel.local_address}>
                <TableCell>
                  <Button variant="link" className="p-0" onClick={() => go({ view: 'job', id: tunnel.job_id }, 'queue')}>
                    {tunnel.job_id}
                  </Button>
                </TableCell>
                <TableCell>{tunnel.local_address}</TableCell>
                <TableCell>{tunnel.node}:{tunnel.port}</TableCell>
              </TableRow>
            ))}
          </Grid>
        </Section>
      )}
      <Section
        title={
          <>
            {t('终端会话', 'Terminal sessions')}{' '}
            <Badge variant="secondary">{t(`${terminals} 个活跃`, `${terminals} active`)}</Badge>
          </>
        }
      >
        <Grid
          headers={[
            t('会话 ID', 'Session ID'),
            t('配置', 'Profile'),
            t('作业号', 'Job ID'),
            t('退出码', 'Exit code'),
            t('状态', 'Status'),
          ]}
          empty={!shells.length ? t('暂无终端会话', 'No terminal sessions') : undefined}
        >
          {shells.map((s) => (
            <TableRow key={s.id}>
              <TableCell className="font-mono text-xs">{s.id}</TableCell>
              <TableCell>{s.profile || t('默认', 'Default')}</TableCell>
              <TableCell>
                {s.job_id ? (
                  <Button
                    size="sm"
                    variant="link"
                    className="p-0"
                    onClick={() => go({ view: 'job', id: s.job_id! }, 'queue')}
                  >
                    {s.job_id}
                  </Button>
                ) : (
                  '—'
                )}
              </TableCell>
              <TableCell>{s.exit_code ?? '—'}</TableCell>
              <TableCell>
                <Status state={s.status} />
              </TableCell>
            </TableRow>
          ))}
        </Grid>
      </Section>
      <Section
        title={
          <>
            {t('进行中的传输', 'Active transfers')} <Badge variant="secondary">{active.length}</Badge>
          </>
        }
        action={
          <Button
            size="sm"
            variant="ghost"
            className="text-muted-foreground"
            onClick={() => go({ view: 'transfers' }, 'transfers')}
          >
            {t('全部传输', 'All transfers')}
            <ArrowRight />
          </Button>
        }
      >
        <TransferTable items={active} compact />
      </Section>
    </>
  )
}

export function size(bytes: number) {
  const unit = Math.min(4, Math.floor(Math.log2(Math.max(bytes, 1)) / 10))
  return `${+(bytes / 1024 ** unit).toFixed(1)} ${['B', 'KiB', 'MiB', 'GiB', 'TiB'][unit]}`
}

export function TransferTable({ items, compact }: { items: Transfer[]; compact?: boolean }) {
  const t = useText()
  const direction = { push: t('上传', 'Upload'), pull: t('下载', 'Download'), sync: t('同步', 'Sync') }
  return (
    <Grid
      headers={[
        t('方向', 'Direction'),
        t('源文件和目标', 'Source and destination'),
        t('进度', 'Progress'),
        t('速度', 'Speed'),
        t('剩余时间', 'ETA'),
        t('状态', 'Status'),
      ]}
      empty={
        items.length
          ? undefined
          : compact
            ? t('暂无进行中的传输', 'No active transfers')
            : t('暂无传输记录', 'No transfers')
      }
    >
      {items.map((item) => {
        const [source, target] =
          item.direction === 'pull' ? [item.remote, item.local] : [item.local, item.remote]
        const percent = item.total
          ? Math.min(100, Math.floor((item.bytes / item.total) * 100))
          : item.status === 'completed'
            ? 100
            : null
        const eta = item.eta
        return (
          <TableRow key={item.id}>
            <TableCell>
              {direction[item.direction]} {item.dry_run && t('预览', 'Preview')}
              <div className="text-xs text-muted-foreground">{item.rsync ? 'rsync' : 'SFTP'}</div>
            </TableCell>
            <TableCell className="min-w-52 max-w-md wrap-anywhere whitespace-normal">
              <Collapsible>
                <CollapsibleTrigger className="group flex w-full items-center gap-2 text-left font-medium">
                  {source}
                  <ChevronDown className="size-3.5 shrink-0 group-data-[state=open]:rotate-180" />
                </CollapsibleTrigger>
                <div className="text-xs text-muted-foreground">{target}</div>
                <CollapsibleContent className="mt-2 space-y-1 text-xs">
                  <code>{item.id}</code>
                  <p>
                    {t('文件', 'Files')} {item.files} / {t('跳过', 'Skipped')} {item.skipped}
                  </p>
                  {item.preview?.length ? (
                    <pre className="max-h-48 whitespace-pre-wrap">{item.preview.join('\n')}</pre>
                  ) : null}
                  {item.preview_truncated && t('预览列表已截断', 'Preview truncated')}
                </CollapsibleContent>
              </Collapsible>
              {item.error && <p className="mt-1 text-xs text-destructive">{item.error}</p>}
            </TableCell>
            <TableCell className="min-w-36 text-xs">
              <div className="mb-1 flex justify-between gap-2">
                <span>
                  {size(item.bytes)} / {item.total || percent !== null ? size(item.total) : '—'}
                </span>
                {percent !== null && `${percent}%`}
              </div>
              <Progress value={percent} aria-label={source} />
            </TableCell>
            <TableCell>{item.speed ? `${size(item.speed)}/s` : '—'}</TableCell>
            <TableCell>
              {eta == null
                ? '—'
                : [Math.floor(eta / 3600), Math.floor(eta / 60) % 60, eta % 60]
                    .map((n) => String(n).padStart(2, '0'))
                    .join(':')}
            </TableCell>
            <TableCell>
              <Status state={item.status} />
            </TableCell>
          </TableRow>
        )
      })}
    </Grid>
  )
}
