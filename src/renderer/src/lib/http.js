// The renderer's fetch: stamps the API version, reports a 426 from the active
// server, and logs requests for diagnosing connectivity and API failures. Keep
// the logger safe to leave enabled: credentials and auth material are redacted
// before anything reaches the console.

import { API_VERSION, apiBase } from './serverConfig.js'

const API_VERSION_HEADER = 'Pylon-Api-Version'

let updateRequiredHandler = null

// Called on any 426: the server no longer accepts this client's API version.
// One handler at a time. Passing null removes it.
export function setUpdateRequiredHandler(cb) {
  updateRequiredHandler = cb
}

const SENSITIVE_KEY =
  /(authorization|cookie|password|passphrase|refresh[_-]?token|access[_-]?token|id[_-]?token|secret|api[_-]?key)/i
const MAX_BODY_LOG_LENGTH = 4000
const HTTP_LOGGING_ENABLED = import.meta.env?.DEV === true

function redact(value) {
  if (Array.isArray(value)) return value.map(redact)
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [
        key,
        SENSITIVE_KEY.test(key) ? '[REDACTED]' : redact(item)
      ])
    )
  }
  return value
}

// JSON redacted, anything else cut to MAX_BODY_LOG_LENGTH.
function loggableText(text) {
  try {
    return redact(JSON.parse(text))
  } catch {
    return text.length > MAX_BODY_LOG_LENGTH ? `${text.slice(0, MAX_BODY_LOG_LENGTH)}…` : text
  }
}

function safeBody(body) {
  if (!body) return undefined
  if (typeof body !== 'string') return '[non-text body]'
  return loggableText(body)
}

function safeHeaders(headers) {
  const safe = {}
  for (const [key, value] of new Headers(headers)) {
    safe[key] = SENSITIVE_KEY.test(key) ? '[REDACTED]' : value
  }
  return safe
}

async function logResponse(response, method, url, startedAt) {
  const contentType = response.headers.get('content-type') || ''
  let body
  if (contentType.includes('json') || contentType.startsWith('text/')) {
    const text = await response
      .clone()
      .text()
      .catch(() => '')
    if (text) body = loggableText(text)
  }
  console.debug('[HTTP] response', {
    method,
    url,
    status: response.status,
    ok: response.ok,
    duration_ms: Date.now() - startedAt,
    ...(body === undefined ? {} : { body })
  })
}

// Drop-in fetch wrapper. Packaged builds skip body cloning entirely and retain
// only compact method/status/URL metadata when a request actually fails.
export async function httpFetch(input, options = {}) {
  const versioned = withApiVersion(input, options)
  const response = HTTP_LOGGING_ENABLED
    ? await loggedHttpFetch(input, versioned)
    : await productionHttpFetch(input, versioned)
  if (response.status === 426 && isActiveServer(input)) updateRequiredHandler?.()
  return response
}

// The options of a request whose body is `body` as JSON.
export function jsonInit(method, body) {
  return { method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }
}

// `input` when fetch was handed a Request, else null.
const requestOf = (input) =>
  typeof Request !== 'undefined' && input instanceof Request ? input : null

const urlOf = (input) => requestOf(input)?.url ?? input?.url ?? String(input)

// A 426 from a server we are not connected to, such as the register form's, is
// reported by its caller instead.
function isActiveServer(input) {
  try {
    return new URL(urlOf(input)).origin === new URL(apiBase()).origin
  } catch {
    return false
  }
}

// A caller-supplied version wins.
function withApiVersion(input, options) {
  const headers = new Headers(options.headers ?? requestOf(input)?.headers)
  if (headers.has(API_VERSION_HEADER)) return options
  headers.set(API_VERSION_HEADER, String(API_VERSION))
  return { ...options, headers }
}

function productionSafeUrl(input) {
  try {
    const url = new URL(urlOf(input))
    return `${url.origin}${url.pathname}`
  } catch {
    return '[invalid URL]'
  }
}

async function productionHttpFetch(input, options) {
  const request = requestOf(input)
  const method = String(options?.method || request?.method || 'GET').toUpperCase()
  const url = productionSafeUrl(input)
  try {
    const response = await fetch(input, options)
    if (response.status >= 500 || [401, 403, 429].includes(response.status)) {
      console.warn('[HTTP] Request failed:', { method, url, status: response.status })
    }
    return response
  } catch (error) {
    console.error('[HTTP] Network request failed:', { method, url, error })
    throw error
  }
}

async function loggedHttpFetch(input, options) {
  const request = requestOf(input)
  const url = urlOf(input)
  const method = options.method || request?.method || 'GET'
  const upperMethod = method.toUpperCase()
  const startedAt = Date.now()

  console.debug('[HTTP] request', {
    method: upperMethod,
    url,
    headers: safeHeaders(options.headers ?? request?.headers),
    ...(options.body === undefined ? {} : { body: safeBody(options.body) })
  })

  try {
    const response = await fetch(input, options)
    // Keep logging independent of response consumption and avoid delaying the
    // request caller while the diagnostic clone is read.
    logResponse(response, upperMethod, url, startedAt).catch((error) =>
      console.debug('[HTTP] response logging failed', error)
    )
    return response
  } catch (error) {
    console.debug('[HTTP] network error', {
      method: upperMethod,
      url,
      duration_ms: Date.now() - startedAt,
      error: error instanceof Error ? error.message : String(error)
    })
    throw error
  }
}
