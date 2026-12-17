import { useEffect, useRef, useState } from 'react'

export type Section = 'overview' | 'queue' | 'history' | 'resources' | 'files' | 'transfers'
export type Stream = 'stdout' | 'stderr'
export type ResourceKind = 'summary' | 'partitions' | 'nodes' | 'accounts' | 'qos' | 'quota'
export type Query =
  | { view: 'overview' | 'transfers' }
  | { view: 'history' | 'queue'; group?: string }
  | { view: 'job'; id: string }
  | { view: 'logs'; id: string; stream: Stream }
  | { view: 'resources'; kind: ResourceKind }
  | {
      view: 'files'
      path: string
      offset: number
      sort?: 'name' | 'size' | 'mtime'
      descending?: boolean
      hidden?: boolean
      search?: string
    }
  | { view: 'preview'; path: string; offset: number }
export type Page = {
  query: Query
  section: Section
  search?: string
  filter?: string
  historyPage?: number
  pageSize?: number
}
export type Navigate = (query: Query, section?: Section) => void

export interface Transfer {
  id: string
  direction: 'pull' | 'push' | 'sync'
  local: string
  remote: string
  status: string
  error?: string
  rsync: boolean
  dry_run: boolean
  bytes: number
  total: number
  speed: number
  eta?: number
  files: number
  skipped: number
  preview?: string[]
  preview_truncated: boolean
}
export interface Overview {
  login: boolean
  dtn: number
  operations: string[]
  transfers: Transfer[]
  tunnels: { job_id: string; local_address: string; node: string; port: number }[]
  shells: { id: string; status: string; job_id?: string; profile?: string; exit_code?: number }[]
}
export interface Job {
  id: string
  name?: string
  partition?: string
  duration?: string
  state: string
  reason?: string
  dependency?: string
  group?: string
  experiment?: {
    submitted_at: number
    cwd?: string
    script?: string
    resources: Record<string, string>
    dependency?: string
    revision?: string
    output_dir?: string
  }
  exit_code?: string
  upstream?: string[]
  requested_upstream?: string[]
  downstream?: string[]
  array_tasks?: string[]
  details?: {
    fields?: Record<string, string>
    source?: string
    error?: string
    warning?: string
    diagnosis?: string
    stdout?: string
    stderr?: string
    stdout_error?: string
    stderr_error?: string
    logs?: { stream: Stream; path: string; error?: string; text?: string; too_large?: boolean }[]
  }
}
export type ResourceRow = Record<
  string,
  string | number | boolean | string[] | Record<string, string | number>
>
export type Resources = Partial<Record<ResourceKind, ResourceRow[]>> & { raw: string }
export interface LogChunk {
  path: string
  text: string
  cursor: string
  reset: boolean
  eof: boolean
  waiting?: boolean
  warning?: string
  note?: 'reset' | 'trimmed'
}
export interface Directory {
  path: string
  entries: ({ name: string } & (
    | { type: 'directory' | 'file' | 'symlink' | 'other'; size: number; mtime_ns: number; mode: string }
    | { error: string }
  ))[]
  offset: number
  next_offset: number
  eof: boolean
  transfer_host: string | null
}

export type Preview = {
  path: string
  size: number
  edit_blocked: 'binary' | 'size' | 'path' | 'transfer' | 'edit' | null
} & (
  { binary: true } | { binary?: false; text: string; page_size: number }
)

export type Data =
  | { view: 'overview'; value: Overview }
  | { view: 'queue' | 'history' | 'job'; value: Job[] }
  | { view: 'logs'; value: LogChunk }
  | { view: 'resources'; value: Resources }
  | { view: 'transfers'; value: Transfer[] }
  | { view: 'files'; value: Directory }
  | { view: 'preview'; value: Preview }

const token = location.hash.slice(1)
const jobIds = new Intl.Collator('en', { numeric: true })
history.replaceState(0, '', '/')
const interval = {
  overview: 5,
  queue: 15,
  history: 60,
  job: 15,
  logs: 5,
  resources: 60,
  transfers: 3,
  files: 60,
  preview: 60,
}

export interface Cluster {
  campus: string
  login_host: string
  transfer_host: string
}

function fetchView(payload: string, signal: AbortSignal) {
  return fetch('/view', {
    headers: { Authorization: `Bearer ${token}`, 'X-Xhpc-View': payload },
    signal: AbortSignal.any([signal, AbortSignal.timeout(45000)]),
    redirect: 'error',
    credentials: 'omit',
  })
}

export function requestReport(view: 'usage' | 'why', id: string, signal: AbortSignal) {
  return fetchView(JSON.stringify({ view, id }), signal)
}

export function useCluster() {
  const [cluster, setCluster] = useState<Cluster>()
  useEffect(() => {
    if (!/^[a-f0-9]{32}$/.test(token)) return
    const controller = new AbortController()
    void fetchView(JSON.stringify({ view: 'cluster' }), controller.signal)
      .then(async response => response.ok ? response.json() : undefined)
      .then(setCluster, () => setCluster(undefined))
    return () => controller.abort()
  }, [])
  return cluster
}

export type TransferIntent = { action: 'upload' } | { action: 'download'; name: string }

export function requestTransfer(
  intent: TransferIntent,
  directory: string,
  chinese: boolean,
  signal: AbortSignal,
) {
  return post('/transfer', { ...intent, directory, chinese }, signal)
}

export interface RemoteText {
  path: string
  version: string
  text: string
}

export function requestEdit(
  intent: { action: 'open'; path: string } | ({ action: 'save' } & RemoteText),
  signal: AbortSignal,
) {
  return post('/edit', intent, AbortSignal.any([signal, AbortSignal.timeout(45000)]))
}

function post(url: string, body: unknown, signal: AbortSignal) {
  return fetch(url, {
    method: 'POST',
    headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
    signal,
    redirect: 'error',
    credentials: 'omit',
  })
}

function appendLog(previous: LogChunk | undefined, chunk: LogChunk): LogChunk {
  const limit = 512 * 1024
  const text = chunk.reset || !previous ? chunk.text : previous.text + chunk.text
  const note = text.length > limit ? 'trimmed' : chunk.reset ? 'reset' : previous?.note
  return { ...chunk, text: text.slice(-limit), note }
}

export function useView(query: Query, auto: boolean, pause: () => void, editing: boolean) {
  const [data, setData] = useState<Data>()
  const [error, setError] = useState<{ status: number; message?: string }>()
  const [busy, setBusy] = useState(false)
  const [updated, setUpdated] = useState<number>()
  const refresh = useRef<(manual?: boolean) => void>(() => {})
  const period = interval[query.view]
  // Each page owns a single request and cursor. Navigation unmounts the page.
  const log = useRef<LogChunk | undefined>(undefined)
  const automatic = useRef(auto)
  useEffect(() => {
    if (auto && !automatic.current) refresh.current()
    automatic.current = auto
  }, [auto])
  useEffect(() => {
    if (editing || !auto || !updated || busy) return
    const timer = window.setTimeout(() => refresh.current(), period * 1000)
    return () => window.clearTimeout(timer)
  }, [auto, busy, updated, period, editing])
  useEffect(() => {
    if (editing) return
    if (!/^[a-f0-9]{32}$/.test(token)) {
      setError({ status: 403 })
      pause()
      return
    }
    let firstLoad = true
    let request: AbortController | undefined
    const stop = () => {
      request?.abort()
      request = undefined
      setBusy(false)
    }
    async function load(manual = false) {
      if (document.hidden || request) return
      const controller = new AbortController()
      request = controller
      setBusy(true)
      // Headers are ASCII only. Keep even Unicode group names out of URLs.
      const fresh = manual && query.view === 'resources'
      const payload = JSON.stringify({ ...query, cursor: log.current?.cursor, refresh: fresh || undefined }).replace(
        /[^\x20-\x7e]/g,
        (c) => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
      )
      try {
        const response = await fetchView(payload, controller.signal)
        if (!response.ok) {
          const message = response.status === 502 ? await response.text() : undefined
          if (!controller.signal.aborted) {
            if (response.status === 413) {
              log.current = undefined
              setData(undefined)
              setUpdated(undefined)
            }
            setError({ status: response.status, message })
            pause()
          }
          return
        }
        const value = await response.json()
        if (controller.signal.aborted) return
        if (query.view === 'queue' || query.view === 'history') {
          value.sort((a: Job, b: Job) => jobIds.compare(b.id, a.id))
        }
        if (query.view === 'logs') {
          log.current = appendLog(log.current, value)
          setData({ view: 'logs', value: log.current })
        } else setData({ view: query.view, value })
        setUpdated(Date.now())
        setError(undefined)
      } catch {
        if (!controller.signal.aborted) {
          setError({ status: 0 })
          pause()
        }
      } finally {
        if (!controller.signal.aborted) firstLoad = false
        if (request === controller) {
          request = undefined
          setBusy(false)
        }
      }
    }
    refresh.current = load
    const visibility = () => {
      if (document.hidden) stop()
      else if (automatic.current || firstLoad) void load()
    }
    void load()
    document.addEventListener('visibilitychange', visibility)
    window.addEventListener('pagehide', stop)
    return () => {
      stop()
      document.removeEventListener('visibilitychange', visibility)
      window.removeEventListener('pagehide', stop)
    }
  }, [query, pause, editing])
  return { data, busy, error, updated, period, refresh: () => refresh.current(true) }
}
