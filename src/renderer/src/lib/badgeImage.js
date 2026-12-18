// The count as Windows shows it over the taskbar icon, which takes a picture: a red
// disc with the number. Windows shows it at 16 px times the display scale.
const SIZE = 32
const FILL = '#ed4245'

export const badgeText = (count) => (count > 9 ? '9+' : String(count))

// A PNG data URL.
export function drawBadge(count) {
  const canvas = document.createElement('canvas')
  canvas.width = SIZE
  canvas.height = SIZE
  const ctx = canvas.getContext('2d')
  ctx.fillStyle = FILL
  ctx.beginPath()
  ctx.arc(SIZE / 2, SIZE / 2, SIZE / 2, 0, Math.PI * 2)
  ctx.fill()

  const text = badgeText(count)
  ctx.fillStyle = '#fff'
  ctx.font = `700 ${text.length > 1 ? 20 : 25}px "Segoe UI", sans-serif`
  ctx.textAlign = 'center'
  // Centred on the glyphs themselves: 'middle' sits digits a little low.
  const box = ctx.measureText(text)
  const y = (SIZE + box.actualBoundingBoxAscent - box.actualBoundingBoxDescent) / 2
  ctx.fillText(text, SIZE / 2, y)
  return canvas.toDataURL('image/png')
}
