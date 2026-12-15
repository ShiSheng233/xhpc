import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands'
import { json } from '@codemirror/lang-json'
import { python } from '@codemirror/lang-python'
import { yaml } from '@codemirror/lang-yaml'
import { bracketMatching, HighlightStyle, StreamLanguage, syntaxHighlighting } from '@codemirror/language'
import { c, cpp } from '@codemirror/legacy-modes/mode/clike'
import { fortran } from '@codemirror/legacy-modes/mode/fortran'
import { javascript, typescript } from '@codemirror/legacy-modes/mode/javascript'
import { r } from '@codemirror/legacy-modes/mode/r'
import { shell } from '@codemirror/legacy-modes/mode/shell'
import { toml } from '@codemirror/legacy-modes/mode/toml'
import { search, searchKeymap } from '@codemirror/search'
import { Compartment, EditorState } from '@codemirror/state'
import { EditorView, highlightActiveLineGutter, highlightSpecialChars, keymap, lineNumbers } from '@codemirror/view'
import { tags } from '@lezer/highlight'

function syntax(path: string, doc: string) {
  const name = path.slice(path.lastIndexOf('/') + 1).toLowerCase()
  const header = doc.slice(0, 256)
  if (/\.py[wi]?$/.test(name) || /^#!.*\bpython[\d.]*\b/.test(header)) return python()
  if (/\.(sh|bash|zsh|ksh|slurm|sbatch|pbs)$|^\.(bashrc|bash_profile|profile|zshrc)$/.test(name) ||
      /^#!.*\b(ba|z|k|da)?sh\b|^#SBATCH\b/.test(header)) return StreamLanguage.define(shell)
  if (/\.(json|jsonl|ipynb)$/.test(name)) return json()
  if (/\.ya?ml$/.test(name)) return yaml()
  if (name.endsWith('.toml')) return StreamLanguage.define(toml)
  if (name.endsWith('.c')) return StreamLanguage.define(c)
  if (/\.(cc|cpp|cxx|h|hh|hpp|cu|cuh)$/.test(name)) return StreamLanguage.define(cpp)
  if (/\.(f|f77|f90|f95|f03|f08|for)$/.test(name)) return StreamLanguage.define(fortran)
  if (name.endsWith('.r')) return StreamLanguage.define(r)
  if (/\.[cm]?js$/.test(name)) return StreamLanguage.define(javascript)
  if (/\.[cm]?ts$/.test(name)) return StreamLanguage.define(typescript)
  return []
}

const chinese = {
  Find: '查找', Replace: '替换', next: '下一个', previous: '上一个', all: '全选',
  'match case': '区分大小写', regexp: '正则表达式', 'by word': '全词匹配',
  replace: '替换', 'replace all': '全部替换', close: '关闭', 'Go to line': '跳转到行', go: '跳转',
  'current match': '当前匹配', 'on line': '所在行', 'Control character': '控制字符',
  'replaced match on line $': '已替换第 $ 行的匹配项', 'replaced $ matches': '已替换 $ 个匹配项',
}
export const locale = new Compartment()
export const phrases = (zh: boolean) => EditorState.phrases.of(zh ? chinese : {})

const theme = EditorView.theme({
  '&': { height: '60vh', color: 'var(--foreground)', backgroundColor: 'var(--background)' },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': { fontFamily: 'var(--font-mono)', fontSize: '13px', lineHeight: '1.6' },
  '.cm-content': { caretColor: 'var(--foreground)' },
  '.cm-gutters, .cm-panels': {
    backgroundColor: 'var(--sidebar)', color: 'var(--quiet)', borderColor: 'var(--border)',
  },
  '.cm-activeLineGutter': { color: 'var(--foreground)', backgroundColor: 'var(--muted)' },
  '.cm-button, .cm-textfield': {
    background: 'var(--background)', color: 'var(--foreground)', border: '1px solid var(--border)',
    borderRadius: '4px', padding: '2px 6px',
  },
  '.cm-button:hover': { background: 'var(--muted)' },
  '.cm-searchMatch': { backgroundColor: 'light-dark(#fef08a, #854d0e)' },
  '.cm-searchMatch.cm-searchMatch-selected': { backgroundColor: 'light-dark(#fdba74, #9a3412)' },
})

const colors = HighlightStyle.define([
  { tag: tags.comment, color: 'var(--quiet)', fontStyle: 'italic' },
  { tag: [tags.keyword, tags.meta, tags.operatorKeyword], color: 'light-dark(#9333a9, #e9a8f5)' },
  { tag: [tags.string, tags.regexp, tags.special(tags.string)], color: 'light-dark(#047857, #86efac)' },
  { tag: [tags.number, tags.bool, tags.null, tags.atom], color: 'light-dark(#b45309, #fdba74)' },
  { tag: [tags.propertyName, tags.function(tags.variableName), tags.definition(tags.variableName),
    tags.typeName, tags.className, tags.standard(tags.variableName)], color: 'light-dark(#1d4ed8, #93c5fd)' },
  { tag: tags.invalid, color: 'var(--danger)' },
])

export function extensions(path: string, doc: string, readOnly: boolean, zh: boolean) {
  const nonce = document.querySelector<HTMLMetaElement>('meta[name="csp-nonce"]')?.content
  return [
    EditorView.cspNonce.of(nonce ?? ''),
    locale.of(phrases(zh)),
    EditorView.contentAttributes.of({ 'aria-label': path }),
    theme,
    lineNumbers(),
    highlightSpecialChars(),
    highlightActiveLineGutter(),
    bracketMatching(),
    search({ top: true }),
    keymap.of([...defaultKeymap, ...searchKeymap]),
    readOnly
      ? [EditorState.readOnly.of(true), EditorView.editable.of(false), EditorView.contentAttributes.of({ tabindex: '0' })]
      : [history(), keymap.of([...historyKeymap, indentWithTab])],
    syntaxHighlighting(colors),
    syntax(path, doc),
  ]
}
