// Frame decryption on the receiving side, as the client's E2EE worker does it: each sender's
// frames open with that sender's own key of the epoch the frame's trailer names, so frames sent
// just before a key change still open while their epoch's key is kept. Whatever kid a frame
// carries (the sender's own process or one of its native engines), it opens with the sender's key,
// and its counters are checked for replays apart from every other kid's.
//
// The session's thread opens Opus packets and each video sink's worker opens pictures, all with
// one decryptor per sender (one replay window across its sinks). Each sender has a lock of its
// own, held for one decryption and nothing else, so no worker waits for another sender's picture.
// The session's thread does wait, with everything it has to do, when a voice packet it opens is of a
// sender whose picture a worker is opening just then: for that one decryption at most, measured for
// H264 at 0.16 ms for 100 kB, 1.7 ms for 1.1 MB (a large key picture of a 4K share) and 3.5 ms for
// 2.2 MB.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use pylon_e2ee::{Codec, Decryptor, Format, FrameError, Source};
use serde::Serialize;

use crate::KEY_LEN;

/// How far behind the newest counter of an (epoch, kid) a frame may arrive before it counts as a
/// replay, as in the client's worker.
pub(crate) const REPLAY_WINDOW: u32 = 1024;

/// One sender's keys, by epoch, and the decryptor made from them while any of its sinks is open.
#[derive(Default)]
struct SenderKeys {
    keys: Vec<(Format, u8, [u8; KEY_LEN])>,
    decryptor: Option<Decryptor>,
    /// How often a key was set.
    times_set: u64,
}

impl SenderKeys {
    fn decryptor(&mut self) -> &mut Decryptor {
        let keys = &self.keys;
        self.decryptor.get_or_insert_with(|| {
            let mut decryptor = Decryptor::new(REPLAY_WINDOW);
            for (format, epoch, key) in keys {
                decryptor.set_key(*format, *epoch, key);
            }
            decryptor
        })
    }
}

/// A sender's keys behind the sender's own lock.
type Slot = Arc<Mutex<SenderKeys>>;

/// Every sender's keys. One decryptor per sender, shared by all of its sinks (its microphone, its
/// stream's audio, its webcam and its stream's pictures), as the worker keeps one per sender: the
/// sender seals all of its sources with one counter.
#[derive(Default)]
pub(crate) struct Keys {
    /// Locked only to find or change a sender's slot, never while a frame is opened.
    senders: Mutex<HashMap<u64, Slot>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A thread that panicked in a decryption left the keys as they were: each change is whole.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Keys {
    fn slot(&self, sender: u64) -> Slot {
        lock(&self.senders).entry(sender).or_default().clone()
    }

    /// Sets `sender`'s key of `epoch`, replacing one of the same epoch and the replay windows of it.
    pub fn set_key(&self, sender: u64, format: Format, epoch: u8, key: [u8; KEY_LEN]) {
        let slot = self.slot(sender);
        let mut keys = lock(&slot);
        keys.keys.retain(|(_, e, _)| *e != epoch);
        keys.keys.push((format, epoch, key));
        keys.times_set += 1;
        if let Some(decryptor) = &mut keys.decryptor {
            decryptor.set_key(format, epoch, &key);
        }
    }

    /// How often a key of `sender` was set, of any epoch: another number than before says that frames
    /// that did not open then may open now. It never goes back once a frame of the sender was tried,
    /// until the sender's last sink closes.
    pub fn times_set(&self, sender: u64) -> u64 {
        lock(&self.slot(sender)).times_set
    }

    /// Forgets `sender`'s key of `epoch`: its frames of that epoch no longer open.
    pub fn remove_key(&self, sender: u64, epoch: u8) {
        let Some(slot) = lock(&self.senders).get(&sender).cloned() else {
            return;
        };
        {
            let mut keys = lock(&slot);
            keys.keys.retain(|(_, e, _)| *e != epoch);
            if let Some(decryptor) = &mut keys.decryptor {
                decryptor.remove_key(epoch);
            }
        }
        self.forget_if_empty(sender, &slot);
    }

    /// `sender` has no sink open any more: its replay windows go, as the worker forgets a sender
    /// whose last receiver ended. Its keys stay, for a sink of it later.
    pub fn sinks_closed(&self, sender: u64) {
        let Some(slot) = lock(&self.senders).get(&sender).cloned() else {
            return;
        };
        lock(&slot).decryptor = None;
        self.forget_if_empty(sender, &slot);
    }

    /// Drops `sender`'s slot when it holds neither keys nor windows. Never waits on the slot while
    /// the map is locked: a slot in use is left, and goes with a later change.
    fn forget_if_empty(&self, sender: u64, slot: &Slot) {
        let mut senders = lock(&self.senders);
        let empty = slot.try_lock().is_ok_and(|keys| keys.keys.is_empty() && keys.decryptor.is_none());
        if empty && senders.get(&sender).is_some_and(|kept| Arc::ptr_eq(kept, slot)) {
            senders.remove(&sender);
        }
    }

    /// Opens one frame from `sender` (an Opus packet, a picture or one spatial layer's frame of
    /// it), sealed as `source` for `codec`. Holds the sender's lock for the decryption alone.
    pub fn decrypt(&self, sender: u64, codec: Codec, source: &Source, frame: &[u8]) -> Result<Vec<u8>, FrameError> {
        let slot = self.slot(sender);
        let mut keys = lock(&slot);
        keys.decryptor().decrypt(codec, source, frame)
    }
}

/// Packets dropped because they did not open, by the reason the client's worker counts them under.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DecryptDrops {
    /// No key of the sender for the frame's epoch.
    pub no_key: u64,
    /// The tag did not verify: another key, another source, or a modified frame.
    pub auth: u64,
    /// A counter already seen, or older than the window.
    pub replay: u64,
    /// No trailer at the end: sent in the clear, or cut short.
    pub no_trailer: u64,
    pub malformed: u64,
}

impl DecryptDrops {
    pub fn total(&self) -> u64 {
        self.no_key + self.auth + self.replay + self.no_trailer + self.malformed
    }

    pub(crate) fn count(&mut self, error: FrameError) {
        match error {
            FrameError::NoKey => self.no_key += 1,
            FrameError::Auth => self.auth += 1,
            FrameError::Replay => self.replay += 1,
            FrameError::NoTrailer => self.no_trailer += 1,
            // Only encryption runs out of counters; a picture whose bitstream does not split into its
            // clear and protected parts is malformed.
            FrameError::Malformed | FrameError::CounterExhausted => self.malformed += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{E2eeParams, SourceBinding, engine::Encryption};

    const SENDER: u64 = 4_100_000_000_123;

    /// The engine's own sealing of a stream's audio, under `kid`, from counter `counter`.
    fn engine_sealing(kid: u8, counter: u32, epoch: u8, key: [u8; KEY_LEN]) -> Encryption {
        let e2ee = E2eeParams { format: 1, epoch, key, kid, counter, source: SourceBinding { tag: 3, stream_key: Some("7:9:share".into()) } };
        let mut encryption = Encryption::new(&e2ee).unwrap();
        encryption.audio = Some(e2ee.source.to_stream_audio().unwrap());
        encryption
    }

    fn seal(encryption: &mut Encryption, packet: &[u8]) -> Vec<u8> {
        encryption.seal_audio(packet).unwrap().unwrap()
    }

    fn stream_audio() -> Source {
        Source::stream_audio("7:9:share").unwrap()
    }

    fn v1() -> Format {
        Format::from_id(1).unwrap()
    }

    fn opus(n: u8) -> Vec<u8> {
        vec![0xfc, n, 0x11, 0x22, 0x33, n]
    }

    #[test]
    fn what_the_engine_seals_opens_with_the_senders_key_and_binding() {
        let keys = Keys::default();
        let mut engine = engine_sealing(7, 500, 3, [9; KEY_LEN]);
        let sealed: Vec<Vec<u8>> = (0..20).map(|n| seal(&mut engine, &opus(n))).collect();
        // No key yet: nothing opens, and nothing about the sender is learned from it.
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &sealed[0]), Err(FrameError::NoKey));
        keys.set_key(SENDER, v1(), 3, [9; KEY_LEN]);
        for (n, frame) in sealed.iter().enumerate().skip(1) {
            assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), frame), Ok(opus(n as u8)));
        }
        // The first, late but within the window.
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &sealed[0]), Ok(opus(0)));
        // Another sender's key, another source, the microphone: none open it.
        let next = seal(&mut engine, &opus(20));
        keys.set_key(SENDER + 1, v1(), 3, [8; KEY_LEN]);
        assert_eq!(keys.decrypt(SENDER + 1, Codec::Opus, &stream_audio(), &next), Err(FrameError::Auth));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &Source::stream_audio("7:9:other").unwrap(), &next), Err(FrameError::Auth));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &Source::mic(), &next), Err(FrameError::Auth));
        // A sender none of whose keys is known.
        assert_eq!(keys.decrypt(SENDER + 2, Codec::Opus, &stream_audio(), &next), Err(FrameError::NoKey));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &next), Ok(opus(20)));
    }

    #[test]
    fn the_old_epoch_opens_after_a_rotation_until_its_key_is_removed() {
        let keys = Keys::default();
        keys.set_key(SENDER, v1(), 3, [9; KEY_LEN]);
        let mut engine = engine_sealing(7, 0, 3, [9; KEY_LEN]);
        let old: Vec<Vec<u8>> = (0..4).map(|n| seal(&mut engine, &opus(n))).collect();
        // The rotation: the receiver enters epoch 4 at once, the sender sends under it after.
        keys.set_key(SENDER, v1(), 4, [10; KEY_LEN]);
        let mut rotated = engine_sealing(7, 4, 4, [10; KEY_LEN]);
        let new: Vec<Vec<u8>> = (4..8).map(|n| seal(&mut rotated, &opus(n))).collect();
        // Interleaved on the way: both epochs open.
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &new[0]), Ok(opus(4)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &old[0]), Ok(opus(0)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &new[1]), Ok(opus(5)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &old[1]), Ok(opus(1)));
        // The old epoch retired: its stragglers no longer open, the new one's do.
        keys.remove_key(SENDER, 3);
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &old[2]), Err(FrameError::NoKey));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &new[2]), Ok(opus(6)));
        // A frame sealed under epoch 4 with another key: the tag does not verify.
        let mut wrong = engine_sealing(7, 100, 4, [11; KEY_LEN]);
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &seal(&mut wrong, &opus(9))), Err(FrameError::Auth));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &new[3]), Ok(opus(7)));
    }

    #[test]
    fn a_bad_tag_a_replay_and_a_frame_in_the_clear_are_dropped_and_the_next_still_opens() {
        let keys = Keys::default();
        keys.set_key(SENDER, v1(), 0, [5; KEY_LEN]);
        let mut engine = engine_sealing(1, 1000, 0, [5; KEY_LEN]);
        let first = seal(&mut engine, &opus(1));
        // Any byte changed fails the tag, and moves no window: the frame itself opens after.
        for at in [0, 3, first.len() - 10] {
            let mut forged = first.clone();
            forged[at] ^= 0x40;
            assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &forged), Err(FrameError::Auth), "{at}");
        }
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &first), Ok(opus(1)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &first), Err(FrameError::Replay));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &opus(2)), Err(FrameError::NoTrailer));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &seal(&mut engine, &opus(3))), Ok(opus(3)));
        // Older than the window behind the newest counter.
        let mut ahead = engine_sealing(1, 1000 + REPLAY_WINDOW + 10, 0, [5; KEY_LEN]);
        let stale = seal(&mut engine, &opus(4));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &seal(&mut ahead, &opus(5))), Ok(opus(5)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &stale), Err(FrameError::Replay));
    }

    #[test]
    fn any_kid_opens_with_the_senders_key_and_keeps_its_own_counters() {
        let keys = Keys::default();
        keys.set_key(SENDER, v1(), 2, [6; KEY_LEN]);
        // The sender's own process (kid 0) and one of its native engines (kid 7), both counting
        // from 10.
        let mut own = pylon_e2ee::Encryptor::new(0, 10);
        own.set_key(v1(), 2, &[6; KEY_LEN]);
        let mut engine = engine_sealing(7, 10, 2, [6; KEY_LEN]);
        let from_own = own.encrypt(Codec::Opus, &stream_audio(), &opus(1)).unwrap();
        let from_engine = seal(&mut engine, &opus(2));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &from_own), Ok(opus(1)));
        // The same counter under another kid is no replay.
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &from_engine), Ok(opus(2)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &from_engine), Err(FrameError::Replay));
        // A kid's trailer byte changed: the nonce and the AAD change with it.
        let mut other_kid = from_own.clone();
        let len = other_kid.len();
        // The trailer ends with kid, epoch, size, magic: the kid is 5 bytes from the end.
        other_kid[len - 5] = 9;
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &other_kid), Err(FrameError::Auth));
    }

    #[test]
    fn the_microphones_frames_open_with_the_microphones_binding_on_the_same_counter() {
        let keys = Keys::default();
        keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
        // One sender process seals its microphone and its stream's audio with one counter.
        let mut sender = pylon_e2ee::Encryptor::new(0, 0);
        sender.set_key(v1(), 0, &[1; KEY_LEN]);
        let mic = sender.encrypt(Codec::Opus, &Source::mic(), &opus(1)).unwrap();
        let share = sender.encrypt(Codec::Opus, &stream_audio(), &opus(2)).unwrap();
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &mic), Err(FrameError::Auth));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &Source::mic(), &mic), Ok(opus(1)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &share), Ok(opus(2)));
    }

    #[test]
    fn closing_a_senders_last_sink_forgets_its_counters_and_keeps_its_keys() {
        let keys = Keys::default();
        keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
        let mut engine = engine_sealing(0, 0, 0, [1; KEY_LEN]);
        let frame = seal(&mut engine, &opus(1));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &frame), Ok(opus(1)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &frame), Err(FrameError::Replay));
        keys.sinks_closed(SENDER);
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &frame), Ok(opus(1)));
        // Setting an epoch's key again starts its windows again, as entering an epoch does.
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &frame), Err(FrameError::Replay));
        keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &stream_audio(), &frame), Ok(opus(1)));
        // Without keys and sinks nothing of the sender is kept.
        keys.remove_key(SENDER, 0);
        keys.sinks_closed(SENDER);
        assert!(keys.senders.lock().unwrap().is_empty());
    }

    /// A picture of H264, one slice whose header parses, marked by `n`.
    fn picture(n: u8) -> Vec<u8> {
        [&[0u8, 0, 0, 1, 0x65, 0x88, 0x80 | n][..], &[n; 300]].concat()
    }

    #[test]
    fn a_senders_pictures_and_voice_open_with_its_codec_and_one_replay_window() {
        let keys = Keys::default();
        keys.set_key(SENDER, v1(), 0, [3; KEY_LEN]);
        let mut sender = pylon_e2ee::Encryptor::new(0, 40);
        sender.set_key(v1(), 0, &[3; KEY_LEN]);
        let webcam = Source::webcam();
        let sealed = sender.encrypt(Codec::H264, &webcam, &picture(1)).unwrap();
        let voice = sender.encrypt(Codec::Opus, &Source::mic(), &opus(2)).unwrap();
        // The codec is in the AAD: a picture does not open as another codec's.
        assert_eq!(keys.decrypt(SENDER, Codec::Vp9, &webcam, &sealed), Err(FrameError::Auth));
        assert_eq!(keys.decrypt(SENDER, Codec::H264, &webcam, &sealed), Ok(picture(1)));
        assert_eq!(keys.decrypt(SENDER, Codec::Opus, &Source::mic(), &voice), Ok(opus(2)));
        // A second sealer of the sender with the same kid and counters: its picture at the voice
        // packet's counter is a replay, though no picture had that counter.
        let mut again = pylon_e2ee::Encryptor::new(0, 41);
        again.set_key(v1(), 0, &[3; KEY_LEN]);
        let replayed = again.encrypt(Codec::H264, &webcam, &picture(3)).unwrap();
        assert_eq!(keys.decrypt(SENDER, Codec::H264, &webcam, &replayed), Err(FrameError::Replay));
    }

    #[test]
    fn a_senders_lock_held_holds_up_that_sender_alone() {
        let keys = Arc::new(Keys::default());
        let other = SENDER + 1;
        keys.set_key(SENDER, v1(), 0, [1; KEY_LEN]);
        keys.set_key(other, v1(), 0, [2; KEY_LEN]);
        let mut theirs = pylon_e2ee::Encryptor::new(0, 0);
        theirs.set_key(v1(), 0, &[2; KEY_LEN]);
        let mut ours = pylon_e2ee::Encryptor::new(0, 0);
        ours.set_key(v1(), 0, &[1; KEY_LEN]);
        let theirs = theirs.encrypt(Codec::Opus, &Source::mic(), &opus(1)).unwrap();
        let ours = ours.encrypt(Codec::Opus, &Source::mic(), &opus(2)).unwrap();

        // A long decryption of SENDER's, as a worker opening a large picture holds it.
        let slot = keys.slot(SENDER);
        let held = lock(&slot);
        let (done, finished) = std::sync::mpsc::channel();
        for (sender, frame) in [(other, theirs), (SENDER, ours)] {
            let (keys, done) = (keys.clone(), done.clone());
            std::thread::spawn(move || {
                let opened = keys.decrypt(sender, Codec::Opus, &Source::mic(), &frame);
                done.send((sender, opened)).unwrap();
            });
        }
        let first = finished.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(first, (other, Ok(opus(1))));
        assert!(finished.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "SENDER's waits for its lock");
        drop(held);
        assert_eq!(finished.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), (SENDER, Ok(opus(2))));
        // Changes of the other sender's keys do not wait on SENDER's lock either.
        let held = lock(&slot);
        keys.remove_key(other, 0);
        keys.sinks_closed(other);
        drop(held);
    }

    #[test]
    fn drops_are_counted_by_reason() {
        let mut drops = DecryptDrops::default();
        for error in [FrameError::NoKey, FrameError::Auth, FrameError::Auth, FrameError::Replay, FrameError::NoTrailer, FrameError::Malformed] {
            drops.count(error);
        }
        assert_eq!(drops, DecryptDrops { no_key: 1, auth: 2, replay: 1, no_trailer: 1, malformed: 1 });
        assert_eq!(drops.total(), 6);
    }
}
