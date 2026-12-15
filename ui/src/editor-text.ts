import { invertedEffects } from '@codemirror/commands'
import { StateEffect, StateField, type EditorState, type Extension } from '@codemirror/state'

// CodeMirror stores one logical break per line. Only mixed files need a separate
// record of the original separators, including those restored by undo.
const restore = StateEffect.define<string>()
const endings = StateField.define<string>({
  create: () => '',
  update(previous, transaction) {
    for (let i = transaction.effects.length - 1; i >= 0; i--) {
      const effect = transaction.effects[i]
      if (effect.is(restore)) return effect.value
    }
    if (!transaction.docChanged) return previous
    const { doc } = transaction.startState
    let result = ''
    let cursor = 0
    transaction.changes.iterChanges((from, to, _start, _end, inserted) => {
      const start = doc.lineAt(from).number - 1
      const end = doc.lineAt(to).number - 1
      const count = inserted.lines - 1
      if (count === end - start) return
      // Keep corresponding breaks on replacement. New lines inherit the nearest style.
      result += previous.slice(cursor, start + Math.min(count, end - start))
      if (count > end - start) {
        result += (previous[start] ?? previous[start - 1] ?? '\n').repeat(count - (end - start))
      }
      cursor = end
    })
    return result + previous.slice(cursor)
  },
  provide: (field) => invertedEffects.of((transaction) =>
    transaction.docChanged ? [restore.of(transaction.startState.field(field))] : [],
  ),
})

export interface FileFormat {
  bom: string
  label: 'mixed' | 'CRLF' | 'CR' | 'LF'
  doc: string
  extension: Extension
  serialize: (state: EditorState) => string
}

export function fileFormat(text: string): FileFormat {
  const bom = text.startsWith('\ufeff') ? '\ufeff' : ''
  const eol = text.match(/\r\n?|\n/)?.[0] ?? '\n'
  const mixed = eol === '\r\n' ? /\r(?!\n)|(?<!\r)\n/.test(text) : text.includes(eol === '\r' ? '\n' : '\r')
  const label = mixed ? 'mixed' : eol === '\r\n' ? 'CRLF' : eol === '\r' ? 'CR' : 'LF'
  return {
    bom,
    label,
    doc: text.slice(bom.length),
    extension: mixed
      ? endings.init(() => text.replace(/\r\n|[^\r\n]+/g, (part) => part === '\r\n' ? 'B' : ''))
      : [],
    serialize(state: EditorState) {
      const markers = state.field(endings, false)
      if (markers === undefined) return bom + state.doc.sliceString(0, undefined, eol)
      let index = 0
      return bom + state.doc.toString().replace(/\n/g, () => {
        const marker = markers[index++]
        return marker === 'B' ? '\r\n' : marker
      })
    },
  }
}

export type Unchanged = (current: EditorState) => boolean

export function snapshot(state: EditorState): Unchanged {
  const doc = state.doc
  const markers = state.field(endings, false)
  return (current: EditorState) => doc.eq(current.doc) && markers === current.field(endings, false)
}
