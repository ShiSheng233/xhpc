import { useContext, useEffect, useEffectEvent, useMemo, useRef, useState, type RefObject } from 'react'
import { isolateHistory, redo, undo } from '@codemirror/commands'
import { closeSearchPanel, openSearchPanel, searchPanelOpen } from '@codemirror/search'
import { EditorView } from '@codemirror/view'
import { Columns2, Redo2, RotateCcw, Save, Search, Undo2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { requestEdit, type RemoteText } from './api'
import { extensions, locale, phrases } from './codemirror'
import { Language, useText } from './common'
import { fileFormat, snapshot, type FileFormat, type Unchanged } from './editor-text'
import type { EditControls } from './files'

interface Session {
  view: EditorView
  saved: RemoteText
  unchanged: Unchanged
  saving: boolean
}

interface CodePane {
  host: RefObject<HTMLDivElement | null>
  format?: FileFormat
}

function usePane(file?: RemoteText, setStatus?: EditControls['setStatus']) {
  const zh = useContext(Language) === 'zh'
  const host = useRef<HTMLDivElement>(null)
  const format = useMemo(() => file && fileFormat(file.text), [file])
  const session = useRef<Session>(undefined)
  const initialLocale = useEffectEvent(() => zh)
  useEffect(() => {
    if (!file || !format) return
    const view = new EditorView({
      parent: host.current!,
      doc: format.doc,
      extensions: [
        extensions(file.path, format.doc, !setStatus, initialLocale()),
        format.extension,
        EditorView.updateListener.of(({ docChanged, state }) => {
          const current = session.current
          if (docChanged && current && !current.saving) {
            setStatus?.(current.unchanged(state) ? 'clean' : 'dirty')
          }
        }),
      ],
    })
    session.current = { view, saved: file, unchanged: snapshot(view.state), saving: false }
    if (setStatus) view.focus()
    return () => {
      session.current = undefined
      view.destroy()
    }
  }, [file, format, setStatus])
  useEffect(() => {
    const view = session.current?.view
    if (!view) return
    const searching = searchPanelOpen(view.state)
    if (searching) closeSearchPanel(view)
    view.dispatch({ effects: locale.reconfigure(phrases(zh)) })
    if (searching) openSearchPanel(view)
  }, [zh])
  return { host, session, format }
}

function Pane({ pane, title }: { pane: CodePane; title: string }) {
  const t = useText()
  const { format, host } = pane
  if (!format) return null
  return (
    <section className="min-w-0 space-y-2" aria-label={title}>
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
        <span>{title}</span>
        <span>UTF-8{format.bom && ' BOM'} · {format.label === 'mixed' ? t('混合换行', 'Mixed EOL') : format.label}</span>
      </div>
      <div ref={host} className="overflow-hidden rounded-lg border focus-within:border-ring" />
    </section>
  )
}

type Action = 'open' | 'compare' | 'reload' | 'save'

export function FileEditor({ path, editor }: { path: string; editor: EditControls }) {
  const t = useText()
  const [file, setFile] = useState<RemoteText>()
  const [remote, setRemote] = useState<RemoteText>()
  const [pending, setPending] = useState<Action>()
  const [error, setError] = useState<{ status: number; message?: string }>()
  const [conflict, setConflict] = useState(false)
  const request = useRef<AbortController>(undefined)
  const draft = usePane(file, editor.setStatus)
  const comparison = usePane(remote)
  const dirty = editor.status === 'dirty'

  async function run(action: Action) {
    if (request.current) return
    const session = draft.session.current
    const saving = action === 'save'
    if (saving && (!session || !dirty || conflict)) return
    const submitted = saving ? session?.view.state : undefined
    const controller = new AbortController()
    request.current = controller
    setPending(action)
    setError(undefined)
    try {
      if (submitted && session) {
        session.saving = true
        session.view.dispatch({ annotations: isolateHistory.of('full') })
      }
      const response = await requestEdit(
        submitted
          ? { action: 'save', ...session!.saved, text: draft.format!.serialize(submitted) }
          : { action: 'open', path: session?.saved.path ?? path },
        controller.signal,
      )
      if (!response.ok) {
        const message = response.status === 502 ? await response.text() : undefined
        if (controller.signal.aborted) return
        if (response.status === 409) setConflict(true)
        else setError({ status: response.status, message })
        return
      }
      const result: RemoteText = await response.json()
      if (controller.signal.aborted) return
      if (action === 'compare') {
        setRemote(result)
        return
      }
      if (submitted && session) {
        // Allow typing while the request runs. Only the submitted revision is now saved.
        session.saved = result
        session.unchanged = snapshot(submitted)
      } else {
        // Confirm only after a successful fetch, before replacing any part of the draft.
        if (action === 'reload' && !window.confirm(t(
          '放弃本地更改并重新加载远端文件？',
          'Discard your draft and reload the remote file?',
        ))) return
        setFile(result)
        editor.setStatus('clean')
      }
      setRemote(undefined)
      setConflict(false)
    } catch {
      if (!controller.signal.aborted) setError({ status: 0 })
    } finally {
      if (submitted && session && !controller.signal.aborted) {
        session.saving = false
        editor.setStatus(session.unchanged(session.view.state) ? 'clean' : 'dirty')
      }
      request.current = undefined
      setPending(undefined)
    }
  }

  const open = useEffectEvent(() => void run('open'))
  const save = useEffectEvent(() => void run('save'))
  useEffect(() => {
    open()
    const shortcut = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey && event.key.toLowerCase() === 's') {
        event.preventDefault()
        if (!event.repeat) save()
      }
    }
    window.addEventListener('keydown', shortcut)
    return () => {
      request.current?.abort()
      window.removeEventListener('keydown', shortcut)
    }
  }, [])

  function command(apply: (view: EditorView) => boolean) {
    const view = draft.session.current!.view
    view.focus()
    apply(view)
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <code className="wrap-anywhere">{file?.path ?? path}</code>
        <div className="flex flex-wrap items-center gap-2">
          {file && (
            <>
              <span role="status" className={dirty ? 'font-medium' : 'text-muted-foreground'}>
                {pending === 'save' ? t('正在保存…', 'Saving…')
                  : dirty ? t('未保存的更改', 'Unsaved changes') : t('已保存', 'Saved')}
              </span>
              <Button size="icon-sm" variant="ghost" aria-label={t('撤销', 'Undo')} onClick={() => command(undo)}>
                <Undo2 />
              </Button>
              <Button size="icon-sm" variant="ghost" aria-label={t('重做', 'Redo')} onClick={() => command(redo)}>
                <Redo2 />
              </Button>
              <Button size="icon-sm" variant="ghost" aria-label={t('查找', 'Find')} onClick={() => command(openSearchPanel)}>
                <Search />
              </Button>
              <Button disabled={!dirty || !!pending || conflict} onClick={() => run('save')} aria-keyshortcuts="Control+s Meta+s">
                <Save />
                {t('保存', 'Save')}
              </Button>
            </>
          )}
          <Button variant="outline" disabled={pending === 'save'} onClick={editor.close}>
            {t('关闭', 'Close')}
          </Button>
        </div>
      </div>
      {conflict && (
        <div className="flex flex-wrap items-center gap-3 rounded-lg border p-3">
          <p role="alert" className="grow text-destructive">
            {t('远端文件已更改，未覆盖。请在重新加载前复制需要保留的更改。',
              'The remote file changed. Nothing was overwritten. Copy any edits you want to keep before reloading.')}
          </p>
          <Button variant="outline" disabled={!!pending} onClick={() => run('compare')}>
            <Columns2 />
            {t('对比远端文件', 'Compare with remote')}
          </Button>
          <Button variant="outline" disabled={!!pending} onClick={() => run('reload')}>
            <RotateCcw />
            {t('重新加载', 'Reload')}
          </Button>
        </div>
      )}
      {pending && pending !== 'save' && <p role="status">{t('正在读取远端文件…', 'Reading remote file…')}</p>}
      {error && (
        <div className="flex flex-wrap items-center gap-3">
          <p role="alert" className="wrap-anywhere text-destructive">
            {error.status === 403 ? t('未获文件编辑权限。', 'File editing is not authorized.')
              : error.status === 413 ? t('只能编辑不超过 2 MiB 的文件。', 'Only files up to 2 MiB can be edited.')
              : !error.status ? t('连接中断，请检查本机服务后重试。', 'Connection lost. Check the local service and retry.')
              : error.message || `HTTP ${error.status}`}
          </p>
          {!file && <Button variant="outline" onClick={() => run('open')}>{t('重试', 'Retry')}</Button>}
        </div>
      )}
      <div className={remote ? 'grid gap-4 md:grid-cols-2' : undefined}>
        <Pane pane={draft} title={t('本地草稿', 'Your draft')} />
        <Pane pane={comparison} title={t('远端文件（只读）', 'Remote file (read-only)')} />
      </div>
    </div>
  )
}
