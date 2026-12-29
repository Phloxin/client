const b64 = (buf) => { let s = ''; const a = new Uint8Array(buf); for (let i = 0; i < a.length; i++) s += String.fromCharCode(a[i]); return btoa(s); };
(async () => {
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ video: { width: 1280, height: 720, frameRate: 30 }, audio: false });
    const track = stream.getVideoTracks()[0];
    const pc1 = new RTCPeerConnection();
    const pc2 = new RTCPeerConnection();
    pc1.onicecandidate = (e) => e.candidate && pc2.addIceCandidate(e.candidate);
    pc2.onicecandidate = (e) => e.candidate && pc1.addIceCandidate(e.candidate);
    const tr = pc1.addTransceiver(track, { direction: 'sendonly', sendEncodings: [{ scalabilityMode: 'L3T3_KEY', maxBitrate: 2500000 }] });
    const vp9 = RTCRtpSender.getCapabilities('video').codecs.filter((c) => c.mimeType === 'video/VP9' && (c.sdpFmtpLine || '').includes('profile-id=0'));
    console.log('INFO codecs ' + JSON.stringify(vp9));
    tr.setCodecPreferences(vp9);
    const worker = new Worker('worker.js');
    tr.sender.transform = new RTCRtpScriptTransform(worker, { role: 'sender' });
    worker.onmessage = (m) => {
      const d = m.data;
      if (d.done) { console.log('DONE'); return; }
      if (d.note) { console.log('INFO ' + d.note); return; }
      const { bytes, ...meta } = d;
      console.log('FRAME ' + JSON.stringify({ ...meta, data: b64(bytes) }));
    };
    pc2.ontrack = (e) => {
      e.receiver.transform = new RTCRtpScriptTransform(worker, { role: "receiver" });
    };
    const offer = await pc1.createOffer();
    await pc1.setLocalDescription(offer);
    await pc2.setRemoteDescription(offer);
    const answer = await pc2.createAnswer();
    await pc2.setLocalDescription(answer);
    await pc1.setRemoteDescription(answer);
    setTimeout(async () => {
      const stats = await pc1.getStats();
      stats.forEach((s) => { if (s.type === 'outbound-rtp') console.log('INFO outbound ' + JSON.stringify({ scalabilityMode: s.scalabilityMode, encoder: s.encoderImplementation, w: s.frameWidth, h: s.frameHeight, frames: s.framesEncoded })); });
    }, 4000);
  } catch (e) {
    console.log('FATAL ' + e);
  }
})();
