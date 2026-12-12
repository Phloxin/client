// Reading text attachments for the file viewer and the inline preview in the
// timeline.

// Read at most `limit` bytes of the response as UTF-8 and cancel the rest of
// the download. A multi-byte character cut at the limit stays buffered in the
// streaming decoder rather than turning into a replacement glyph.
export async function readTextPrefix(res, limit) {
  const reader = res.body.getReader()
  const decoder = new TextDecoder()
  let text = ''
  let received = 0
  for (;;) {
    const { done, value } = await reader.read()
    if (done) return { text: text + decoder.decode(), truncated: false }
    if (received + value.length > limit) {
      text += decoder.decode(value.subarray(0, limit - received), { stream: true })
      reader.cancel().catch(() => {})
      return { text, truncated: true }
    }
    received += value.length
    text += decoder.decode(value, { stream: true })
  }
}

export const PREVIEW_LINES = 6

// The first `max` lines of `text` and all of it, both with `\n` line endings,
// and whether there are more than `max` lines. A final line break does not
// start another line.
export function previewLines(text, max = PREVIEW_LINES) {
  const lines = text.split(/\r?\n/)
  if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop()
  return {
    head: lines.slice(0, max).join('\n'),
    full: lines.join('\n'),
    more: lines.length > max
  }
}

// A map that holds at most `cap` entries and drops the oldest one past that.
export function createPreviewCache(cap) {
  const entries = new Map()
  return {
    get: (key) => entries.get(key),
    set(key, value) {
      entries.delete(key)
      entries.set(key, value)
      if (entries.size > cap) entries.delete(entries.keys().next().value)
    }
  }
}
