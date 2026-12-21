// The sender's transform: every frame's metadata and bytes to the page, the frame passed on.
// The receiver's: asks for key frames at about 2 s and 3.2 s.
const start = performance.now();
let done = false;
onrtctransform = (event) => {
  const t = event.transformer;
  if (t.options.role === 'receiver') {
    let asked = 0;
    let dropping = 0;
    const pass = new TransformStream({
      transform(frame, ctl) {
        const el = performance.now() - start;
        if ((asked === 0 && el > 2000) || (asked === 1 && el > 3200)) {
          asked += 1;
          if (typeof t.sendKeyFrameRequest === 'function') {
            t.sendKeyFrameRequest().then(() => postMessage({ note: 'key frame request ' + asked + ' at ' + Math.round(el) + ' ms' }), (e) => postMessage({ note: 'sendKeyFrameRequest failed: ' + e }));
          } else {
            dropping = 5;
            postMessage({ note: 'no sendKeyFrameRequest: dropping 5 frames at ' + Math.round(el) + ' ms' });
          }
        }
        if (dropping > 0) { dropping -= 1; return; }
        ctl.enqueue(frame);
      },
    });
    t.readable.pipeThrough(pass).pipeTo(t.writable);
    return;
  }
  const pass = new TransformStream({
    transform(frame, ctl) {
      const md = frame.getMetadata();
      const bytes = frame.data.slice(0);
      if (!done) {
        postMessage({ ts: md.rtpTimestamp, spatial: md.spatialIndex, temporal: md.temporalIndex, type: frame.type, width: md.width, height: md.height, frameId: md.frameId, deps: md.dependencies, bytes }, [bytes]);
      }
      ctl.enqueue(frame);
      if (!done && performance.now() - start > 4500) { done = true; postMessage({ done: true }); }
    },
  });
  t.readable.pipeThrough(pass).pipeTo(t.writable);
};
