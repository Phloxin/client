// Natural size of a rendered Mermaid diagram and the bounded preview a large
// one gets in the chat feed. Read from the SVG string rather than measured
// after layout, so a block never renders tall and collapses a frame later
// (the feed's bottom pin would jump).

// The 640px block cap less its 12px padding and 1px border on each side.
export const PREVIEW_MAX_WIDTH = 614
export const PREVIEW_MAX_HEIGHT = 320
// Below half size node labels stop being readable, so a tall diagram is
// cropped instead of shrunk further.
export const PREVIEW_MIN_SCALE = 0.5

// Only the root tag: markers and nested svgs carry viewBoxes of their own.
export function diagramSize(svg) {
  const rootTag = /<svg\b[^>]*>/i.exec(svg)?.[0]
  if (!rootTag) return null
  const viewBox = /\sviewBox\s*=\s*(["'])([^"']*)\1/i.exec(rootTag)?.[2]
  if (!viewBox) return null
  const [, , width, height] = viewBox
    .trim()
    .split(/[\s,]+/)
    .map(Number)
  if (!(Number.isFinite(width) && width > 0 && Number.isFinite(height) && height > 0)) return null
  return { width, height }
}

// null when the diagram fits the preview box at natural size. Otherwise the
// preview's width in pixels and whether its height still overflows the box.
// The height limit may shrink a diagram only down to half size, so a tall
// narrow one doesn't become a thin strip; the width limit has no floor, since
// a wider diagram can't be shown at all.
export function previewLayout(size) {
  if (!size) return null
  const { width, height } = size
  if (width <= PREVIEW_MAX_WIDTH && height <= PREVIEW_MAX_HEIGHT) return null
  const widthFit = Math.min(1, PREVIEW_MAX_WIDTH / width)
  const scale = Math.max(
    Math.min(widthFit, PREVIEW_MAX_HEIGHT / height),
    Math.min(widthFit, PREVIEW_MIN_SCALE)
  )
  return {
    width: Math.round(width * scale),
    // Half a pixel of slack so float error on an exact fit isn't a crop.
    cropped: height * scale > PREVIEW_MAX_HEIGHT + 0.5
  }
}
