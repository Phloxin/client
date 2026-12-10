// The image viewer's set: every image in the loaded chat feed, oldest first,
// and how a step moves through it. No fetching beyond what the feed holds.

// Next and previous images are fetched ahead up to this size (or when the size
// is not known): a step should not wait, a huge file should not load unasked.
export const PRELOAD_MAX_BYTES = 8 * 1024 * 1024

// URLs an embed in this message shows itself; such an attachment is drawn as
// the embed, not on its own.
function embedUrls(entry) {
  const urls = new Set()
  for (const em of entry.embeds || []) {
    for (const med of [em.image, em.thumbnail, em.video]) if (med?.url) urls.add(med.url)
  }
  return urls
}

// Items in feed order, then on-screen order inside a message: image
// attachments not drawn as an embed, then embed images (`image`, else
// `thumbnail`) for embeds that open in the viewer (`embedOpens`).
export function galleryItems(feed, { embedOpens = () => true } = {}) {
  const items = []
  for (const entry of feed) {
    if (entry.type !== 'message') continue
    const base = { messageId: entry.id, authorId: entry.authorId, ts: entry.ts }
    const hidden = embedUrls(entry)
    for (const a of entry.attachments || []) {
      if (a.kind !== 'image' || hidden.has(a.url)) continue
      items.push({
        ...base,
        key: `${entry.id}:${a.id}`,
        url: a.url,
        name: a.name,
        size: a.size ?? null
      })
    }
    ;(entry.embeds || []).forEach((em, index) => {
      const media = em.image || em.thumbnail
      if (!media?.url || !embedOpens(em)) return
      items.push({
        ...base,
        key: `${entry.id}:e${index}`,
        url: media.url,
        name: em.title || 'image',
        size: null
      })
    })
  }
  return items
}

// The key a step lands on, or null when there is nothing to do. `move` is -1
// (older), 1 (newer), 'first' or 'last'. No wrap-around: the order is time.
// When `key` has left the set, the step counts from `lastIndex`, the place it
// was last seen: newer lands on the item now there, older on the one before.
export function galleryStep(items, key, lastIndex, move) {
  if (!items.length) return null
  const at = items.findIndex((it) => it.key === key)
  let next
  if (move === 'first') next = 0
  else if (move === 'last') next = items.length - 1
  else if (at >= 0) next = at + move
  else next = Math.min(items.length - 1, Math.max(0, move > 0 ? lastIndex : lastIndex - 1))
  if (next < 0 || next >= items.length || next === at) return null
  return items[next].key
}

export const shouldPreload = (size) => size == null || size <= PRELOAD_MAX_BYTES

const ITEM_FIELDS = ['key', 'url', 'name', 'author', 'ts', 'size']

// Whether two sets show the same images the same way, so a rebuilt list that
// changed nothing can be dropped in favour of the one the viewer already has.
export function sameItems(a, b) {
  if (a === b) return true
  if (!a || !b || a.length !== b.length) return false
  return a.every((it, i) => ITEM_FIELDS.every((f) => it[f] === b[i][f]))
}
