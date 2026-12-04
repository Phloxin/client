// Chat attachment helpers: the server's upload limits, size formatting, the
// composer's pending files, and which files the in-app viewer can show as text.

// The `limits` the connected server advertises in GET /server, read at connect
// (null while disconnected). The server enforces these too, but it rejects an
// oversized upload mid-stream and drops the connection, so the client usually
// sees a reset instead of the error — check before sending.
let serverLimits = null

export function setServerLimits(limits) {
  serverLimits = limits ?? null
}

export function getServerLimits() {
  return serverLimits
}

export function formatBytes(bytes) {
  if (bytes == null || !Number.isFinite(bytes)) return ''
  if (bytes < 1024) return `${bytes} B`
  const units = ['KB', 'MB', 'GB']
  let value = bytes / 1024
  let unit = 0
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024
    unit++
  }
  return `${value >= 100 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`
}

// Split `files` into the ones that fit alongside the `pending` composer
// attachments ({ file } entries) and the ones that would break a server limit.
// Returns { accepted: File[], rejected: [{ file, reason }] }.
export function fitAttachments(pending, files) {
  if (!serverLimits) throw new Error('No server limits: not connected')
  const {
    attachment_bytes: maxAttachmentBytes,
    message_upload_bytes: maxMessageUploadBytes,
    attachments_per_message: maxAttachmentsPerMessage
  } = serverLimits
  let count = pending.length
  let total = pending.reduce((sum, a) => sum + a.file.size, 0)
  const accepted = []
  const rejected = []
  for (const file of files) {
    if (file.size > maxAttachmentBytes) {
      rejected.push({
        file,
        reason: `${file.name} is ${formatBytes(file.size)}; files can be at most ${formatBytes(maxAttachmentBytes)}.`
      })
    } else if (count >= maxAttachmentsPerMessage) {
      rejected.push({
        file,
        reason: `A message can carry at most ${maxAttachmentsPerMessage} files.`
      })
    } else if (total + file.size > maxMessageUploadBytes) {
      rejected.push({
        file,
        reason: `${file.name} would take this message past the ${formatBytes(maxMessageUploadBytes)} upload limit.`
      })
    } else {
      accepted.push(file)
      count++
      total += file.size
    }
  }
  return { accepted, rejected }
}

function requireServerLimits() {
  const limits = getServerLimits()
  if (!limits) throw new Error('No server limits: not connected')
  return limits
}

// The server counts Unicode characters, not UTF-16 units, so an emoji is one.
function charCount(text) {
  return [...text].length
}

// { base, ext } where ext keeps its dot ('.png') or is ''. A name that starts
// with its only dot ('.env') is a hidden file with no extension, and a
// trailing dot has nothing after it to call an extension.
export function splitFileName(name) {
  const dot = name.lastIndexOf('.')
  if (dot <= 0 || dot === name.length - 1) return { base: name, ext: '' }
  return { base: name.slice(0, dot), ext: name.slice(dot) }
}

// Why the server would refuse `name` as an attachment's filename, else null.
// The server checks only the length. A blank name is refused here too, since
// it would leave the file with nothing to show in the timeline.
export function attachmentNameError(name) {
  const max = requireServerLimits().attachment_filename_chars
  const trimmed = name.trim()
  if (!trimmed) return 'The file needs a name.'
  if (charCount(trimmed) > max) return `The name can be at most ${max} characters.`
  return null
}

export function attachmentDescriptionError(description) {
  const max = requireServerLimits().attachment_description_chars
  if (charCount(description) > max) return `The description can be at most ${max} characters.`
  return null
}

// How much of the per-message file count and upload size `pending` uses.
export function attachmentUsage(pending) {
  const limits = requireServerLimits()
  return {
    count: pending.length,
    maxCount: limits.attachments_per_message,
    bytes: pending.reduce((sum, a) => sum + a.file.size, 0),
    maxBytes: limits.message_upload_bytes
  }
}

// `pending` with the entry `id` moved to `toIndex`, or `pending` itself when
// nothing moves, so a no-op does not re-render the composer.
export function moveAttachment(pending, id, toIndex) {
  const from = pending.findIndex((a) => a.id === id)
  if (from < 0) return pending
  const to = Math.min(Math.max(toIndex, 0), pending.length - 1)
  if (from === to) return pending
  const next = pending.slice()
  next.splice(to, 0, ...next.splice(from, 1))
  return next
}

const MARKDOWN_EXTENSIONS = new Set(['md', 'markdown', 'mdown', 'mkd'])

// Plain-text formats worth previewing. Uploaders often send these as
// application/octet-stream (the OS has no MIME mapping for them), so the
// extension is the more reliable signal.
const TEXT_EXTENSIONS = new Set(
  (
    'txt log csv tsv ini cfg conf toml yaml yml json xml html htm css scss js mjs cjs jsx ' +
    'ts tsx py rs go java kt c h cpp hpp cc cs rb php lua sh bash zsh ps1 bat sql nix ' +
    'diff patch srt vtt env gitignore'
  ).split(' ')
)

const TEXT_CONTENT_TYPES = new Set([
  'application/json',
  'application/xml',
  'application/javascript',
  'application/x-sh',
  'application/x-yaml',
  'application/toml'
])

export function fileExtension(name) {
  const dot = name?.lastIndexOf('.') ?? -1
  return dot >= 0 ? name.slice(dot + 1).toLowerCase() : ''
}

// 'markdown' | 'text' when the file viewer can show it, else null.
export function previewKind(name, contentType) {
  const ext = fileExtension(name)
  const type = (contentType || '').split(';')[0].trim().toLowerCase()
  if (MARKDOWN_EXTENSIONS.has(ext) || type === 'text/markdown') return 'markdown'
  if (TEXT_EXTENSIONS.has(ext) || type.startsWith('text/') || TEXT_CONTENT_TYPES.has(type)) {
    return 'text'
  }
  return null
}
