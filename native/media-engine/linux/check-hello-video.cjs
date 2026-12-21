// Reads the sidecar's `hello` line from standard input and checks what a build that receives video
// must say in it: a `video` object whose `decode` lists H264, H264High, VP9 and AV1, each with
// `software: true` (the build has the decoder; native/media-engine/PROTOCOL.md, "Finding video").
// `hardware` and `surfaces` depend on the machine the sidecar runs on and are not checked.
// Exits 1 and says why when the line does not hold it.
'use strict'

const wanted = ['H264', 'H264High', 'VP9', 'AV1']
const fail = (why) => {
  console.error(`hello.video: ${why}`)
  process.exit(1)
}

let hello
try {
  hello = JSON.parse(require('node:fs').readFileSync(0, 'utf8')).hello
} catch (e) {
  fail(`not a hello line (${e.message})`)
}
const video = hello && hello.video
if (!video || typeof video !== 'object') fail('no video object (built without the video feature?)')
if (!Array.isArray(video.decode)) fail('video.decode is not an array')
for (const codec of wanted) {
  const entry = video.decode.find((d) => d && d.codec === codec)
  if (!entry) fail(`${codec} is not listed in video.decode`)
  if (entry.software !== true) fail(`${codec} has no software decoder`)
}
console.log(`hello.video: ${wanted.join(', ')} decode in software`)
