import { useContext, useEffect, useRef, useState } from 'react'
import { ArrowRight, ArrowUp, Download, File, Folder, House, Link, Pencil, Upload } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { TableCell, TableRow } from '@/components/ui/table'
import {
  requestTransfer,
  type Directory,
  type Navigate,
  type Preview,
  type Query,
  type TransferIntent,
} from './api'
import { Grid, Language, useText } from './common'
import { size } from './overview'
import type { FileEditor } from './editor'

type FilesQuery = Extract<Query, { view: 'files' }>

function useTransfer(go: Navigate) {
  const t = useText()
  const language = useContext(Language)
  const [pending, setPending] = useState<TransferIntent>()
  const [error, setError] = useState<string>()
  const request = useRef<AbortController | undefined>(undefined)
  useEffect(() => () => request.current?.abort(), [])

  async function start(directory: string, intent: TransferIntent) {
    if (request.current) return
    const controller = new AbortController()
    request.current = controller
    setPending(intent)
    setError(undefined)
    try {
      const response = await requestTransfer(intent, directory, language === 'zh', controller.signal)
      if (controller.signal.aborted || response.status === 204) return
      if (response.status === 202) go({ view: 'transfers' }, 'transfers')
      else if (response.status === 409)
        setError(t('已有文件选择窗口打开。', 'A file picker is already open.'))
      else if (response.status === 403) setError(t('未获传输权限。', 'Transfer is not authorized.'))
      else if (response.status === 400)
        setError(t('无法使用此文件路径。', 'This file path cannot be used.'))
      else if (response.status === 502) setError(await response.text())
      else setError(t('无法发起传输。', 'Could not start the transfer.') + ` (HTTP ${response.status})`)
    } catch {
      if (!controller.signal.aborted) {
        setError(
          t('连接中断，请先查看文件传输记录。', 'Connection lost. Check Transfers before retrying.'),
        )
      }
    } finally {
      request.current = undefined
      setPending(undefined)
    }
  }

  return { pending, error, start }
}

export function FileBrowser({
  query,
  directory,
  go,
  replace,
}: {
  query: FilesQuery
  directory?: Directory
  go: Navigate
  replace: (query: Query) => void
}) {
  const t = useText()
  const language = useContext(Language)
  const [path, setPath] = useState(query.path)
  const { pending, error, start } = useTransfer(go)
  const disabled = !directory?.transfer_host || !!pending || path !== query.path
  const confirm = t('请在本机确认', 'Confirm on desktop')
  const current = query.path.replace(/\/+$/, '') || '/'
  const parent = current.slice(0, current.lastIndexOf('/')) || '/'
  const open = (path: string) => go({ view: 'files', path, offset: 0 })
  const dates = new Intl.DateTimeFormat(language === 'zh' ? 'zh-CN' : 'en', {
    dateStyle: 'medium',
    timeStyle: 'short',
  })
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <form
          className="flex min-w-0 grow gap-2 sm:max-w-xl"
          onSubmit={(e) => {
            e.preventDefault()
            open(path)
          }}
        >
          <Button
            type="button"
            size="icon"
            variant="outline"
            aria-label={t('主目录', 'Home directory')}
            onClick={() => open('~')}
          >
            <House />
          </Button>
          <Button
            type="button"
            size="icon"
            variant="outline"
            aria-label={t('上级目录', 'Parent directory')}
            disabled={current === '/' || current === '~'}
            onClick={() => open(parent)}
          >
            <ArrowUp />
          </Button>
          <Input
            required
            pattern="(/.*|~(/.*)?)"
            value={path}
            onChange={(e) => setPath(e.target.value)}
            autoComplete="off"
            spellCheck={false}
            aria-label={t('远端目录', 'Remote directory')}
            title={t('输入绝对路径或 ~/目录', 'Enter an absolute path or ~/folder')}
          />
          <Button
            type="submit"
            size="icon"
            variant="outline"
            aria-label={t('前往目录', 'Go to directory')}
          >
            <ArrowRight />
          </Button>
        </form>
        {directory && (
          <Button disabled={disabled} onClick={() => start(directory.path, { action: 'upload' })}>
            <Upload />
            {pending?.action === 'upload' ? confirm : t('上传文件', 'Upload file')}
          </Button>
        )}
      </div>
      {directory && (
        <>
          {error && (
            <p role="alert" className="text-sm wrap-anywhere text-destructive">
              {error}
            </p>
          )}
          {!directory.transfer_host && (
            <p className="text-xs text-muted-foreground">
              {t(
                '请开启传输权限并启动托盘',
                'Enable transfers and start the tray app.',
              )}
            </p>
          )}
          <Grid
            headers={[
              t('名称', 'Name'),
              t('大小', 'Size'),
              t('修改时间', 'Modified'),
              t('权限', 'Mode'),
              t('操作', 'Actions'),
            ]}
            empty={!directory.entries.length ? t('此页没有文件', 'No files on this page') : undefined}
          >
            {directory.entries.map((item, index) => {
              const name = <bdi className="min-w-0 wrap-anywhere whitespace-pre-wrap">{item.name}</bdi>
              if ('error' in item)
                return (
                  <TableRow key={index}>
                    <TableCell>{name}</TableCell>
                    <TableCell colSpan={4} className="text-destructive">
                      {item.error}
                    </TableCell>
                  </TableRow>
                )
              const folder = item.type === 'directory'
              const file = item.type === 'file' && !item.name.includes('\ufffd')
              const formatted = item.type === 'file' ? size(item.size) : '—'
              const Icon = folder ? Folder : item.type === 'symlink' ? Link : File
              return (
                <TableRow key={index}>
                  <TableCell className="max-w-96">
                    {(folder || file) && !item.name.includes('\ufffd') ? (
                      <Button
                        variant="link"
                        className="h-auto max-w-full justify-start p-0 text-left"
                        onClick={() =>
                          folder
                            ? open(`${current === '/' ? '' : current}/${item.name}`)
                            : go({
                                view: 'preview',
                                path: `${directory.path.replace(/\/+$/, '')}/${item.name}`,
                                offset: 0,
                              })
                        }
                      >
                        <Icon />
                        {name}
                      </Button>
                    ) : (
                      <span className="flex items-center gap-2">
                        <Icon className="size-4 shrink-0 text-muted-foreground" />
                        {name}
                      </span>
                    )}
                  </TableCell>
                  <TableCell
                    title={item.type === 'file' ? `${item.size.toLocaleString()} B` : undefined}
                  >
                    {formatted}
                  </TableCell>
                  <TableCell>{dates.format(item.mtime_ns / 1e6)}</TableCell>
                  <TableCell className="font-mono text-xs">{item.mode}</TableCell>
                  <TableCell className="w-px max-md:w-auto">
                    {file ? (
                      <Button
                        variant="ghost"
                        size="sm"
                        disabled={disabled}
                        aria-label={t(`下载 ${item.name}`, `Download ${item.name}`)}
                        onClick={() => start(directory.path, { action: 'download', name: item.name })}
                      >
                        <Download />
                        {pending?.action === 'download' && pending.name === item.name
                          ? confirm
                          : t('下载', 'Download')}
                      </Button>
                    ) : (
                      '—'
                    )}
                  </TableCell>
                </TableRow>
              )
            })}
          </Grid>
          {(directory.offset > 0 || !directory.eof) && (
            <nav
              className="flex items-center justify-end gap-3"
              aria-label={t('目录分页', 'Directory pages')}
            >
              <Button
                variant="outline"
                size="sm"
                disabled={!directory.offset}
                onClick={() => replace({ ...query, offset: Math.max(0, directory.offset - 100) })}
              >
                {t('上一页', 'Previous page')}
              </Button>
              <span className="text-sm tabular-nums">{Math.floor(directory.offset / 100) + 1}</span>
              <Button
                variant="outline"
                size="sm"
                disabled={directory.eof}
                onClick={() => replace({ ...query, offset: directory.next_offset })}
              >
                {t('下一页', 'Next page')}
              </Button>
            </nav>
          )}
        </>
      )}
    </div>
  )
}

export interface EditControls {
  status: 'closed' | 'clean' | 'dirty'
  setStatus: (status: EditControls['status']) => void
  close: () => boolean
}

function EditorLoader({ path, editor }: { path: string; editor: EditControls }) {
  const t = useText()
  const [Editor, setEditor] = useState<typeof FileEditor>()
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    import('./editor').then(
      (module) => setEditor(() => module.FileEditor),
      () => setFailed(true),
    )
  }, [])
  if (Editor) return <Editor path={path} editor={editor} />
  return (
    <div className="flex items-center justify-between gap-3">
      {failed ? (
        <p role="alert">{t('无法加载编辑器。', 'Could not load the editor.')}</p>
      ) : (
        <p role="status">{t('正在加载编辑器…', 'Loading editor…')}</p>
      )}
      <Button variant="outline" onClick={editor.close}>{t('关闭', 'Close')}</Button>
    </div>
  )
}

export function FilePreview({
  value,
  offset,
  change,
  editor,
}: {
  value: Preview
  offset: number
  change: (offset: number) => void
  editor: EditControls
}) {
  const t = useText()
  if (editor.status !== 'closed') return <EditorLoader path={value.path} editor={editor} />
  const page = value.binary ? 0 : value.page_size
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <code className="wrap-anywhere">{value.path}</code>
        <div className="flex items-center gap-3">
          <span className="text-sm text-muted-foreground">{size(value.size)}</span>
          {!value.binary && (
            <Button disabled={value.edit_blocked !== null} onClick={() => editor.setStatus('clean')}>
              <Pencil />
              {t('编辑', 'Edit')}
            </Button>
          )}
        </div>
      </div>
      {value.edit_blocked === 'size' && (
        <p className="text-sm text-muted-foreground">
          {t('超过 2 MiB，仅支持预览', 'Over 2 MiB. Preview only.')}
        </p>
      )}
      {value.edit_blocked === 'path' && (
        <p className="text-sm text-muted-foreground">
          {t('此路径不允许编辑', 'Editing is restricted at this path.')}
        </p>
      )}
      {(value.edit_blocked === 'transfer' || value.edit_blocked === 'edit') && (
        <details className="space-y-2 text-sm text-muted-foreground">
          <summary className="cursor-pointer hover:text-foreground">
            {value.edit_blocked === 'transfer'
              ? t('未开启传输权限', 'Transfers are disabled')
              : t('未开启编辑权限', 'Editing is disabled')}
          </summary>
          <p>{t('在 config.toml 的 [permissions] 下启用以下权限，然后重启 xhpc 后台服务。',
            'Enable these permissions under [permissions] in config.toml, then restart the xhpc daemon.')}</p>
          <pre className="rounded-lg bg-muted p-3">{value.edit_blocked === 'transfer' && 'transfer = true\n'}edit = true</pre>
        </details>
      )}
      {value.binary ? (
        <p>
          {t(
            '仅支持预览 UTF-8 文本，请下载查看。',
            'Only UTF-8 text can be previewed. Download to view.',
          )}
        </p>
      ) : (
        <pre
          tabIndex={0}
          className="max-h-[65vh] rounded-lg border bg-sidebar p-4 whitespace-pre-wrap wrap-anywhere"
        >
          {value.size ? value.text : t('空文件', 'Empty file')}
        </pre>
      )}
      {page > 0 && (offset > 0 || value.size > page) && (
        <nav className="flex items-center justify-end gap-3" aria-label={t('文件分页', 'File pages')}>
          <Button
            size="sm"
            variant="outline"
            disabled={!offset}
            onClick={() => change(Math.max(0, offset - page))}
          >
            {t('上一页', 'Previous page')}
          </Button>
          <span>
            {1 + Math.floor(offset / page)} / {Math.max(1, Math.ceil(value.size / page))}
          </span>
          <Button
            size="sm"
            variant="outline"
            disabled={offset + page >= value.size}
            onClick={() => change(offset + page)}
          >
            {t('下一页', 'Next page')}
          </Button>
        </nav>
      )}
    </div>
  )
}
