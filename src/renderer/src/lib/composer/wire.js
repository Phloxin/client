// Message text (the wire format) ⇄ editor document. The wire text is the
// markdown the user typed, with `<@id>` for a picked user and bare `@everyone`;
// nothing else in it is interpreted here, so lib/markdown.jsx stays the only
// definition of the dialect.

export const EVERYONE_ID = 'everyone'

// `@everyone` counts only as a whole whitespace-delimited token, the rule the
// server's parse_mentions pings on (`split_whitespace`). Rust's whitespace is
// Unicode White_Space, which JS `\s` is not (U+0085 and U+FEFF differ), so the
// property is spelled out. Lines are matched one at a time, so ^ and $ are the
// line's ends, and a newline counts as whitespace there too.
const WIRE_TOKEN = /<@(\d+)>|(?<=^|\p{White_Space})@everyone(?=\p{White_Space}|$)/gu

// simple-markdown reads `\r\n` and a lone `\r` as a newline, and a textarea
// stored them that way; the document has only `\n` paragraph breaks.
export function normalizeLineEndings(text) {
  return text.replace(/\r\n?/g, '\n')
}

export function mentionToken(id) {
  return id === EVERYONE_ID ? '@everyone' : `<@${id}>`
}

export function inlineWireLength(node) {
  return node.isText ? node.text.length : inlineToWire(node).length
}

function inlineToWire(node) {
  if (node.isText) return node.text
  if (node.type.name === 'mention') return mentionToken(node.attrs.id)
  // A new inline node must define its wire form here, or it would be lost on send.
  throw new Error(`toWire: no wire form for node type "${node.type.name}"`)
}

// The offset into a paragraph's content of `offset` into its wire text. An offset inside a
// mention token moves out of it: before the mention when `side` < 0, after it otherwise.
export function contentOffsetAt(paragraph, offset, side) {
  let wire = 0
  let at = 0
  for (let i = 0; i < paragraph.childCount; i++) {
    const child = paragraph.child(i)
    const length = inlineWireLength(child)
    if (offset <= wire + length) {
      if (child.isText || offset === wire) return at + (offset - wire)
      if (offset === wire + length) return at + child.nodeSize
      return side < 0 ? at : at + child.nodeSize
    }
    wire += length
    at += child.nodeSize
  }
  return at
}

export function lineToWire(paragraph) {
  let line = ''
  paragraph.forEach((node) => (line += inlineToWire(node)))
  return line
}

// Paragraphs joined by `\n`; a mention node becomes its token.
export function toWire(doc) {
  const lines = []
  doc.forEach((paragraph) => lines.push(lineToWire(paragraph)))
  return lines.join('\n')
}

// One paragraph per line. `schema` must be the schema of the state the
// document goes into (the live editor's, at runtime): nodes from another
// schema instance do not fit it.
export function fromWire(text, schema) {
  return schema.nodes.doc.createChecked(null, linesFromWire(text, schema))
}

// The paragraphs for some wire text: usually one line, more if it holds line
// breaks. fromWire and the normal form share it, so there is one token rule.
export function linesFromWire(text, schema) {
  return normalizeLineEndings(text)
    .split('\n')
    .map((line) => schema.nodes.paragraph.createChecked(null, lineContent(line, schema)))
}

function lineContent(line, schema) {
  const out = []
  let last = 0
  for (const m of line.matchAll(WIRE_TOKEN)) {
    if (m.index > last) out.push(schema.text(line.slice(last, m.index)))
    out.push(schema.nodes.mention.create({ id: m[1] ?? EVERYONE_ID }))
    last = m.index + m[0].length
  }
  if (last < line.length) out.push(schema.text(line.slice(last)))
  return out
}

// Nothing to send: the text trims to nothing (a mention is never blank).
export function isBlank(doc) {
  return toWire(doc).trim() === ''
}

// No content at all: one empty line.
export function isEmptyDoc(doc) {
  return doc.childCount === 1 && doc.firstChild.childCount === 0
}

// Whether an edit changed the message, compared the way it would be sent.
export function sameWire(a, b) {
  return normalizeLineEndings(a).trim() === normalizeLineEndings(b).trim()
}
