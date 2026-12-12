import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

import SimpleMarkdown from 'simple-markdown'

import {
  markdownRanges,
  normalizeBlocks,
  parseInlineMarkdown,
  parseMarkdown,
  parseWithPositions,
  rules
} from './markdownParse.js'

function openImage() {}
const resolveMention = (id) => ({ 123: 'alice' })[id]
const STATE = { resolveMention, onImageClick: openImage }

// A parse tree in one line: `type{attr=value …}content`, a text node as its
// JSON string, a function as `fn:name`.
function show(node) {
  if (node === undefined) return 'undefined'
  if (node === null) return 'null'
  if (typeof node === 'string') return JSON.stringify(node)
  if (typeof node === 'function') return `fn:${node.name}`
  if (Array.isArray(node)) return `[${node.map(show).join(' ')}]`
  if (typeof node !== 'object') return String(node)
  const { type, content, ...rest } = node
  const keys = Object.keys(rest).sort()
  if (type === 'text' && !keys.length && typeof content === 'string') return JSON.stringify(content)
  const attrs = keys.length ? `{${keys.map((k) => `${k}=${show(rest[k])}`).join(' ')}}` : ''
  return `${type}${attrs}${'content' in node ? show(content) : ''}`
}

// The ranges as `kind from-to "source slice"`, in order.
const ranges = (source) =>
  markdownRanges(source).map(
    ({ from, to, kind }) => `${kind} ${from}-${to} ${JSON.stringify(source.slice(from, to))}`
  )

// [source, block tree, inline tree], recorded from lib/markdown.jsx's own
// parser before its rules moved into this module: what renderMarkdown and
// renderInlineMarkdown rendered from (null where they parse nothing).
const RENDERED = [
  ['plain text', '[paragraph["plain text"]]', '["plain text"]'],
  ['**test**', '[paragraph[strong["test"]]]', '[strong["test"]]'],
  ['*em* and _em_', '[paragraph[em["em"] " and " em["em"]]]', '[em["em"] " and " em["em"]]'],
  ['__u__', '[paragraph[u["u"]]]', '[u["u"]]'],
  ['~~del~~', '[paragraph[del["del"]]]', '[del["del"]]'],
  ['`code`', '[paragraph[inlineCode"code"]]', '[inlineCode"code"]'],
  ['``a ` b``', '[paragraph[inlineCode"a ` b"]]', '[inlineCode"a ` b"]'],
  ['**a *b* c**', '[paragraph[strong["a " em["b"] " c"]]]', '[strong["a " em["b"] " c"]]'],
  ['__**x**__', '[paragraph[u[strong["x"]]]]', '[u[strong["x"]]]'],
  ['~~**x**~~', '[paragraph[del[strong["x"]]]]', '[del[strong["x"]]]'],
  ['***both***', '[paragraph[em[strong["both"]]]]', '[em[strong["both"]]]'],
  ['**a', '[paragraph["*" "*a"]]', '["*" "*a"]'],
  ['`a', '[paragraph["`a"]]', '["`a"]'],
  ['* a *', '[paragraph["* a " "*"]]', '["* a " "*"]'],
  ['\\*a\\*', '[paragraph["*" "a" "*"]]', '["*" "a" "*"]'],
  ['**\\*\\***', '[paragraph[strong["*" "*"]]]', '[strong["*" "*"]]'],
  ['snake_case_word', '[paragraph["snake" "_case" "_word"]]', '["snake" "_case" "_word"]'],
  [
    '[text](https://example.com)',
    '[paragraph[link{target="https://example.com" title=undefined}["text"]]]',
    '[link{target="https://example.com" title=undefined}["text"]]'
  ],
  [
    '[**bold** link](https://x.test "title")',
    '[paragraph[link{target="https://x.test" title="title"}[strong["bold"] " link"]]]',
    '[link{target="https://x.test" title="title"}[strong["bold"] " link"]]'
  ],
  [
    'see https://example.com/path?q=1.',
    '[paragraph["see " link{target="https://example.com/path?q=1" title=undefined}["https://example.com/path?q=1"] "."]]',
    '["see " link{target="https://example.com/path?q=1" title=undefined}["https://example.com/path?q=1"] "."]'
  ],
  [
    '<https://example.com>',
    '[paragraph[link{target="https://example.com"}["https://example.com"]]]',
    '[link{target="https://example.com"}["https://example.com"]]'
  ],
  ['mail <a@b.c>', '[paragraph["mail " "<a" "@b" ".c" ">"]]', '["mail " "<a" "@b" ".c" ">"]'],
  ['a  \nb', '[paragraph["a" br "b"]]', '["a" br "b"]'],
  ['line1\nline2', '[paragraph["line1\\nline2"]]', '["line1\\nline2"]'],
  ['para1\n\npara2', '[paragraph["para1"] paragraph["para2"]]', '["para1" "\\n\\npara2"]'],
  [
    'hi <@123>',
    '[paragraph["hi " mention{id="123" name="alice"}]]',
    '["hi " mention{id="123" name="alice"}]'
  ],
  [
    '**<@123> and @everyone**',
    '[paragraph[strong[mention{id="123" name="alice"} " and " everyone]]]',
    '[strong[mention{id="123" name="alice"} " and " everyone]]'
  ],
  [
    '`<@123> @everyone`',
    '[paragraph[inlineCode"<@123> @everyone"]]',
    '[inlineCode"<@123> @everyone"]'
  ],
  [
    '> <@123> said @everyone',
    '[blockQuote[paragraph[mention{id="123" name="alice"} " said " everyone]]]',
    '["> " mention{id="123" name="alice"} " said " everyone]'
  ],
  [
    'x@everyone @everyone!',
    '[paragraph["x" "@everyone " "@everyone" "!"]]',
    '["x" "@everyone " "@everyone" "!"]'
  ],
  ['# h1', '[heading{level=1}["h1"]]', '["# h1"]'],
  ['## h2\ntext', '[heading{level=2}["h2"] paragraph["text"]]', '["#" "# h2\\ntext"]'],
  ['### h3', '[heading{level=3}["h3"]]', '["#" "#" "# h3"]'],
  ['#### h4', '[heading{level=4}["h4"]]', '["#" "#" "#" "# h4"]'],
  [
    'text\n#### h4 after text',
    '[paragraph["text\\n" "#" "#" "#" "# h4 after text"]]',
    '["text\\n" "#" "#" "#" "# h4 after text"]'
  ],
  [
    'text\n# heading after text',
    '[paragraph["text"] heading{level=1}["heading after text"]]',
    '["text\\n" "# heading after text"]'
  ],
  ['#nospace', '[heading{level=1}["nospace"]]', '["#nospace"]'],
  ['# trailing #', '[heading{level=1}["trailing"]]', '["# trailing " "#"]'],
  ['> quote', '[blockQuote[paragraph["quote"]]]', '["> quote"]'],
  [
    '> line one\n> line two',
    '[blockQuote[paragraph["line one\\nline two"]]]',
    '["> line one\\n" "> line two"]'
  ],
  [
    'text\n> quote after text',
    '[paragraph["text"] blockQuote[paragraph["quote after text"]]]',
    '["text\\n" "> quote after text"]'
  ],
  ['> a\n\n> b', '[blockQuote[paragraph["a"] paragraph["b"]]]', '["> a" "\\n\\n" "> b"]'],
  ['> > nested', '[blockQuote[blockQuote[paragraph["nested"]]]]', '["> " "> nested"]'],
  [
    '> **bold\n> across**',
    '[blockQuote[paragraph[strong["bold\\nacross"]]]]',
    '["> " strong["bold\\n" "> across"]]'
  ],
  [
    '```\ncode\n```',
    '[codeBlock{lang=undefined onImageClick=fn:openImage}"code"]',
    '[inlineCode"\\ncode\\n"]'
  ],
  [
    '```js\nconst a = 1\n```',
    '[codeBlock{lang="js" onImageClick=fn:openImage}"const a = 1"]',
    '[inlineCode"js\\nconst a = 1\\n"]'
  ],
  [
    'text\n```\nfence after text\n```',
    '[paragraph["text"] codeBlock{lang=undefined onImageClick=fn:openImage}"fence after text"]',
    '["text\\n" inlineCode"\\nfence after text\\n"]'
  ],
  [
    '```\na\n\nb\n```',
    '[codeBlock{lang=undefined onImageClick=fn:openImage}"a\\n\\nb"]',
    '[inlineCode"\\na\\n\\nb\\n"]'
  ],
  [
    '```\none\n```\n```\ntwo\n```',
    '[codeBlock{lang=undefined onImageClick=fn:openImage}"one" codeBlock{lang=undefined onImageClick=fn:openImage}"two"]',
    '[inlineCode"\\none\\n" "\\n" inlineCode"\\ntwo\\n"]'
  ],
  ['```\nnever closes', '[paragraph["`" "`" "`\\nnever closes"]]', '["`" "`" "`\\nnever closes"]'],
  [
    '```\n**not bold**\n```',
    '[codeBlock{lang=undefined onImageClick=fn:openImage}"**not bold**"]',
    '[inlineCode"\\n**not bold**\\n"]'
  ],
  [
    '```mermaid\ngraph TD\n```',
    '[codeBlock{lang="mermaid" onImageClick=fn:openImage}"graph TD"]',
    '[inlineCode"mermaid\\ngraph TD\\n"]'
  ],
  ['    indented code', '[codeBlock{lang=undefined}"indented code"]', '["    indented code"]'],
  [
    '| a | b |\n| - | - |\n| 1 | **2** |\n\nafter **table**',
    '[table{align=[null null] cells=[[["| 1 " "| " strong["2"] " " "|"]]] header=[["| a " "| b " "|"]]} paragraph["after " strong["table"]]]',
    '["| a " "| b " "|\\n" "| " "- " "| " "- " "|\\n" "| 1 " "| " strong["2"] " " "|" "\\n\\nafter " strong["table"]]'
  ],
  [
    'a | b\n- | -\n1 | 2\nafter',
    '[table{align=[null null] cells=[[["1 " "| 2"]]] header=[["a " "| b"]]} paragraph["after"]]',
    '["a " "| b\\n" "- " "| " "-\\n1 " "| 2\\nafter"]'
  ],
  ['a\r\nb\r\n**c**', '[paragraph["a\\nb\\n" strong["c"]]]', '["a\\nb\\n" strong["c"]]'],
  ['\t**tab**', '[codeBlock{lang=undefined}"**tab**"]', '["    " strong["tab"]]'],
  ['**a\tb**', '[paragraph[strong["a    b"]]]', '[strong["a    b"]]'],
  ['a\fb **c**', '[paragraph["ab " strong["c"]]]', '["ab " strong["c"]]'],
  [
    '# head\r\n> quote\r\n',
    '[heading{level=1}["head"] blockQuote[paragraph["quote"]]]',
    '["# head\\n" "> quote\\n"]'
  ],
  ['>\t**x**', '[blockQuote[paragraph["   " strong["x"]]]]', '[">    " strong["x"]]'],
  ['😀 **x**', '[paragraph["😀 " strong["x"]]]', '["😀 " strong["x"]]'],
  ['👨‍👩‍👧 `c`', '[paragraph["👨‍👩‍👧 " inlineCode"c"]]', '["👨‍👩‍👧 " inlineCode"c"]'],
  [
    '𝒳 [l](http://a.b)',
    '[paragraph["𝒳 " link{target="http://a.b" title=undefined}["l"]]]',
    '["𝒳 " link{target="http://a.b" title=undefined}["l"]]'
  ],
  [' ', '[paragraph[" "]]', '[" "]'],
  ['\n\n\n', '[newline]', '["\\n" "\\n\\n"]'],
  ['', null, null],
  ['a\n\n\n\nb', '[paragraph["a"] paragraph["b"]]', '["a" "\\n" "\\n" "\\n\\nb"]'],
  [
    '> quote\n```\ncode\n```\n# head\ntext',
    '[blockQuote[paragraph["quote"]] codeBlock{lang=undefined onImageClick=fn:openImage}"code" heading{level=1}["head"] paragraph["text"]]',
    '["> quote\\n" inlineCode"\\ncode\\n" "\\n" "# head\\ntext"]'
  ],
  ['```\nx```', '[codeBlock{lang=undefined onImageClick=fn:openImage}"x"]', '[inlineCode"\\nx"]'],
  [
    '~~~\ntilde\n~~~',
    '[codeBlock{lang=undefined onImageClick=fn:openImage}"tilde"]',
    '["~" "~" "~\\ntilde\\n" "~" "~" "~"]'
  ],
  [
    '> ```\n> in quote\n> ```',
    '[blockQuote[codeBlock{lang=undefined onImageClick=fn:openImage}"in quote"]]',
    '["> " inlineCode"\\n> in quote\\n> "]'
  ],
  ['**multi\nline**', '[paragraph[strong["multi\\nline"]]]', '[strong["multi\\nline"]]'],
  [
    '[a](a)',
    '[paragraph[link{target="a" title=undefined}["a"]]]',
    '[link{target="a" title=undefined}["a"]]'
  ],
  ['`` `x` ``', '[paragraph[inlineCode"`x`"]]', '[inlineCode"`x`"]'],
  ['_a_b_', '[paragraph["_a" em["b"]]]', '["_a" em["b"]]'],
  ['trailing spaces  ', '[paragraph["trailing spaces  "]]', '["trailing spaces  "]'],
  ['\\# not heading', '[paragraph["#" " not heading"]]', '["#" " not heading"]'],
  ['\\> not quote', '[paragraph[">" " not quote"]]', '[">" " not quote"]'],
  ['1. list\n2. items', '[paragraph["1" ". list\\n2" ". items"]]', '["1" ". list\\n2" ". items"]'],
  ['- dash list', '[paragraph["- dash list"]]', '["- dash list"]'],
  ['---', '[paragraph["-" "-" "-"]]', '["-" "-" "-"]'],
  ['Setext\n===', '[paragraph["Setext\\n" "=" "=" "="]]', '["Setext\\n" "=" "=" "="]'],
  [
    '![img](http://a.b/c.png)',
    '[paragraph["!" link{target="http://a.b/c.png" title=undefined}["img"]]]',
    '["!" link{target="http://a.b/c.png" title=undefined}["img"]]'
  ]
]

test('the parse a message renders from is the one recorded before the parser moved', () => {
  for (const [source, block, inline] of RENDERED) {
    const tree = source ? show(parseMarkdown(source, STATE)) : null
    assert.equal(tree, block, `block tree of ${JSON.stringify(source)}`)
    const inlineTree = source ? show(parseInlineMarkdown(source, resolveMention)) : null
    assert.equal(inlineTree, inline, `inline tree of ${JSON.stringify(source)}`)
  }
})

test('the parse with positions gives the same tree, and loses no text', () => {
  for (const [source] of RENDERED) {
    const { tree, lost } = parseWithPositions(source, STATE)
    assert.deepStrictEqual(tree, parseMarkdown(source, STATE), JSON.stringify(source))
    assert.equal(lost, 0, JSON.stringify(source))
  }
})

test('without diagrams a mermaid fence is a plain code block, quoted or not', () => {
  const opts = { ...STATE, diagrams: false }
  assert.equal(
    show(parseMarkdown('```mermaid\ngraph TD\n```', opts)),
    '[codeBlock{lang=undefined onImageClick=fn:openImage}"graph TD"]'
  )
  assert.equal(
    show(parseMarkdown('```js\nx\n```', opts)),
    '[codeBlock{lang="js" onImageClick=fn:openImage}"x"]'
  )
  const quoted = JSON.stringify(parseMarkdown('> ```mermaid\n> graph TD\n> ```', opts))
  assert.doesNotMatch(quoted, /"lang":"mermaid"/)
})

test('the module needs nothing but simple-markdown', () => {
  const source = readFileSync(new URL('./markdownParse.js', import.meta.url), 'utf8')
  const imports = [...source.matchAll(/(?:^|\n)\s*import\s[^'"]*['"]([^'"]+)['"]/g)].map(
    (m) => m[1]
  )
  assert.deepEqual(imports, ['simple-markdown'])
})

test('every kind with its syntax characters', () => {
  for (const [source, expected] of [
    ['**test**', ['strong 0-8 "**test**"', 'marker 0-2 "**"', 'marker 6-8 "**"']],
    [
      '*em* and _em_',
      [
        'em 0-4 "*em*"',
        'marker 0-1 "*"',
        'marker 3-4 "*"',
        'em 9-13 "_em_"',
        'marker 9-10 "_"',
        'marker 12-13 "_"'
      ]
    ],
    ['__u__', ['u 0-5 "__u__"', 'marker 0-2 "__"', 'marker 3-5 "__"']],
    ['~~del~~', ['del 0-7 "~~del~~"', 'marker 0-2 "~~"', 'marker 5-7 "~~"']],
    ['`code`', ['inlineCode 0-6 "`code`"', 'marker 0-1 "`"', 'marker 5-6 "`"']],
    ['``a ` b``', ['inlineCode 0-9 "``a ` b``"', 'marker 0-2 "``"', 'marker 7-9 "``"']],
    [
      '[text](https://example.com)',
      [
        'link 0-27 "[text](https://example.com)"',
        'marker 0-1 "["',
        'marker 5-27 "](https://example.com)"'
      ]
    ],
    ['# h1', ['heading 0-4 "# h1"', 'marker 0-1 "#"']],
    ['> quote', ['blockQuote 0-7 "> quote"', 'marker 0-1 ">"']],
    [
      '```js\nconst a = 1\n```',
      [
        'codeBlock 0-21 "```js\\nconst a = 1\\n```"',
        'marker 0-3 "```"',
        'marker 3-5 "js"',
        'marker 18-21 "```"'
      ]
    ],
    // Indentation makes a code block too; it has no syntax characters to dim.
    ['    indented code', ['codeBlock 0-17 "    indented code"']],
    ['\\*a\\*', ['marker 0-1 "\\\\"', 'marker 3-4 "\\\\"']]
  ]) {
    assert.deepEqual(ranges(source), expected, JSON.stringify(source))
  }
})

test('nested constructs each get their own range and markers', () => {
  assert.deepEqual(ranges('**a *b* c**'), [
    'strong 0-11 "**a *b* c**"',
    'marker 0-2 "**"',
    'em 4-7 "*b*"',
    'marker 4-5 "*"',
    'marker 6-7 "*"',
    'marker 9-11 "**"'
  ])
  assert.deepEqual(ranges('__**x**__'), [
    'u 0-9 "__**x**__"',
    'marker 0-2 "__"',
    'strong 2-7 "**x**"',
    'marker 2-4 "**"',
    'marker 5-7 "**"',
    'marker 7-9 "__"'
  ])
  assert.deepEqual(ranges('~~**x**~~'), [
    'del 0-9 "~~**x**~~"',
    'marker 0-2 "~~"',
    'strong 2-7 "**x**"',
    'marker 2-4 "**"',
    'marker 5-7 "**"',
    'marker 7-9 "~~"'
  ])
  // As it renders: italic around bold.
  assert.deepEqual(ranges('***both***'), [
    'em 0-10 "***both***"',
    'marker 0-1 "*"',
    'strong 1-9 "**both**"',
    'marker 1-3 "**"',
    'marker 7-9 "**"',
    'marker 9-10 "*"'
  ])
})

test('unclosed or malformed constructs get no style at all', () => {
  for (const source of [
    '**a',
    '`a',
    '```\nnever closes',
    '* a *',
    '~~a',
    '__a',
    '_a b',
    '[a](',
    'snake_case_word',
    'mail <a@b.c>',
    'text\n#### four hashes after text',
    '1. list\n2. items',
    '---'
  ]) {
    assert.deepEqual(ranges(source), [], JSON.stringify(source))
  }
})

test('markdown inside inline code or a fence is not styled', () => {
  assert.deepEqual(ranges('`**a** _b_`'), [
    'inlineCode 0-11 "`**a** _b_`"',
    'marker 0-1 "`"',
    'marker 10-11 "`"'
  ])
  assert.deepEqual(ranges('```\n**not bold**\n```'), [
    'codeBlock 0-20 "```\\n**not bold**\\n```"',
    'marker 0-3 "```"',
    'marker 17-20 "```"'
  ])
  assert.deepEqual(ranges('```\n# not heading\n> not quote\n```'), [
    'codeBlock 0-33 "```\\n# not heading\\n> not quote\\n```"',
    'marker 0-3 "```"',
    'marker 30-33 "```"'
  ])
})

test('an escaping backslash is a marker and the escaped character stays plain', () => {
  assert.deepEqual(ranges('**\\*\\***'), [
    'strong 0-8 "**\\\\*\\\\***"',
    'marker 0-2 "**"',
    'marker 2-3 "\\\\"',
    'marker 4-5 "\\\\"',
    'marker 6-8 "**"'
  ])
  assert.deepEqual(ranges('\\# not heading'), ['marker 0-1 "\\\\"'])
  assert.deepEqual(ranges('\\> not quote'), ['marker 0-1 "\\\\"'])
})

test('links: text links with a title, bare URLs, autolinks, inside bold', () => {
  assert.deepEqual(ranges('[**bold** link](https://x.test "title")'), [
    'link 0-39 "[**bold** link](https://x.test \\"title\\")"',
    'marker 0-1 "["',
    'strong 1-9 "**bold**"',
    'marker 1-3 "**"',
    'marker 7-9 "**"',
    'marker 14-39 "](https://x.test \\"title\\")"'
  ])
  // The trailing full stop is not part of the URL, as it renders.
  assert.deepEqual(ranges('see https://example.com/path?q=1.'), [
    'link 4-32 "https://example.com/path?q=1"'
  ])
  assert.deepEqual(ranges('<https://example.com>'), [
    'link 0-21 "<https://example.com>"',
    'marker 0-1 "<"',
    'marker 20-21 ">"'
  ])
  assert.deepEqual(ranges('**<https://a.b>**'), [
    'strong 0-17 "**<https://a.b>**"',
    'marker 0-2 "**"',
    'link 2-15 "<https://a.b>"',
    'marker 2-3 "<"',
    'marker 14-15 ">"',
    'marker 15-17 "**"'
  ])
  // The same text and URL: the markers are found by position, not by search.
  assert.deepEqual(ranges('[a](a)'), ['link 0-6 "[a](a)"', 'marker 0-1 "["', 'marker 2-6 "](a)"'])
  // There are no images; the "!" stays text and the rest is a link.
  assert.deepEqual(ranges('![img](http://a.b/c.png)'), [
    'link 1-24 "[img](http://a.b/c.png)"',
    'marker 1-2 "["',
    'marker 5-24 "](http://a.b/c.png)"'
  ])
})

test('headings of one to four hashes, after text, closing hashes', () => {
  assert.deepEqual(ranges('## h2\ntext'), ['heading 0-5 "## h2"', 'marker 0-2 "##"'])
  assert.deepEqual(ranges('### h3'), ['heading 0-6 "### h3"', 'marker 0-3 "###"'])
  // Four hashes on their own are a heading (it renders at the third size).
  assert.deepEqual(ranges('#### h4'), ['heading 0-7 "#### h4"', 'marker 0-4 "####"'])
  assert.deepEqual(ranges('text\n# heading after text'), [
    'heading 5-25 "# heading after text"',
    'marker 5-6 "#"'
  ])
  assert.deepEqual(ranges('#nospace'), ['heading 0-8 "#nospace"', 'marker 0-1 "#"'])
  assert.deepEqual(ranges('# trailing #'), [
    'heading 0-12 "# trailing #"',
    'marker 0-1 "#"',
    'marker 11-12 "#"'
  ])
  assert.deepEqual(ranges('  # indented'), ['heading 0-12 "  # indented"', 'marker 2-3 "#"'])
})

test('quotes: several lines, after text, across a blank line, nested, with a heading', () => {
  assert.deepEqual(ranges('> line one\n> line two'), [
    'blockQuote 0-21 "> line one\\n> line two"',
    'marker 0-1 ">"',
    'marker 11-12 ">"'
  ])
  assert.deepEqual(ranges('text\n> quote after text'), [
    'blockQuote 5-23 "> quote after text"',
    'marker 5-6 ">"'
  ])
  // One quote holding two paragraphs, as it renders.
  assert.deepEqual(ranges('> a\n\n> b'), [
    'blockQuote 0-8 "> a\\n\\n> b"',
    'marker 0-1 ">"',
    'marker 5-6 ">"'
  ])
  assert.deepEqual(ranges('> > nested'), [
    'blockQuote 0-10 "> > nested"',
    'marker 0-1 ">"',
    'blockQuote 2-10 "> nested"',
    'marker 2-3 ">"'
  ])
  assert.deepEqual(ranges('> # quoted heading'), [
    'blockQuote 0-18 "> # quoted heading"',
    'marker 0-1 ">"',
    'heading 2-18 "# quoted heading"',
    'marker 2-3 "#"'
  ])
})

test('a construct spanning quote lines leaves out the next line’s quote prefix', () => {
  assert.deepEqual(ranges('> **bold\n> across**'), [
    'blockQuote 0-19 "> **bold\\n> across**"',
    'marker 0-1 ">"',
    'strong 2-8 "**bold"',
    'marker 2-4 "**"',
    'marker 9-10 ">"',
    'strong 11-19 "across**"',
    'marker 17-19 "**"'
  ])
  assert.deepEqual(ranges('> `a\n> b`'), [
    'blockQuote 0-9 "> `a\\n> b`"',
    'marker 0-1 ">"',
    'inlineCode 2-4 "`a"',
    'marker 2-3 "`"',
    'marker 5-6 ">"',
    'inlineCode 7-9 "b`"',
    'marker 8-9 "`"'
  ])
  assert.deepEqual(ranges('> ```\n> in quote\n> ```'), [
    'blockQuote 0-22 "> ```\\n> in quote\\n> ```"',
    'marker 0-1 ">"',
    'codeBlock 2-5 "```"',
    'marker 2-5 "```"',
    'marker 6-7 ">"',
    'codeBlock 8-16 "in quote"',
    'marker 17-18 ">"',
    'codeBlock 19-22 "```"',
    'marker 19-22 "```"'
  ])
})

test('fences: after text, blank lines inside, two in a row, closing on the code line, tildes', () => {
  assert.deepEqual(ranges('```\ncode\n```'), [
    'codeBlock 0-12 "```\\ncode\\n```"',
    'marker 0-3 "```"',
    'marker 9-12 "```"'
  ])
  assert.deepEqual(ranges('text\n```\nfence after text\n```'), [
    'codeBlock 5-29 "```\\nfence after text\\n```"',
    'marker 5-8 "```"',
    'marker 26-29 "```"'
  ])
  assert.deepEqual(ranges('```\na\n\nb\n```'), [
    'codeBlock 0-12 "```\\na\\n\\nb\\n```"',
    'marker 0-3 "```"',
    'marker 9-12 "```"'
  ])
  assert.deepEqual(ranges('```\none\n```\n```\ntwo\n```'), [
    'codeBlock 0-11 "```\\none\\n```"',
    'marker 0-3 "```"',
    'marker 8-11 "```"',
    'codeBlock 12-23 "```\\ntwo\\n```"',
    'marker 12-15 "```"',
    'marker 20-23 "```"'
  ])
  assert.deepEqual(ranges('```\nx```'), [
    'codeBlock 0-8 "```\\nx```"',
    'marker 0-3 "```"',
    'marker 5-8 "```"'
  ])
  assert.deepEqual(ranges('~~~\ntilde\n~~~'), [
    'codeBlock 0-13 "~~~\\ntilde\\n~~~"',
    'marker 0-3 "~~~"',
    'marker 10-13 "~~~"'
  ])
  assert.deepEqual(ranges('```mermaid\ngraph TD\n```'), [
    'codeBlock 0-23 "```mermaid\\ngraph TD\\n```"',
    'marker 0-3 "```"',
    'marker 3-10 "mermaid"',
    'marker 20-23 "```"'
  ])
})

test('positions come back through \\r\\n, lone \\r, tabs and form feeds', () => {
  assert.deepEqual(ranges('a\r\nb\r\n**c**'), [
    'strong 6-11 "**c**"',
    'marker 6-8 "**"',
    'marker 9-11 "**"'
  ])
  assert.deepEqual(ranges('a\r**b**'), ['strong 2-7 "**b**"', 'marker 2-4 "**"', 'marker 5-7 "**"'])
  assert.deepEqual(ranges('# head\r\n> quote\r\n'), [
    'heading 0-6 "# head"',
    'marker 0-1 "#"',
    'blockQuote 8-15 "> quote"',
    'marker 8-9 ">"'
  ])
  // A tab is four spaces to the parser, one character in the source.
  assert.deepEqual(ranges('a\t**b**'), ['strong 2-7 "**b**"', 'marker 2-4 "**"', 'marker 5-7 "**"'])
  assert.deepEqual(ranges('**a\tb**'), [
    'strong 0-7 "**a\\tb**"',
    'marker 0-2 "**"',
    'marker 5-7 "**"'
  ])
  // The quote strips one of the tab's four spaces; the tab stays outside the bold.
  assert.deepEqual(ranges('>\t**x**'), [
    'blockQuote 0-7 ">\\t**x**"',
    'marker 0-1 ">"',
    'strong 2-7 "**x**"',
    'marker 2-4 "**"',
    'marker 5-7 "**"'
  ])
  // A leading tab is an indent of four: a code block, as it renders.
  assert.deepEqual(ranges('\t**tab**'), ['codeBlock 0-8 "\\t**tab**"'])
  // The quote takes one of the first tab's spaces; the code block that starts
  // inside that tab's spaces starts with the whole tab.
  assert.deepEqual(ranges('>\t\tcode'), [
    'blockQuote 0-7 ">\\t\\tcode"',
    'marker 0-1 ">"',
    'codeBlock 1-7 "\\t\\tcode"'
  ])
  // The parser drops form feeds; one inside a range stays inside it.
  assert.deepEqual(ranges('a\fb **c**'), [
    'strong 4-9 "**c**"',
    'marker 4-6 "**"',
    'marker 7-9 "**"'
  ])
  assert.deepEqual(ranges('**a\fb**'), [
    'strong 0-7 "**a\\fb**"',
    'marker 0-2 "**"',
    'marker 5-7 "**"'
  ])
  assert.deepEqual(ranges('\f**x**'), ['strong 1-6 "**x**"', 'marker 1-3 "**"', 'marker 4-6 "**"'])
})

test('offsets are UTF-16 code units: emoji and other astral characters before a range', () => {
  assert.deepEqual(ranges('😀 **x**'), ['strong 3-8 "**x**"', 'marker 3-5 "**"', 'marker 6-8 "**"'])
  assert.deepEqual(ranges('👨‍👩‍👧 `c`'), [
    'inlineCode 9-12 "`c`"',
    'marker 9-10 "`"',
    'marker 11-12 "`"'
  ])
  assert.deepEqual(ranges('𝒳 [l](http://a.b)'), [
    'link 3-18 "[l](http://a.b)"',
    'marker 3-4 "["',
    'marker 5-18 "](http://a.b)"'
  ])
})

test('mention tokens and @everyone inside bold, inside code, inside a quote', () => {
  assert.deepEqual(ranges('**<@123> and @everyone**'), [
    'strong 0-24 "**<@123> and @everyone**"',
    'marker 0-2 "**"',
    'marker 22-24 "**"'
  ])
  assert.deepEqual(ranges('`<@123> @everyone`'), [
    'inlineCode 0-18 "`<@123> @everyone`"',
    'marker 0-1 "`"',
    'marker 17-18 "`"'
  ])
  assert.deepEqual(ranges('> <@123> said @everyone'), [
    'blockQuote 0-23 "> <@123> said @everyone"',
    'marker 0-1 ">"'
  ])
  assert.deepEqual(ranges('**@everyone**'), [
    'strong 0-13 "**@everyone**"',
    'marker 0-2 "**"',
    'marker 11-13 "**"'
  ])
})

test('tables are not styled, and what follows a table is', () => {
  assert.deepEqual(ranges('| a | b |\n| - | - |\n| 1 | **2** |\n\nafter **table**'), [
    'strong 41-50 "**table**"',
    'marker 41-43 "**"',
    'marker 48-50 "**"'
  ])
  assert.deepEqual(ranges('a | b\n- | -\n1 | **2**\nafter **x**'), [
    'strong 28-33 "**x**"',
    'marker 28-30 "**"',
    'marker 31-33 "**"'
  ])
})

test('empty, blank, one 50,000-character line, 2,000 lines', () => {
  assert.deepEqual(markdownRanges(''), [])
  assert.deepEqual(markdownRanges(' '), [])
  assert.deepEqual(markdownRanges(' \n\t\n\n  '), [])
  const long = `${'word '.repeat(10_000)}**end**`
  assert.equal(long.length, 50_007)
  assert.deepEqual(ranges(long), [
    'strong 50000-50007 "**end**"',
    'marker 50000-50002 "**"',
    'marker 50005-50007 "**"'
  ])
  const lines = Array.from({ length: 2000 }, (_, i) => `line ${i} **b**`)
  const source = lines.join('\n')
  const strong = markdownRanges(source).filter((r) => r.kind === 'strong')
  assert.equal(strong.length, 2000)
  const last = source.lastIndexOf('**b**')
  assert.deepEqual(strong.at(-1), { from: last, to: last + 5, kind: 'strong' })
  assert.equal(parseWithPositions(source).lost, 0)
})

// ── Generated inputs ──────────────────────────────────────────────────────

// mulberry32: the same inputs on every run.
function random(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

const PIECES = [
  'a', 'b', 'word', ' ', ' ', '  ', '\n', '\n', '\n\n', '*', '**', '_', '__', '~~', '~', '`',
  '``', '```', '~~~', '>', '> ', '#', '# ', '###', '####', '\\', '[', ']', '(', ')', '](',
  'http://a.b', 'https://x.y/z.', '<', '<@1>', '<@123>', '@everyone', '|', '| - |', '-', ':',
  '\t', '\r\n', '\r', '\f', '    ', '😀', 'é', '!', '.', '1.', '"t"'
] // prettier-ignore
const LINE_STARTS = [
  '',
  '',
  '> ',
  '>',
  '> > ',
  '# ',
  '## ',
  '```',
  '```js',
  '    ',
  '\t',
  '| ',
  '  '
]

function generated(count, seed) {
  const next = random(seed)
  const pick = (list) => list[Math.floor(next() * list.length)]
  const out = []
  for (let n = 0; n < count; n++) {
    let source = ''
    if (n % 2) {
      const length = Math.floor(next() * 40)
      for (let i = 0; i < length; i++) source += pick(PIECES)
    } else {
      const lines = 1 + Math.floor(next() * 8)
      const rows = []
      for (let l = 0; l < lines; l++) {
        let line = pick(LINE_STARTS)
        const length = Math.floor(next() * 8)
        for (let i = 0; i < length; i++) line += pick(PIECES)
        rows.push(line)
      }
      source = rows.join('\n')
    }
    out.push(source)
  }
  return out
}

const INPUTS = generated(3000, 20261130)

// simple-markdown driven directly with the same rules, the way the renderer
// called it before the parser moved into this module.
const reference = SimpleMarkdown.parserFor(rules)

test('generated inputs: the tree is the same with positions, without, and from simple-markdown directly', () => {
  for (const source of INPUTS) {
    const message = JSON.stringify(source)
    const plain = parseMarkdown(source, STATE)
    assert.deepStrictEqual(
      plain,
      reference(`${normalizeBlocks(source)}\n\n`, { inline: false, ...STATE }),
      message
    )
    assert.deepStrictEqual(parseWithPositions(source, STATE).tree, plain, message)
    assert.deepStrictEqual(
      parseInlineMarkdown(source, resolveMention),
      reference(source, { inline: true, resolveMention }),
      message
    )
  }
})

const pairsOf = (flat) => {
  const out = []
  for (let i = 0; i < flat.length; i += 2) out.push([flat[i], flat[i + 1]])
  return out
}

// What the syntax characters of each kind look like, given the construct's
// source (its ranges joined) and its markers' source. Judged on what the
// parser reads: it drops form feeds, so one can sit inside any range.
function assertShape(kind, source, markSources, message) {
  const text = source.replace(/\f/g, '')
  const marks = markSources.map((m) => m.replace(/\f/g, ''))
  const [open, close] = [marks[0], marks.at(-1)]
  const paired = { strong: '**', u: '__', del: '~~' }[kind]
  if (paired) {
    assert.deepEqual(marks, [paired, paired], message)
  } else if (kind === 'em') {
    assert.ok(marks.length === 2 && open === close && (open === '*' || open === '_'), message)
  } else if (kind === 'inlineCode') {
    assert.ok(marks.length === 2 && open === close && /^`+$/.test(open), message)
  } else if (kind === 'link') {
    if (marks.length === 0) assert.match(text, /^https?:\/\/\S+$/, message)
    else if (open === '<') assert.deepEqual(marks, ['<', '>'], message)
    else assert.ok(open === '[' && close.startsWith('](') && close.endsWith(')'), message)
  } else if (kind === 'heading') {
    assert.ok(!text.includes('\n') && /^#{1,6}$/.test(open), message)
    assert.ok(text.trimStart().startsWith(open), message)
    if (marks.length > 1) assert.match(close, /^#+$/, message)
  } else if (kind === 'blockQuote') {
    assert.ok(marks.length > 0 && marks.every((m) => m === '>'), message)
    assert.ok(text.trimStart().startsWith('>'), message)
  } else if (kind === 'codeBlock') {
    if (marks.length) {
      assert.match(open, /^(`{3,}|~{3,})$/, message)
      assert.equal(close, open, message)
    } else {
      // An indent of at least four, a tab counting four.
      const indent = /^[ \t]*/.exec(text)[0].replace(/\t/g, '    ')
      assert.ok(indent.length >= 4, message)
    }
  } else {
    assert.fail(`unknown kind ${kind}: ${message}`)
  }
  // The construct starts with its first marker (after a block's indent) and,
  // where it has a closing one, ends with it. A quote's markers start lines.
  if (marks.length) assert.ok(text.trimStart().startsWith(open), message)
  if (marks.length > 1 && kind !== 'blockQuote') assert.ok(text.trimEnd().endsWith(close), message)
}

test('generated inputs: never throws, ranges in bounds, markers inside their construct and shaped like it', () => {
  let constructs = 0
  for (const source of INPUTS) {
    const message = JSON.stringify(source)
    const { spans, lost } = parseWithPositions(source)
    assert.equal(lost, 0, message)
    for (const { kind, pieces, markers } of spans) {
      const all = [...pairsOf(pieces), ...pairsOf(markers)]
      for (const [from, to] of all) {
        assert.ok(Number.isInteger(from) && 0 <= from && from < to && to <= source.length, message)
      }
      const marks = pairsOf(markers).map(([f, t]) => source.slice(f, t))
      if (kind === null) {
        // An escape: its backslash alone.
        assert.deepEqual(pieces, [], message)
        assert.deepEqual(marks, ['\\'], message)
        continue
      }
      constructs++
      for (const [f, t] of pairsOf(markers)) {
        assert.ok(
          pairsOf(pieces).some(([a, b]) => a <= f && t <= b),
          `marker ${f}-${t} outside its ${kind}: ${message}`
        )
      }
      const text = pairsOf(pieces)
        .map(([f, t]) => source.slice(f, t))
        .join('')
      assertShape(kind, text, marks, `${kind}: ${message}`)
    }
    const flat = markdownRanges(source)
    assert.equal(
      flat.length,
      spans.reduce((n, s) => n + (s.pieces.length + s.markers.length) / 2, 0),
      message
    )
  }
  // The inputs reach the constructs at all.
  assert.ok(constructs > 3000, `only ${constructs} constructs in the generated inputs`)
})

test('generated inputs: every kind occurs', () => {
  const seen = new Set()
  for (const source of INPUTS) for (const { kind } of markdownRanges(source)) seen.add(kind)
  assert.deepEqual([...seen].sort(), [
    'blockQuote',
    'codeBlock',
    'del',
    'em',
    'heading',
    'inlineCode',
    'link',
    'marker',
    'strong',
    'u'
  ])
})
