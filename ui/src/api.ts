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
  partition?: string
  historyPage?: number
  pageSize?: number
  scroll?: number
  graph?: { zoom: number; left: number; top: number }
  collapsed?: boolean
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
  combined?: boolean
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
  transfer_host?: string | null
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
  | { view: 'queue' | 'history'; value: Job[]; groups: string[] }
  | { view: 'job'; value: Job[] }
  | { view: 'logs'; value: LogChunk }
  | { view: 'resources'; value: Resources }
  | { view: 'transfers'; value: Transfer[] }
  | { view: 'files'; value: Directory }
  | { view: 'preview'; value: Preview }

const token = location.hash.slice(1)
const jobIds = new Intl.Collator('en', { numeric: true })
history.replaceState(0, '', '/')
history.scrollRestoration = 'manual'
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

// The dashboard token and snapshots live only for the lifetime of this document.
type Snapshot = { data: Data; updated: number }
const snapshots = new Map<string, Snapshot>()

function cached(key: string) {
  const entry = snapshots.get(key)
  return entry && Date.now() - entry.updated < 300_000 ? entry : undefined
}

function remember(key: string, entry: Snapshot) {
  const { data, updated } = entry
  // Details can contain log excerpts. Never reuse file contents or transfer authorization.
  if (data.view === 'preview' || data.view === 'job' || data.view === 'logs') return
  snapshots.delete(key)
  if (snapshots.size >= 16) snapshots.delete(snapshots.keys().next().value!)
  snapshots.set(key, data.view === 'files'
    ? { data: { view: 'files', value: { ...data.value, transfer_host: undefined } }, updated }
    : entry)
}

// Responses are JSON. Preserve references for unchanged tables and graph inputs.
function equalJson(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object') return false
  if (Array.isArray(a)) {
    return Array.isArray(b) && a.length === b.length && a.every((v, i) => equalJson(v, b[i]))
  }
  if (Array.isArray(b)) return false
  const keys = Object.keys(a)
  return keys.length === Object.keys(b).length && keys.every((key) =>
    equalJson((a as Record<string, unknown>)[key], (b as Record<string, unknown>)[key]))
}

export function useView(query: Query, auto: boolean, pause: () => void, editing: boolean) {
  // Screen is keyed by the query. Each mount owns one request and log cursor.
  const [key] = useState(() => JSON.stringify(query))
  const [snapshot, setSnapshot] = useState(() => cached(key))
  const previous = useRef(snapshot?.data)
  const [error, setError] = useState<{ status: number; message?: string }>()
  const [busy, setBusy] = useState(false)
  const [manual, setManual] = useState(false)
  const refresh = useRef<(manual?: boolean) => void>(() => {})
  const period = interval[query.view]
  const updated = snapshot?.updated
  const [stale, setStale] = useState(false)
  useEffect(() => {
    setStale(false)
    if (!updated || editing) return
    const timer = window.setTimeout(() => setStale(true), updated + period * 2000 - Date.now())
    return () => window.clearTimeout(timer)
  }, [updated, period, editing])
  const log = useRef<LogChunk | undefined>(undefined)
  const automatic = useRef(auto)
  useEffect(() => {
    if (auto && !automatic.current) refresh.current()
    automatic.current = auto
  }, [auto])
  useEffect(() => {
    if (editing || !auto || (!updated && !error) || busy) return
    const timer = window.setTimeout(() => refresh.current(), period * 1000)
    return () => window.clearTimeout(timer)
  }, [auto, busy, updated, period, editing, error])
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
      setManual(false)
    }
    async function load(manual = false) {
      if (document.hidden || request) return
      const controller = new AbortController()
      request = controller
      setBusy(true)
      setManual(manual)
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
            if (response.status === 403 || response.status === 401 || response.status === 413) {
              snapshots.clear()
              log.current = undefined
              previous.current = undefined
              setSnapshot(undefined)
            }
            setError({ status: response.status, message })
            if (response.status < 500) pause()
          }
          return
        }
        const value = await response.json()
        if (controller.signal.aborted) return
        let data: Data
        if (query.view === 'queue' || query.view === 'history') {
          value.jobs.sort((a: Job, b: Job) => jobIds.compare(b.id, a.id))
          data = { view: query.view, value: value.jobs, groups: value.groups }
        } else if (query.view === 'logs') {
          log.current = appendLog(log.current, value)
          data = { view: 'logs', value: log.current }
        } else {
          if (query.view === 'files') value.transfer_host ??= null
          data = { view: query.view, value }
        }
        if (previous.current && equalJson(previous.current, data)) data = previous.current
        previous.current = data
        const entry = { data, updated: Date.now() }
        remember(key, entry)
        setSnapshot(entry)
        setError(undefined)
      } catch {
        if (!controller.signal.aborted) {
          setError({ status: 0 })
        }
      } finally {
        if (!controller.signal.aborted) firstLoad = false
        if (request === controller) {
          request = undefined
          setBusy(false)
          setManual(false)
        }
      }
    }
    refresh.current = load
    const visibility = () => {
      if (document.hidden) stop()
      else if (automatic.current || firstLoad) void load()
    }
    const online = () => {
      if (automatic.current) void load()
    }
    void load()
    document.addEventListener('visibilitychange', visibility)
    window.addEventListener('online', online)
    window.addEventListener('pagehide', stop)
    return () => {
      stop()
      document.removeEventListener('visibilitychange', visibility)
      window.removeEventListener('online', online)
      window.removeEventListener('pagehide', stop)
    }
  }, [query, pause, editing, key])
  return { data: snapshot?.data, busy, manual, error, updated, stale, period, refresh: () => refresh.current(true) }
}
