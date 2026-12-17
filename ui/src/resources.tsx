import { useState } from 'react'
import { ChevronDown } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { TableCell, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Section, Grid, SchoolLink, useText } from './common'
import type { Resources, ResourceKind, ResourceRow } from './api'

function cell(row: ResourceRow, key: string, defaultLabel: string) {
  const value = row[key]
  if (key === 'name' && row.default) return `${value} (${defaultLabel})`
  if (Array.isArray(value)) return value.join(', ')
  if (value && typeof value === 'object') {
    const fields =
      key === 'cpus' || key === 'nodes'
        ? ['allocated', 'idle', 'other', 'total']
        : ['used', 'quota', 'limit']
    return fields.map((field) => value[field] ?? '—').join(' / ')
  }
  return value == null || value === '' ? '—' : String(value)
}

export function ResourcesPanel({
  kind,
  change,
  value,
}: {
  kind: ResourceKind
  change: (kind: ResourceKind) => void
  value?: Resources
}) {
  const t = useText()
  const [search, setSearch] = useState('')
  const categories = {
    summary: t('概况', 'Summary'),
    partitions: t('分区', 'Partitions'),
    nodes: t('节点', 'Nodes'),
    qos: 'QoS',
    accounts: t('账户', 'Accounts'),
    quota: t('存储配额', 'Storage quota'),
  }
  const count = t('已分配 / 空闲 / 其他 / 总计', 'allocated / idle / other / total')
  const quota = t('已用 / 配额 / 硬限制', 'used / quota / limit')
  const columns = {
    partitions: {
      name: t('分区', 'Partition'),
      availability: t('状态', 'Availability'),
      time_limit: t('时限', 'Time limit'),
      nodes: `${categories.nodes} (${count})`,
      nodelist: t('节点列表', 'Node list'),
    },
    nodes: {
      name: t('节点', 'Node'),
      partition: t('分区', 'Partition'),
      state: t('状态', 'State'),
      cpus: `CPU (${count})`,
      memory_mb: t('内存 MB', 'Memory MB'),
      gres: 'GRES',
      reason: t('原因', 'Reason'),
    },
    accounts: { name: t('账户', 'Account'), user: t('用户', 'User'), qos: t('可用 QoS', 'Allowed QoS') },
    qos: {
      name: t('名称', 'Name'),
      max_wall: t('时限', 'Time limit'),
      max_tres_per_user: t('每用户资源上限', 'Resources per user'),
      max_jobs_per_user: t('作业上限', 'Job limit'),
      max_submit_per_user: t('提交上限', 'Submission limit'),
    },
    quota: {
      filesystem: t('文件系统', 'Filesystem'),
      fileset: t('文件集', 'Fileset'),
      type: t('类型', 'Type'),
      blocks: `${t('存储块', 'Blocks')} (${quota})`,
      files: `${t('文件数', 'Files')} (${quota})`,
      remarks: t('备注', 'Remarks'),
    },
  }
  const keyword = search.trim().toLowerCase()
  const tables = (Object.keys(columns) as (keyof typeof columns)[]).filter((key) => value?.[key]?.length)
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <Tabs
          className="max-w-full"
          value={kind}
          onValueChange={(value) => change(value as ResourceKind)}
        >
          <TabsList
            className="max-w-full flex-wrap group-data-horizontal/tabs:h-auto"
            aria-label={t('资源类型', 'Resource type')}
          >
            {Object.entries(categories).map(([key, name]) => (
              <TabsTrigger className="h-7 after:hidden" key={key} value={key}>
                {name}
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
        <div className="flex min-w-0 flex-wrap items-center gap-2 sm:flex-nowrap">
          <Input
            className="sm:w-52"
            type="search"
            value={search}
            placeholder={t('筛选资源表格', 'Filter resources')}
            aria-label={t('筛选资源表格', 'Filter resources')}
            onChange={(event) => setSearch(event.target.value)}
          />
          <SchoolLink path="grafana/d/fb5fb1b6-1c62-4edd-a62a-f90aea0f940f/for-hpc-ai-agent?orgId=1">
            {t('公共资源监控', 'Public resources')} (Grafana)
          </SchoolLink>
        </div>
      </div>
      {value && !tables.length && (
        <p className="text-muted-foreground">{t('暂无资源记录', 'No resource records')}</p>
      )}
      {tables.map((key) => {
        const source = value![key]!
        const fields = Object.keys(columns[key])
        const rows = source
          .map((row) => fields.map((field) => cell(row, field, t('默认', 'default'))))
          .filter((row) => !keyword || row.join(' ').toLowerCase().includes(keyword))
        return (
          <Section
            key={key}
            title={categories[key]}
            action={
              <span className="text-xs text-muted-foreground">
                {keyword && `${rows.length} / `}
                {source.length}
              </span>
            }
          >
            <Grid
              headers={Object.values(columns[key])}
              empty={!rows.length ? t('没有匹配的资源', 'No matching resources') : undefined}
            >
              {rows.map((row, i) => (
                <TableRow key={i}>
                  {row.map((text, j) => (
                    <TableCell key={j} className="max-w-80 wrap-anywhere whitespace-normal">
                      {text}
                    </TableCell>
                  ))}
                </TableRow>
              ))}
            </Grid>
          </Section>
        )
      })}
      {value?.raw && (
        <Collapsible>
          <CollapsibleTrigger asChild>
            <Button variant="outline" className="group">
              {t('原始输出', 'Raw output')}
              <ChevronDown className="group-data-[state=open]:rotate-180" />
            </Button>
          </CollapsibleTrigger>
          <CollapsibleContent>
            <pre className="mt-3 max-h-96 rounded-lg border p-4">{value.raw}</pre>
          </CollapsibleContent>
        </Collapsible>
      )}
    </>
  )
}
