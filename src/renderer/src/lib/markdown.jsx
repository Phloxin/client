import SimpleMarkdown from 'simple-markdown'
import hljs from 'highlight.js/lib/core'
import javascript from 'highlight.js/lib/languages/javascript'
import typescript from 'highlight.js/lib/languages/typescript'
import python from 'highlight.js/lib/languages/python'
import json from 'highlight.js/lib/languages/json'
import bash from 'highlight.js/lib/languages/bash'
import css from 'highlight.js/lib/languages/css'
import xml from 'highlight.js/lib/languages/xml'
import rust from 'highlight.js/lib/languages/rust'
import go from 'highlight.js/lib/languages/go'
import java from 'highlight.js/lib/languages/java'
import c from 'highlight.js/lib/languages/c'
import cpp from 'highlight.js/lib/languages/cpp'
import csharp from 'highlight.js/lib/languages/csharp'
import sql from 'highlight.js/lib/languages/sql'
import mdLang from 'highlight.js/lib/languages/markdown'
import yaml from 'highlight.js/lib/languages/yaml'
import 'highlight.js/styles/github-dark.css'
import { parseInlineMarkdown, parseMarkdown } from './markdownParse'
import { MermaidBlock } from './mermaidBlock'

// Rendering of the chat markdown dialect, which markdownParse.js defines.
//
// We use simple-markdown only to *parse* (text → AST) and render the AST to
// React ourselves with real JSX. simple-markdown's own react output hand-builds
// element objects with an older React `$$typeof`, which React 19 rejects;
// rendering via JSX here goes through the app's own React 19 runtime instead.
//
// XSS-safe by construction: output is React elements (no dangerouslySetInnerHTML
// on raw user text), link targets pass through sanitizeUrl, and there are two
// HTML injections: highlight.js output, safe because hljs HTML-escapes the code,
// and Mermaid's SVG (mermaidBlock.jsx), safe because Mermaid sanitizes it with its
// bundled DOMPurify under securityLevel 'strict', which also strips click
// handlers and scripts.

// Register a focused language set (each also registers its own aliases, e.g.
// js → javascript, py → python, sh → bash, html → xml).
for (const [name, lang] of [
  ['javascript', javascript],
  ['typescript', typescript],
  ['python', python],
  ['json', json],
  ['bash', bash],
  ['css', css],
  ['xml', xml],
  ['rust', rust],
  ['go', go],
  ['java', java],
  ['c', c],
  ['cpp', cpp],
  ['csharp', csharp],
  ['sql', sql],
  ['markdown', mdLang],
  ['yaml', yaml]
]) {
  hljs.registerLanguage(name, lang)
}

// Highlighting runs inside MessageText's memoized render, so a separate React
// component and hook would add work without avoiding any repeated parsing.
// Also used by the file viewer. Returns escaped HTML, or null for a language
// that isn't registered.
export function highlightCode(code, lang) {
  if (!lang || !hljs.getLanguage(lang)) return null
  try {
    return hljs.highlight(code, { language: lang, ignoreIllegals: true }).value
  } catch {
    return null
  }
}

const alignStyle = (align) => (align ? { textAlign: align } : undefined)

function renderNodes(nodes) {
  if (nodes == null) return null
  if (typeof nodes === 'string') return nodes
  return nodes.map((node, i) => renderNode(node, i))
}

function renderNode(node, key) {
  switch (node.type) {
    case 'text':
      return node.content
    case 'mention':
      return (
        <span key={key} className="chat-mention">
          @{node.name}
        </span>
      )
    case 'everyone':
      return (
        <span key={key} className="chat-mention">
          @everyone
        </span>
      )
    case 'strong':
      return <strong key={key}>{renderNodes(node.content)}</strong>
    case 'em':
      return <em key={key}>{renderNodes(node.content)}</em>
    case 'u':
      return <u key={key}>{renderNodes(node.content)}</u>
    case 'del':
      return <del key={key}>{renderNodes(node.content)}</del>
    case 'inlineCode':
      return (
        <code key={key} className="chat-inline-code">
          {node.content}
        </code>
      )
    case 'br':
      return <br key={key} />
    case 'newline':
      return null
    case 'heading': {
      // Discord caps headings at three sizes.
      const level = Math.min(node.level || 1, 3)
      return (
        <div key={key} className={`chat-md-heading chat-md-h${level}`}>
          {renderNodes(node.content)}
        </div>
      )
    }
    case 'link':
      return (
        <a
          key={key}
          href={SimpleMarkdown.sanitizeUrl(node.target) ?? '#'}
          target="_blank"
          rel="noreferrer noopener"
          className="chat-link"
        >
          {renderNodes(node.content)}
        </a>
      )
    case 'codeBlock': {
      if (node.lang?.toLowerCase() === 'mermaid') {
        return <MermaidBlock key={key} code={node.content} onOpen={node.onImageClick} />
      }
      const highlighted = highlightCode(node.content, node.lang)
      return (
        <pre key={key}>
          {highlighted != null ? (
            // Safe: hljs.highlight HTML-escapes the code; only its own <span>
            // wrappers are added.
            <code
              className={`hljs language-${node.lang}`}
              dangerouslySetInnerHTML={{ __html: highlighted }}
            />
          ) : (
            <code className="hljs">{node.content}</code>
          )}
        </pre>
      )
    }
    case 'blockQuote':
      return <blockquote key={key}>{renderNodes(node.content)}</blockquote>
    case 'table':
      return (
        <table key={key} className="chat-md-table">
          <thead>
            <tr>
              {node.header.map((cell, ci) => (
                <th key={ci} style={alignStyle(node.align[ci])}>
                  {renderNodes(cell)}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {node.cells.map((row, ri) => (
              <tr key={ri}>
                {row.map((cell, ci) => (
                  <td key={ci} style={alignStyle(node.align[ci])}>
                    {renderNodes(cell)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      )
    case 'paragraph':
      return (
        <div key={key} className="paragraph">
          {renderNodes(node.content)}
        </div>
      )
    default:
      return typeof node.content === 'string' ? node.content : renderNodes(node.content)
  }
}

// Parse a message string into React nodes. Soft (single) newlines are preserved
// by the .chat-message-text { white-space: pre-wrap } styling; blank lines split
// paragraphs.
// `diagrams: false` shows a ```mermaid fence as plain code instead of drawing it.
export function renderMarkdown(source, resolveMention, onImageClick, { diagrams = true } = {}) {
  if (!source) return null
  return renderNodes(parseMarkdown(source, { resolveMention, onImageClick, diagrams }))
}

// Same rules, inline only: links (bare or `[text](url)`), emphasis and code,
// but no headings, code blocks, quotes or tables. For the one-line slots that
// show user text outside the message list — channel descriptions and status
// messages — where a link should still be clickable but a heading would blow
// the layout apart.
export function renderInlineMarkdown(source, resolveMention) {
  if (!source) return null
  return renderNodes(parseInlineMarkdown(source, resolveMention))
}
