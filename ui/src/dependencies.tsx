import { Graph, layout, type EdgeLabel, type GraphLabel, type NodeLabel } from '@dagrejs/dagre'
import { CircleAlert, X } from 'lucide-react'
import { useId, useMemo, useState } from 'react'
import { Button } from '@/components/ui/button'
import { useIsMobile } from '@/hooks/use-mobile'
import type { Job, Navigate, Page } from './api'
import { stateInfo, Status, useText } from './common'
import { DependencyViewport } from './dependency-viewport'

export interface DependencyProps {
  source: Job | Job[]
  jobs?: Job[]
  complete?: boolean
  page?: Page
  go: Navigate
}

const maxNodes = 40
const maxEdges = 64
const width = 176
const height = 84

function arrange(source: Job | Job[], mobile: boolean, complete: boolean) {
  const rows = Array.isArray(source) ? source : [source]
  const graph = new Graph<GraphLabel, NodeLabel, EdgeLabel>()
    .setGraph({
      rankdir: mobile ? 'TB' : 'LR',
      nodesep: 16,
      ranksep: 48,
      marginx: 16,
      marginy: 16,
    })
    .setDefaultNodeLabel(() => ({ width, height }))
    .setDefaultEdgeLabel(() => ({}))

  function connect(from: string, to: string) {
    if (graph.hasEdge(from, to)) return true
    if (!complete) {
      const extra = Number(!graph.hasNode(from)) + Number(from !== to && !graph.hasNode(to))
      if (graph.nodeCount() + extra > maxNodes || graph.edgeCount() >= maxEdges) return false
    }
    graph.setEdge(from, to)
    return true
  }

  // Alternate sides so a long list of prerequisites cannot hide all dependents.
  let partial = false
  for (const { id, upstream: live = [], requested_upstream, downstream = [] } of rows) {
    if (complete) graph.setNode(id)
    const upstream = requested_upstream ? live.concat(requested_upstream) : live
    for (let i = 0; i < upstream.length || i < downstream.length; i++) {
      if (
        (i < upstream.length && !connect(upstream[i], id)) ||
        (i < downstream.length && !connect(id, downstream[i]))
      ) {
        partial = true
        break
      }
    }
    if (partial) break
  }
  layout(graph)
  const nodes = graph.nodes().sort((a, b) => {
    const dx = graph.node(a).x! - graph.node(b).x!
    const dy = graph.node(a).y! - graph.node(b).y!
    return mobile ? dy || dx : dx || dy
  })
  const links = graph.edges().map((edge) => ({
    from: edge.v,
    to: edge.w,
    points: graph.edge(edge).points!.map(({ x, y }) => `${x},${y}`).join(' '),
  }))
  return { graph, nodes, links, partial }
}

// Set iteration visits newly added jobs once, including in diamonds and cycles.
function trace(graph: Graph<GraphLabel, NodeLabel, EdgeLabel>, id: string, upstream: boolean) {
  const seen = new Set([id])
  for (const job of seen) {
    const next = upstream ? graph.predecessors(job) : graph.successors(job)
    for (const other of next ?? []) seen.add(other)
  }
  return seen
}

export function DependencyGraph({ source, jobs, go, page, complete = false }: DependencyProps) {
  const mobile = useIsMobile()
  const t = useText()
  const arrow = useId()
  const [hovered, setHovered] = useState<string>()
  const [focused, setFocused] = useState<string>()
  const [selected, setSelected] = useState<string>()
  // Polls replace the job objects. Only the ordered IDs and dependency lists affect Dagre.
  const topology = useMemo(
    () => JSON.stringify(source, ['id', 'upstream', 'requested_upstream', 'downstream']),
    [source],
  )
  const { graph, nodes, links, partial } = useMemo(
    () => arrange(source, mobile, complete),
    [topology, mobile, complete],
  )
  const current = Array.isArray(source) ? undefined : source.id
  const unloaded = t('未加载状态', 'State not loaded')
  const { cards, failures } = useMemo(() => {
    // Include known states from outside the active page or filter.
    const loaded = new Map<string, Job>()
    for (const job of jobs ?? (Array.isArray(source) ? source : [source])) {
      if (graph.hasNode(job.id)) loaded.set(job.id, job)
    }
    const failures: string[] = []
    const cards = nodes.map((id) => {
      const job = loaded.get(id)
      const [zh, en, tone] = job ? stateInfo(job.state) : [unloaded, unloaded]
      const failed = tone === 'failed'
      if (failed) failures.push(id)
      const upstream = graph.predecessors(id)?.join(', ')
      const downstream = graph.successors(id)?.join(', ')
      const label = [
        `#${id}`,
        job?.name,
        t(zh, en),
        upstream && t(`上游 ${upstream}`, `Upstream ${upstream}`),
        downstream && t(`下游 ${downstream}`, `Downstream ${downstream}`),
      ].filter(Boolean).join(t('，', ', '))
      return { id, job, failed, label, node: graph.node(id) }
    })
    return { cards, failures }
  }, [graph, nodes, jobs, source, unloaded])

  const index = selected ? failures.indexOf(selected) : -1
  const pinned = index >= 0 ? selected : undefined
  const active = [hovered, focused, pinned].find((id) => id && graph.hasNode(id))
  const impact = useMemo(() => pinned ? trace(graph, pinned, false) : undefined, [graph, pinned])
  const upstream = useMemo(() => active ? trace(graph, active, true) : undefined, [graph, active])
  const downstream = useMemo(
    () => active && active !== pinned ? trace(graph, active, false) : impact,
    [graph, active, pinned, impact],
  )
  const jump = index >= 0 && failures.length > 1
    ? t('下一个失败作业', 'Next failed job')
    : t('定位失败作业', 'Jump to failed job')
  const clear = t('取消高亮', 'Clear highlight')

  const count = t(
    `${nodes.length} 个作业，${graph.edgeCount()} 条依赖`,
    `${nodes.length} ${nodes.length === 1 ? 'job' : 'jobs'}, ${graph.edgeCount()} ${graph.edgeCount() === 1 ? 'link' : 'links'}`,
  )
  const scope = current
    ? t('直接依赖', 'Direct dependencies')
    : complete
      ? t('全部关联作业', 'All related jobs')
      : t('本页作业', 'Jobs on this page')
  return (
    <DependencyViewport
      graph={graph}
      anchor={current ?? nodes[0]}
      page={page}
      scope={scope}
      count={count}
      partial={partial}
      actions={(locate) => failures.length > 0 && (
        <div className="flex flex-wrap items-center gap-1 text-xs">
          <Button
            variant="destructive"
            size="sm"
            title={jump}
            aria-label={`${jump} (${failures.length})`}
            onClick={() => {
              const id = failures[(index + 1) % failures.length]
              setSelected(id)
              locate(id)
            }}
          >
            <CircleAlert />
            {t('失败', 'Failed')} {pinned && `${index + 1}/`}{failures.length}
          </Button>
          {impact && (
            <>
              <span role="status" className="text-muted-foreground">
                #{pinned} <span className="ml-1">{t(`下游 ${impact.size - 1}`, `${impact.size - 1} downstream`)}</span>
              </span>
              <Button size="icon-sm" variant="ghost" title={clear} aria-label={clear} onClick={() => setSelected(undefined)}>
                <X />
              </Button>
            </>
          )}
        </div>
      )}
    >
      <defs>
        <marker id={arrow} markerWidth="8" markerHeight="8" refX="8" refY="4" orient="auto">
          <path d="M0 0 L8 4 L0 8 Z" className="fill-muted-foreground supports-[fill:context-stroke]:fill-[context-stroke]" />
        </marker>
      </defs>
      <g aria-hidden="true" className="fill-none stroke-muted-foreground" strokeWidth="1.5">
        {links.map(({ from, to, points }) => {
          const before = upstream?.has(from) && upstream.has(to)
          const after = downstream?.has(from) && downstream.has(to)
          return (
            <polyline
              key={`${from}:${to}`}
              points={points}
              markerEnd={`url(#${arrow})`}
              strokeWidth={before || after ? 2 : undefined}
              className={after && active === pinned ? 'stroke-destructive' : before || after ? 'stroke-ring' : active ? 'opacity-20' : ''}
            />
          )
        })}
      </g>
      {cards.map(({ id, job, failed, label, node }) => {
        const before = upstream?.has(id)
        const after = downstream?.has(id)
        const border = failed || (after && active === pinned)
          ? 'border-destructive'
          : before || after || current === id ? 'border-ring' : job ? '' : 'border-muted-foreground'
        return (
          <foreignObject
            key={id}
            x={node.x! - width / 2}
            y={node.y! - height / 2}
            width={width}
            height={height}
            opacity={active && !before && !after ? 0.35 : 1}
          >
            <button
              type="button"
              title={label}
              aria-label={label}
              aria-current={id === current ? 'page' : undefined}
              onMouseEnter={() => setHovered(id)}
              onMouseLeave={() => setHovered(undefined)}
              onFocus={() => {
                setHovered(undefined)
                setFocused(id)
              }}
              onBlur={() => setFocused(undefined)}
              onClick={() => go({ view: 'job', id })}
              className={`flex size-full flex-col justify-center gap-1 overflow-hidden rounded-lg border bg-background px-3 text-left focus-visible:outline-2 focus-visible:-outline-offset-3 focus-visible:outline-ring ${border} ${id === active || id === current ? 'border-2' : ''} ${job ? '' : 'border-dashed'}`}
            >
              <span className="w-full truncate font-mono text-sm font-semibold">#{id}</span>
              {job?.name && <span className="w-full truncate text-xs">{job.name}</span>}
              {job ? (
                <Status state={job.state} />
              ) : (
                <span className="text-xs text-muted-foreground">{unloaded}</span>
              )}
            </button>
          </foreignObject>
        )
      })}
    </DependencyViewport>
  )
}
