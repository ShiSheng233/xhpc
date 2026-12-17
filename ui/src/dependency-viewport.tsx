import type { EdgeLabel, Graph, GraphLabel, NodeLabel, Point } from '@dagrejs/dagre'
import { Maximize, Minimize, Minus, Plus, Scan } from 'lucide-react'
import { Dialog } from 'radix-ui'
import { useEffectEvent, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { Button } from '@/components/ui/button'
import type { Page } from './api'
import { useText } from './common'

type Diagram = Graph<GraphLabel, NodeLabel, EdgeLabel>
type View = Point & { graph: Diagram }

// Keep the closest surviving job in the same place when Dagre moves the ranks.
function reposition(view: View, graph: Diagram, anchor: string): Point {
  let nearest: string | undefined
  let distance = Infinity
  for (const id of view.graph.nodes()) {
    if (!graph.hasNode(id)) continue
    const { x, y } = view.graph.node(id)
    const d = (x! - view.x) ** 2 + (y! - view.y) ** 2
    if (d < distance) {
      nearest = id
      distance = d
    }
  }
  const node = graph.node(nearest ?? anchor)
  if (!nearest) return { x: node.x!, y: node.y! }
  const previous = view.graph.node(nearest)
  return { x: node.x! + view.x - previous.x!, y: node.y! + view.y - previous.y! }
}

export function DependencyViewport({ graph, anchor, page, scope, count, partial, actions, children }: {
  graph: Diagram
  anchor: string
  page?: Page
  scope: string
  count: string
  partial: boolean
  actions: (locate: (id: string) => void) => ReactNode
  children: ReactNode
}) {
  const t = useText()
  const viewport = useRef<HTMLDivElement>(null)
  const toggle = useRef<HTMLButtonElement>(null)
  const view = useRef<View | null>(null)
  const drag = useRef<Point | null>(null)
  const [zoom, setZoom] = useState(page?.graph?.zoom ?? 1)
  const [full, setFull] = useState(false)
  const width = graph.graph().width!
  const height = graph.graph().height!

  function remember() {
    const { scrollLeft: left, scrollTop: top, clientWidth, clientHeight } = viewport.current!
    if (page) page.graph = { zoom, left, top }
    view.current = {
      graph,
      x: (left + Math.min(clientWidth, width * zoom) / 2) / zoom,
      y: (top + Math.min(clientHeight, height * zoom) / 2) / zoom,
    }
  }

  function center({ x, y }: Point) {
    const area = viewport.current!
    area.scrollLeft = x * zoom - area.clientWidth / 2
    area.scrollTop = y * zoom - area.clientHeight / 2
    remember()
  }

  useLayoutEffect(() => {
    const previous = view.current
    if (!previous && page?.graph) {
      viewport.current!.scrollLeft = page.graph.left
      viewport.current!.scrollTop = page.graph.top
      remember()
    } else if (previous && previous.graph !== graph) {
      center(reposition(previous, graph, anchor))
    } else {
      const node = graph.node(anchor)
      center(previous ?? { x: node.x!, y: node.y! })
    }
  }, [graph, anchor, zoom, full, page])

  function locate(id: string) {
    const node = graph.node(id)
    const target = { x: node.x!, y: node.y! }
    if (zoom >= 1) center(target)
    else {
      view.current = { graph, ...target }
      setZoom(1)
    }
  }

  function fit() {
    const area = viewport.current!
    return Math.min(area.clientWidth / width, area.clientHeight / height, 1)
  }

  function scale(value: number, pointer?: { clientX: number; clientY: number }) {
    // A complete experiment can be arbitrarily large. Always allow fitting it.
    const next = Math.max(Math.min(0.1, fit()), Math.min(4, value))
    if (next === zoom) return
    remember()
    if (pointer) {
      const rect = viewport.current!.getBoundingClientRect()
      const shift = 1 / zoom - 1 / next
      view.current!.x += (pointer.clientX - rect.left - rect.width / 2) * shift
      view.current!.y += (pointer.clientY - rect.top - rect.height / 2) * shift
    }
    setZoom(next)
  }

  const wheel = useEffectEvent((event: WheelEvent) => {
    if (!event.deltaY) return
    event.preventDefault()
    const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? viewport.current!.clientHeight : 1
    scale(zoom * Math.exp(-event.deltaY * unit * (event.ctrlKey ? 0.01 : 0.002)), event)
  })
  const pinch = useEffectEvent((value: number, event: MouseEvent) => scale(zoom * value, event))
  useLayoutEffect(() => {
    const area = viewport.current!
    // Chromium and Firefox deliver trackpad pinch as Ctrl+wheel, Safari uses gesture events.
    let last = 1
    function gesture(event: Event) {
      event.preventDefault()
      const e = event as MouseEvent & { scale: number }
      if (event.type === 'gesturechange') pinch(e.scale / last, e)
      last = e.scale
    }
    area.addEventListener('wheel', wheel, { passive: false })
    area.addEventListener('gesturestart', gesture)
    area.addEventListener('gesturechange', gesture)
    return () => {
      area.removeEventListener('wheel', wheel)
      area.removeEventListener('gesturestart', gesture)
      area.removeEventListener('gesturechange', gesture)
    }
  }, [full])

  const reset = t('重置为 100%', 'Reset to 100%')
  const fitLabel = t('适应窗口', 'Fit to viewport')
  const fullscreen = full ? t('退出全屏', 'Exit full screen') : t('全屏', 'Full screen')
  const content = (
    <div className={full ? 'flex h-full flex-col gap-2' : 'space-y-2'}>
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
        <span className="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
          <span>{scope}</span><span>{count}</span>
        </span>
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          {actions(locate)}
          <div className="flex items-center rounded-lg border">
            <Button variant="ghost" size="icon" aria-label={t('缩小', 'Zoom out')} onClick={() => scale(zoom / 1.25)}>
              <Minus />
            </Button>
            <Button variant="ghost" size="sm" className="w-14" title={reset} aria-label={reset} onClick={() => scale(1)}>
              {zoom < 0.01 ? '<1' : Math.round(zoom * 100)}%
            </Button>
            <Button variant="ghost" size="icon" aria-label={t('放大', 'Zoom in')} disabled={zoom >= 4} onClick={() => scale(zoom * 1.25)}>
              <Plus />
            </Button>
            <Button variant="ghost" size="icon" title={fitLabel} aria-label={fitLabel} onClick={() => scale(fit())}>
              <Scan />
            </Button>
            <Button ref={toggle} variant="ghost" size="icon" title={fullscreen} aria-label={fullscreen} onClick={() => setFull(!full)}>
              {full ? <Minimize /> : <Maximize />}
            </Button>
          </div>
        </div>
      </div>
      {partial && <p role="status" className="text-sm">{t('仅显示部分依赖', 'Only some dependencies are shown.')}</p>}
      <div
        ref={viewport}
        role="region"
        aria-label={scope}
        tabIndex={0}
        className="flex min-h-0 flex-1 cursor-grab overflow-auto rounded-lg border bg-sidebar select-none [overflow-anchor:none] focus-visible:outline-2 active:cursor-grabbing"
        style={full ? undefined : { height: `clamp(10rem, ${height + 2}px, 22rem)` }}
        onScroll={remember}
        onPointerDown={(e) => {
          if (e.pointerType !== 'mouse' || e.button !== 0 || (e.target as Element).closest('button')) return
          e.currentTarget.setPointerCapture(e.pointerId)
          drag.current = { x: e.clientX + e.currentTarget.scrollLeft, y: e.clientY + e.currentTarget.scrollTop }
        }}
        onPointerMove={(e) => {
          if (!drag.current || !e.currentTarget.hasPointerCapture(e.pointerId)) return
          e.currentTarget.scrollLeft = drag.current.x - e.clientX
          e.currentTarget.scrollTop = drag.current.y - e.clientY
        }}
        onLostPointerCapture={() => { drag.current = null }}
      >
        <svg
          className="m-auto block max-w-none shrink-0"
          width={width * zoom}
          height={height * zoom}
          viewBox={`0 0 ${width} ${height}`}
        >
          {children}
        </svg>
      </div>
    </div>
  )

  if (!full) return content
  return (
    <Dialog.Root open onOpenChange={setFull}>
      <Dialog.Portal container={document.body}>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-background" />
        <Dialog.Content
          aria-describedby={undefined}
          className="fixed inset-0 z-50 bg-background p-3 sm:p-5"
          onOpenAutoFocus={(e) => {
            e.preventDefault()
            toggle.current?.focus()
          }}
          onCloseAutoFocus={(e) => {
            e.preventDefault()
            toggle.current?.focus()
          }}
        >
          <Dialog.Title className="sr-only">{t('作业依赖图', 'Job dependencies')}</Dialog.Title>
          {content}
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  )
}
