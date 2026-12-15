import { Graph, layout, type EdgeLabel, type GraphLabel, type NodeLabel } from '@dagrejs/dagre'
import { useId, useLayoutEffect, useMemo, useRef } from 'react'
import { useIsMobile } from '@/hooks/use-mobile'
import type { Job, Navigate } from './api'
import { stateInfo, Status, useText } from './common'

export interface DependencyProps {
  source: Job | Job[]
  jobs?: Job[]
  go: Navigate
}

const maxNodes = 40
const maxEdges = 64
const width = 176
const height = 84

function arrange(source: Job | Job[], jobs: Job[] | undefined, mobile: boolean) {
  const rows = Array.isArray(source) ? source : [source]
  const graph = new Graph<GraphLabel, NodeLabel & { job?: Job }, EdgeLabel>()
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
    const extra = Number(!graph.hasNode(from)) + Number(from !== to && !graph.hasNode(to))
    if (graph.nodeCount() + extra > maxNodes || graph.edgeCount() >= maxEdges) return false
    graph.setEdge(from, to)
    return true
  }

  // Alternate sides so a long list of prerequisites cannot hide all dependents.
  let partial = false
  for (const { id, upstream = [], downstream = [] } of rows) {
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
  // Use loaded states even when the related job is on another page or filtered out.
  for (const job of jobs ?? rows) {
    if (graph.hasNode(job.id)) graph.node(job.id).job = job
  }
  const nodes = graph.nodes().sort((a, b) => {
    const dx = graph.node(a).x! - graph.node(b).x!
    const dy = graph.node(a).y! - graph.node(b).y!
    return mobile ? dy || dx : dx || dy
  })
  return { graph, nodes, partial }
}

export function DependencyGraph({ source, jobs, go }: DependencyProps) {
  const t = useText()
  const mobile = useIsMobile()
  const arrow = useId()
  const viewport = useRef<HTMLDivElement>(null)
  const { graph, nodes, partial } = useMemo(() => arrange(source, jobs, mobile), [source, jobs, mobile])
  const current = Array.isArray(source) ? undefined : source.id
  const anchor = graph.node(current ?? nodes[0])
  useLayoutEffect(() => {
    const area = viewport.current!
    area.scrollLeft = anchor.x! - area.clientWidth / 2
    area.scrollTop = anchor.y! - area.clientHeight / 2
  }, [anchor.x, anchor.y, mobile])

  const count = t(
    `${nodes.length} 个作业，${graph.edgeCount()} 条依赖`,
    `${nodes.length} ${nodes.length === 1 ? 'job' : 'jobs'}, ${graph.edgeCount()} ${graph.edgeCount() === 1 ? 'link' : 'links'}`,
  )
  const scope = current
    ? t('此作业的直接依赖', 'Direct links for this job')
    : t('本页作业的直接依赖', 'Direct links for jobs on this page')
  const unloaded = t('未加载状态', 'State not loaded')
  return (
    <div className="space-y-2">
      <div className="flex flex-wrap justify-between gap-x-3 gap-y-1 text-xs text-muted-foreground">
        <p>
          {scope} ·{' '}
          {t(
            '箭头从上游指向下游，具体条件见依赖表达式。',
            'Arrows point downstream. See dependency expressions for conditions.',
          )}
        </p>
        <span>{count}</span>
      </div>
      {partial && (
        <p role="status" className="text-sm">
          {current
            ? t('图中仅显示部分依赖。其余关联作业见下方列表。', 'Partial graph. See the lists below for more jobs.')
            : t(
                '图中仅显示部分依赖。请打开作业详情查看关联作业列表。',
                'Partial graph. Open a job to see its related jobs.',
              )}
        </p>
      )}
      <div
        ref={viewport}
        role="region"
        aria-label={scope}
        tabIndex={0}
        className="max-h-88 overflow-auto rounded-lg border bg-sidebar focus-visible:outline-2"
      >
        <svg width={graph.graph().width} height={graph.graph().height} className="mx-auto block max-w-none">
          <defs>
            <marker id={arrow} markerWidth="8" markerHeight="8" refX="8" refY="4" orient="auto">
              <path d="M0 0 L8 4 L0 8 Z" className="fill-muted-foreground" />
            </marker>
          </defs>
          <g aria-hidden="true" className="fill-none stroke-muted-foreground" strokeWidth="1.5">
            {graph.edges().map((edge) => (
              <polyline
                key={`${edge.v}:${edge.w}`}
                points={graph.edge(edge).points!.map(({ x, y }) => `${x},${y}`).join(' ')}
                markerEnd={`url(#${arrow})`}
              />
            ))}
          </g>
          {nodes.map((id) => {
            const { x, y, job } = graph.node(id)
            const upstream = graph.predecessors(id)?.join(', ')
            const downstream = graph.successors(id)?.join(', ')
            const [zh, en] = job ? stateInfo(job.state) : [unloaded, unloaded]
            const label = [
              `#${id}`,
              job?.name,
              t(zh, en),
              upstream && t(`上游 ${upstream}`, `Upstream ${upstream}`),
              downstream && t(`下游 ${downstream}`, `Downstream ${downstream}`),
            ].filter(Boolean).join(' · ')
            return (
              <foreignObject key={id} x={x! - width / 2} y={y! - height / 2} width={width} height={height}>
                <button
                  type="button"
                  title={label}
                  aria-label={label}
                  aria-current={id === current ? 'page' : undefined}
                  onClick={() => go({ view: 'job', id })}
                  className={`flex size-full flex-col justify-center gap-1 overflow-hidden rounded-lg border bg-background px-3 text-left hover:border-ring focus-visible:outline-2 focus-visible:-outline-offset-3 focus-visible:outline-ring aria-[current=page]:border-2 aria-[current=page]:border-ring ${job ? '' : 'border-dashed border-muted-foreground'}`}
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
        </svg>
      </div>
    </div>
  )
}
