// Credential redaction for the diagnostics log, shared by the main process and the renderer's
// forwarder. The renderer bundles this module, so it stays free of Node and Electron APIs.
// Each side keeps its own length limit and its own formatting of the redacted values.

const REDACTED_KEYS = /token|password|secret|authorization|cookie/i

export function createRedactor(maxLength) {
  function redactString(value) {
    return String(value)
      .slice(0, maxLength)
      .replace(/(authorization\s*[:=]\s*bearer\s+)[^\s,;]+/gi, '$1[redacted]')
      .replace(/(bearer\s+)[a-z0-9._~+/=-]+/gi, '$1[redacted]')
      .replace(/([?&](?:access_?token|token|password|secret)=)[^&#\s]+/gi, '$1[redacted]')
      .replace(
        /(["'](?:access_?token|token|password|secret)["']\s*:\s*["'])[^"']+/gi,
        '$1[redacted]'
      )
      .replace(/:\/\/([^/:\s]+):([^@/\s]+)@/g, '://$1:[redacted]@')
  }

  // A copy of `value` that is safe to format: strings redacted, Errors flattened to plain
  // objects, values under credential-like keys replaced, and cycles cut.
  function redactValue(value, seen = new WeakSet()) {
    if (value instanceof Error) {
      if (seen.has(value)) return '[Circular Error]'
      seen.add(value)
      return {
        name: value.name,
        message: redactString(value.message),
        stack: value.stack ? redactString(value.stack) : undefined,
        ...(value.cause ? { cause: redactValue(value.cause, seen) } : {})
      }
    }
    if (typeof value === 'string') return redactString(value)
    if (value == null || typeof value !== 'object') return value
    if (seen.has(value)) return '[Circular]'
    seen.add(value)
    if (Array.isArray(value)) return value.map((entry) => redactValue(entry, seen))

    const output = {}
    for (const [key, entry] of Object.entries(value)) {
      output[key] = REDACTED_KEYS.test(key) ? '[redacted]' : redactValue(entry, seen)
    }
    return output
  }

  return { redactString, redactValue }
}
