import { useEffect, useMemo, useState } from 'react'
import { formatBytes } from '../lib/attachments'
import { createPreviewCache, previewLines, readTextPrefix } from '../lib/textPreview'

// Enough for a glance, small enough that a timeline full of logs stays cheap.
const PREVIEW_MAX_BYTES = 64 * 1024

// Keyed by attachment id, so switching channels and back does not fetch again.
const cache = createPreviewCache(100)

// The start of a text attachment, shown under its card in the timeline.
// eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
export default function TextAttachmentPreview({ attachment, onOpenViewer }) {
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  const { id, url } = attachment
  const [preview, setPreview] = useState(() => cache.get(id) ?? null)
  const [failed, setFailed] = useState(false)
  const [expanded, setExpanded] = useState(false)

  useEffect(() => {
    if (cache.get(id)) return
    const controller = new AbortController()
    fetch(url, { signal: controller.signal })
      .then(async (res) => {
        if (!res.ok) throw new Error(`Server responded ${res.status}`)
        const result = await readTextPrefix(res, PREVIEW_MAX_BYTES)
        cache.set(id, result)
        setPreview(result)
      })
      .catch((err) => {
        if (controller.signal.aborted) return
        console.error('[TextAttachmentPreview] Failed to load preview:', err)
        setFailed(true)
      })
    return () => controller.abort()
  }, [id, url])

  const lines = useMemo(() => (preview ? previewLines(preview.text) : null), [preview])

  if (failed || preview?.text === '') return null
  // Holds the collapsed height until the text arrives, so the timeline does not move.
  if (!lines) {
    return (
      <div className="chat-attachment-text" aria-hidden="true">
        <pre className="chat-attachment-text-body chat-attachment-text-loading" />
      </div>
    )
  }

  return (
    <div className={`chat-attachment-text${expanded ? ' expanded' : ''}`}>
      <pre className="chat-attachment-text-body">{expanded ? lines.full : lines.head}</pre>
      {preview.truncated && (expanded || !lines.more) && (
        <div className="chat-attachment-text-note">
          Showing the first {formatBytes(PREVIEW_MAX_BYTES)}.{' '}
          <button type="button" className="chat-attachment-text-link" onClick={onOpenViewer}>
            Preview
          </button>{' '}
          shows more.
        </div>
      )}
      {lines.more && (
        <button
          type="button"
          className="chat-attachment-text-toggle"
          aria-expanded={expanded}
          onClick={() => setExpanded((e) => !e)}
        >
          {expanded ? 'Show less' : 'Show more'}
        </button>
      )}
    </div>
  )
}
