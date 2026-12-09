import SimpleMarkdown from 'simple-markdown'

// Discord-flavoured restricted markdown, built on simple-markdown (the same
// engine Discord's chat markdown uses). We keep only chat-appropriate rules —
// headings, bold/italic/underline/strike, inline code, fenced code blocks,
// blockquotes, and links — deliberately excluding images, tables, and raw HTML.
//
// This module is the dialect's one definition and has no JSX, CSS or
// highlighting, so node can load it. lib/markdown.jsx renders sent messages
// from parseMarkdown; the composer styles what is typed from markdownRanges,
// which runs the same rules over the same text and reports where each
// construct sits in the source.

const d = SimpleMarkdown.defaultRules

// `<@snowflake>` user-mention token (server-encoded). The display name is
// resolved at parse time from state.resolveMention (id string → name), so the
// render pass stays context-free. Unknown ids fall back to "unknown".
const mention = {
  order: d.autolink.order - 0.5,
  match: SimpleMarkdown.inlineRegex(/^<@(\d+)>/),
  parse: (capture, _parse, state) => ({
    id: capture[1],
    name: state.resolveMention?.(capture[1]) || 'unknown'
  })
}

// Bare `@everyone`. The server only counts it as a mention when it stands alone
// between whitespace (see parse_mentions), so match the same shape: the trailing
// boundary comes from the lookahead, the leading one from prevCapture (the text
// rule always breaks before '@', so we get first look at it).
const everyone = {
  order: mention.order,
  match: (source, _state, prevCapture) =>
    /(?:^|\s)$/.test(prevCapture) ? /^@everyone(?=\s|$)/.exec(source) : null,
  parse: () => ({})
}

// A fenced block carries the click handler from parse state, so a diagram can
// open in the image viewer while the render pass stays context-free.
const fence = {
  ...d.fence,
  parse: (capture, parse, state) => ({
    ...d.fence.parse(capture, parse, state),
    onImageClick: state.onImageClick
  })
}

export const rules = {
  mention,
  everyone,
  // Block-level
  heading: d.heading,
  codeBlock: d.codeBlock,
  fence,
  blockQuote: d.blockQuote,
  table: d.table,
  nptable: d.nptable,
  newline: d.newline,
  paragraph: d.paragraph,
  // Inline
  escape: d.escape,
  autolink: d.autolink,
  url: d.url,
  link: d.link,
  strong: d.strong,
  em: d.em,
  u: d.u,
  del: d.del,
  inlineCode: d.inlineCode,
  br: d.br,
  text: d.text
}

const parser = SimpleMarkdown.parserFor(rules)

// Which block construct (if any) a line starts. Headings cap at 3 '#'s (Discord),
// and require either a space, end-of-line, or a non-'#' char after them.
function blockKind(line) {
  if (/^ *#{1,3}(?: |$|[^#])/.test(line)) return 'heading'
  if (/^ *>/.test(line)) return 'quote'
  return null
}

// A table's alignment/separator row, e.g. `| --- | :--: |` or `--- | ---`.
function isTableSeparator(line) {
  return /^ *\|?[ :|-]*-[ :|-]*\|? *$/.test(line) && line.includes('-')
}

// Discord treats a single newline around a block construct (heading, blockquote,
// code fence) as a block boundary, but CommonMark/simple-markdown require a blank
// line. Bridge the gap by inserting blank lines around those constructs, never
// inside a fence, so code contents are untouched. Consecutive blockquote lines
// stay grouped.
export function normalizeBlocks(source) {
  const lines = source.split('\n')
  const out = []
  let inFence = false
  const isFence = (line) => /^\s*```/.test(line)
  // A fence that never closes isn't padded, so it stays part of the paragraph.
  const lastFence = lines.findLastIndex(isFence)

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    if (isFence(line)) {
      inFence = !inFence
      if (inFence && i < lastFence && out.length && out[out.length - 1].trim() !== '') {
        out.push('')
      }
      out.push(line)
      if (!inFence && i + 1 < lines.length && lines[i + 1].trim() !== '') out.push('')
      continue
    }
    if (inFence) {
      out.push(line)
      continue
    }

    let kind = blockKind(line)
    const next = i + 1 < lines.length ? lines[i + 1] : null
    const prevKind = i > 0 ? blockKind(lines[i - 1]) : null
    const blankAbove = out.length === 0 || out[out.length - 1].trim() === ''
    // A table's first line is its header — detected by the separator row beneath.
    if (!kind && line.includes('|') && next !== null && isTableSeparator(next)) {
      kind = 'tableStart'
    }

    if (kind === 'heading') {
      if (!blankAbove) out.push('')
      out.push(line)
      if (next !== null && next.trim() !== '') out.push('')
    } else if (kind === 'tableStart') {
      // Only the boundary before the table needs adding; its rows follow inline.
      if (!blankAbove) out.push('')
      out.push(line)
    } else if (kind === 'quote') {
      // Only pad the start/end of a quote group, so multi-line quotes stay intact.
      if (!blankAbove && prevKind !== 'quote') out.push('')
      out.push(line)
      if (next !== null && next.trim() !== '' && blockKind(next) !== 'quote') out.push('')
    } else {
      out.push(line)
    }
  }

  return out.join('\n')
}

// Normalize block spacing (Discord-style), then add the trailing blank line
// simple-markdown's block grammar expects.
const blockInput = (source) => `${normalizeBlocks(source)}\n\n`

// The parse tree of a message, as it renders. With `diagrams: false` a
// ```mermaid fence is an ordinary code block, for places where drawing a
// diagram costs more than it is worth.
export function parseMarkdown(source, { resolveMention, onImageClick, diagrams = true } = {}) {
  const tree = parser(blockInput(source), { inline: false, resolveMention, onImageClick })
  return diagrams ? tree : withoutDiagrams(tree)
}

function withoutDiagrams(nodes) {
  for (const node of nodes) {
    if (node.type === 'codeBlock' && node.lang?.toLowerCase() === 'mermaid') node.lang = undefined
    else if (Array.isArray(node.content)) withoutDiagrams(node.content)
  }
  return nodes
}

// Same rules, inline only (no headings, code blocks, quotes or tables).
export function parseInlineMarkdown(source, resolveMention) {
  return parser(source, { inline: true, resolveMention })
}

// ── Source positions ────────────────────────────────────────────────────
//
// The same rules run with each rule's parse wrapped to note where its capture
// sits; matching, order and the tree are untouched. simple-markdown consumes a
// text front to back, so a capture starts where the one before it in the same
// text ended. A rule that parses part of its capture again (a paragraph's
// inline content, bold text, a quote's lines) opens a child text, located in
// its capture and checked character for character. Offsets then go back
// through what the parser read instead of the source (tabs as four spaces,
// `\r\n` as one newline, no form feeds, the blank lines normalizeBlocks and
// the parser add) to the source as written. A text that cannot be located
// exactly gives no ranges at all rather than wrong ones.

const KIND = {
  strong: 'strong',
  em: 'em',
  u: 'u',
  del: 'del',
  inlineCode: 'inlineCode',
  link: 'link',
  url: 'link',
  autolink: 'link',
  heading: 'heading',
  blockQuote: 'blockQuote',
  codeBlock: 'codeBlock',
  fence: 'codeBlock'
}

// Where a rule's re-parsed text starts in its capture.
const INNER_START = {
  paragraph: () => 0,
  strong: () => 2,
  u: () => 2,
  del: () => 2,
  em: () => 1,
  link: () => 1,
  // ` *#{1,6}` then the heading text, which the rule trims.
  heading: (capture) =>
    capture[0].indexOf('#') + capture[1].length + capture[2].length - capture[2].trimStart().length
}

// The parse in progress: its stack of texts, the spans noted so far, and how
// many texts could not be located.
let tracking = null

const deadText = () => ({ dead: true, cursor: 0 })

// A text is { text, cursor } plus where it sits in its parent: `at` (a
// contiguous part of it) or `lines` (a quote's lines, each the end of a line
// of the parent). The root text has neither.
function openText(type, capture, content, parent, start) {
  // Tables are not styled; what follows them still is.
  if (parent.dead || type === 'table' || type === 'nptable') return deadText()
  if (type === 'blockQuote') return quoteText(capture[0], content, parent, start)
  const inner = INNER_START[type]
  if (inner) {
    const at = start + inner(capture)
    if (parent.text.startsWith(content, at)) return { text: content, cursor: 0, parent, at }
  }
  tracking.lost++
  return deadText()
}

// A quote's text is its capture with each line's ` *> ?` prefix removed, so
// every line of it is the end of the same line of the capture.
function quoteText(captured, content, parent, start) {
  const outer = captured.split('\n')
  const inner = content.split('\n')
  if (outer.length !== inner.length) {
    tracking.lost++
    return deadText()
  }
  const lines = []
  const markers = []
  let from = 0
  let at = start
  for (let i = 0; i < outer.length; i++) {
    const cut = outer[i].length - inner[i].length
    if (cut < 0 || !outer[i].endsWith(inner[i])) {
      tracking.lost++
      return deadText()
    }
    const gt = outer[i].indexOf('>')
    if (gt >= 0 && gt < cut) markers.push(at + gt, at + gt + 1)
    lines.push({ from, to: from + inner[i].length, at: at + cut })
    from += inner[i].length + 1
    at += outer[i].length + 1
  }
  return { text: content, cursor: 0, parent, lines, markers }
}

// [from, to) of a text as ranges of the root text, pushed onto `out` as
// flat pairs. A quote's lines split it, so its prefixes are never inside.
function toRoot(text, from, to, out) {
  while (text.parent) {
    if (text.lines) {
      for (const line of text.lines) {
        const f = Math.max(from, line.from)
        const t = Math.min(to, line.to)
        if (f < t) toRoot(text.parent, line.at + f - line.from, line.at + t - line.from, out)
      }
      return
    }
    from += text.at
    to += text.at
    text = text.parent
  }
  if (from < to) out.push(from, to)
}

function note(text, kind, from, to, markers) {
  const pieces = []
  toRoot(text, from, to, pieces)
  const marks = []
  for (let i = 0; i < markers.length; i += 2) toRoot(text, markers[i], markers[i + 1], marks)
  tracking.spans.push({ kind, pieces, markers: marks })
}

function record(type, capture, text, start, inner) {
  const captured = capture[0]
  const end = start + captured.length
  const kind = KIND[type]
  switch (type) {
    case 'strong':
    case 'u':
    case 'del':
      return note(text, kind, start, end, [start, start + 2, end - 2, end])
    case 'em':
    case 'autolink':
      return note(text, kind, start, end, [start, start + 1, end - 1, end])
    case 'inlineCode': {
      const ticks = capture[1].length
      return note(text, kind, start, end, [start, start + ticks, end - ticks, end])
    }
    case 'link':
      // `[`, then `](url "title")` after the link text.
      return note(text, kind, start, end, [start, start + 1, start + 1 + capture[1].length, end])
    case 'url':
      return note(text, kind, start, end, [])
    case 'escape':
      return note(text, null, start, start, [start, start + 1])
    case 'heading': {
      const lead = captured.indexOf('#')
      const level = capture[1].length
      const textEnd = INNER_START.heading(capture) + capture[2].trim().length
      const lineEnd = captured.indexOf('\n')
      const markers = [start + lead, start + lead + level]
      // Closing hashes (`# title ##`) are syntax too.
      const tail = captured.slice(textEnd, lineEnd)
      const first = tail.indexOf('#')
      if (first >= 0)
        markers.push(start + textEnd + first, start + textEnd + tail.lastIndexOf('#') + 1)
      return note(text, kind, start, start + lineEnd, markers)
    }
    case 'blockQuote':
      return note(text, kind, start, start + captured.trimEnd().length, inner?.markers || [])
    case 'codeBlock':
      return note(text, kind, start, start + captured.trimEnd().length, [])
    case 'fence': {
      const [, ticks, lang, body] = capture
      const lead = captured.indexOf(ticks)
      const bodyStart = captured.indexOf('\n') + 1
      let close = bodyStart + body.length
      if (captured[close] === '\n') close++
      if (!captured.startsWith(body, bodyStart) || !captured.startsWith(ticks, close)) {
        tracking.lost++
        return
      }
      const markers = [start + lead, start + lead + ticks.length]
      if (lang) {
        const at = captured.indexOf(lang, lead + ticks.length)
        markers.push(start + at, start + at + lang.length)
      }
      markers.push(start + close, start + close + ticks.length)
      return note(text, kind, start, start + close + ticks.length, markers)
    }
  }
}

function tracked(type, rule) {
  return {
    ...rule,
    parse(capture, parse, state) {
      const t = tracking
      const text = t.texts[t.texts.length - 1]
      const start = text.cursor
      text.cursor = start + capture[0].length
      if (!text.dead && !text.text.startsWith(capture[0], start)) {
        t.lost++
        text.dead = true
      }
      let inner = null
      const parseInner = (content, innerState) => {
        inner = openText(type, capture, content, text, start)
        t.texts.push(inner)
        try {
          return parse(content, innerState)
        } finally {
          t.texts.pop()
        }
      }
      const node = rule.parse(capture, parseInner, state)
      if (!text.dead) record(type, capture, text, start, inner)
      return node
    }
  }
}

const trackedParser = SimpleMarkdown.parserFor(
  Object.fromEntries(Object.entries(rules).map(([type, rule]) => [type, tracked(type, rule)]))
)

// What the parser reads, and for each of its characters the [begin, end) of
// `source` it came from (-1 for an added newline). `read` is the block input
// plus the blank line the parser itself appends; simple-markdown's own
// preprocess gives the text, which the walk below must reproduce exactly.
function readMap(source, normalized, read) {
  // normalizeBlocks only adds empty lines, so its lines are the source's lines
  // in order with some '' between them.
  const fromRead = new Int32Array(read.length).fill(-1)
  const lines = source.split('\n')
  const out = normalized.split('\n')
  let line = 0
  let at = 0
  let p = 0
  for (let j = 0; j < out.length; j++) {
    const last = j === out.length - 1
    if (line < lines.length && out[j] === lines[line]) {
      for (let k = 0; k < out[j].length; k++) fromRead[p + k] = at + k
      p += out[j].length
      if (!last) {
        if (line < lines.length - 1) fromRead[p] = at + out[j].length
        p++
      }
      at += out[j].length + 1
      line++
    } else if (out[j] === '') {
      if (!last) p++
    } else {
      return null
    }
  }
  if (line !== lines.length) return null

  const text = SimpleMarkdown.preprocess(read)
  const begin = new Int32Array(text.length)
  const end = new Int32Array(text.length)
  let k = 0
  for (let q = 0; q < read.length; q++) {
    const c = read[q]
    let width = 1
    let ch = c
    let copies = 1
    if (c === '\r') {
      ch = '\n'
      if (read[q + 1] === '\n') width = 2
    } else if (c === '\f') {
      copies = 0
    } else if (c === '\t') {
      ch = ' '
      copies = 4
    }
    let b = -1
    let e = -1
    for (let x = q; x < q + width; x++) {
      if (fromRead[x] < 0) continue
      if (b < 0) b = fromRead[x]
      e = fromRead[x] + 1
    }
    for (let n = 0; n < copies; n++, k++) {
      if (text[k] !== ch) return null
      begin[k] = b
      end[k] = e
    }
    q += width - 1
  }
  if (k !== text.length) return null
  return { text, begin, end }
}

// The parse tree (identical to parseMarkdown's) and, for every styled
// construct, its kind, its ranges and its syntax characters' ranges in
// `source` (UTF-16 offsets, as flat [from, to, from, to, …] lists). A
// construct gives several ranges when quote prefixes interrupt it. `lost`
// counts texts whose place could not be found (always 0 unless the parser
// changes underneath); nothing inside them is reported.
export function parseWithPositions(source, { resolveMention, onImageClick } = {}) {
  const normalized = normalizeBlocks(source)
  const input = `${normalized}\n\n`
  const map = readMap(source, normalized, `${input}\n\n`)
  tracking = {
    texts: [map ? { text: map.text, cursor: 0 } : deadText()],
    spans: [],
    lost: map ? 0 : 1
  }
  let t
  let tree
  try {
    tree = trackedParser(input, { inline: false, resolveMention, onImageClick })
  } finally {
    t = tracking
    tracking = null
  }
  if (!map) return { tree, spans: [], lost: t.lost }

  const { begin, end } = map
  const fromAt = (p) => {
    for (; p < begin.length; p++) if (begin[p] >= 0) return begin[p]
    return source.length
  }
  const toAt = (p) => {
    for (p--; p >= 0; p--) if (end[p] >= 0) return end[p]
    return 0
  }
  const back = (pairs) => {
    const out = []
    for (let i = 0; i < pairs.length; i += 2) {
      const from = fromAt(pairs[i])
      const to = toAt(pairs[i + 1])
      if (from < to) out.push(from, to)
    }
    return out
  }
  const spans = []
  for (const span of t.spans) {
    const pieces = back(span.pieces)
    const markers = back(span.markers)
    if (pieces.length || markers.length) spans.push({ kind: span.kind, pieces, markers })
  }
  return { tree, spans, lost: t.lost }
}

// Where the source's styled constructs and syntax characters are: a flat
// list of { from, to, kind } in `source`'s UTF-16 offsets, sorted by `from`.
// Kinds: strong, em, u, del, inlineCode, link, heading, blockQuote,
// codeBlock, and marker for the syntax characters inside them.
export function markdownRanges(source) {
  const ranges = []
  for (const { kind, pieces, markers } of parseWithPositions(source).spans) {
    for (let i = 0; i < pieces.length; i += 2)
      ranges.push({ from: pieces[i], to: pieces[i + 1], kind })
    for (let i = 0; i < markers.length; i += 2)
      ranges.push({ from: markers[i], to: markers[i + 1], kind: 'marker' })
  }
  return ranges.sort((a, b) => a.from - b.from || b.to - a.to)
}
