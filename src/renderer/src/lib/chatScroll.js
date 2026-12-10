// Scroll arithmetic for the chat list: which row to hold still while the list
// changes, where to put it back, and when to ask for the next page.

// Distance from an end of the list, in px, under which the next page that way
// is asked for: far enough ahead that the loader is rarely on screen.
export const EDGE_LOAD_PX = 400

// The row to hold still: the first whose bottom is below the scrollport's top,
// and how far its top sits below that edge (negative when it starts above).
// While older pages can still land (`atStart` false), never the list's first
// row when another follows: its day divider and author header depend on the
// row before it, so a page landing above can remove them and move its text
// within the row; the row after it holds still. At the start nothing lands
// above it, and holding it keeps the channel's beginning in view when it grows.
// `rows` are in display order; `measure(row)` gives `{ id, top, bottom }` in
// the same coordinates as `viewTop`. Rows stack, so a binary search finds it
// without measuring every row.
export function pickAnchor(rows, viewTop, measure = (row) => row, { atStart = false } = {}) {
  let lo = 0
  let hi = rows.length
  while (lo < hi) {
    const mid = (lo + hi) >> 1
    if (measure(rows[mid]).bottom > viewTop) hi = mid
    else lo = mid + 1
  }
  if (lo === rows.length) return null
  const { id, top } = measure(rows[lo === 0 && !atStart && rows.length > 1 ? 1 : lo])
  return { id, offset: top - viewTop }
}

const clamp = (value, min, max) => Math.min(Math.max(value, min), Math.max(min, max))

// The scrollTop that puts the anchor row, whose top is now at `rowTop`, back
// at `offset` below the scrollport's top (`viewTop`). `takenAt` is the
// scrollTop when the anchor was taken: a scroll since then that the list has
// not reported yet moves the anchor with it, so a restore never pulls the
// list back against the user.
export function anchoredTop({
  scrollTop,
  rowTop,
  viewTop,
  offset,
  takenAt = scrollTop,
  maxScrollTop
}) {
  const wanted = offset - (scrollTop - takenAt)
  return clamp(scrollTop + rowTop - viewTop - wanted, 0, maxScrollTop)
}

// How far down the scrollport the unread divider lands, as a share of its
// height: high enough that the unread messages below it fill the view, low
// enough that a little of what came before stays as context.
export const UNREAD_LANDING_AT = 0.3

// The scrollTop that puts a target whose top is now at `targetTop` at `at`
// (a share of `viewHeight`) below the scrollport's top (`viewTop`), as far as
// the list can scroll.
export function landingTop({
  scrollTop,
  targetTop,
  viewTop,
  viewHeight,
  maxScrollTop,
  at = UNREAD_LANDING_AT
}) {
  return clamp(scrollTop + targetTop - viewTop - viewHeight * at, 0, maxScrollTop)
}

// Which end of the window to load next, if any: 'older' near the top while
// the channel's start is not held, 'newer' near the bottom while the present
// is not. One request at a time, and an end whose last request failed waits
// for Retry. With both ends due (a window shorter than the scrollport), the
// nearer one goes first.
export function edgeToLoad({ scrollTop, scrollHeight, clientHeight }, win, hasRows) {
  if (!hasRows || win.loading) return null
  const toTop = scrollTop
  const toBottom = scrollHeight - clientHeight - scrollTop
  const older = !win.atStart && win.error !== 'older' && toTop < EDGE_LOAD_PX
  const newer = !win.atLatest && win.error !== 'newer' && toBottom < EDGE_LOAD_PX
  if (older && newer) return toBottom < toTop ? 'newer' : 'older'
  if (older) return 'older'
  return newer ? 'newer' : null
}
