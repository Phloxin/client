// The group member and the frame keys it derives: pylon-e2ee's `mls::session::Session`, which
// the Electron worker runs as WASM, with its receive side turned into per-sender keys for the
// caller to install instead of decryptors of its own.
//
// Keys follow the barrier: a member can decrypt an epoch as soon as it enters it (founding, a
// Welcome, or merging a commit), but only sends under it after `Execute`. Old epochs stay
// decryptable until they retire, `RETIRE_AFTER` after the `Execute` that replaced them. At most
// `MAX_ROOTS` epochs are kept, in case retiring stops.

use std::time::Instant;

use pylon_e2ee::{
    Format,
    key::{ROOT_LEN, sender_key},
    mls::{
        CIPHERSUITE, MlsError,
        client::{Applied, Member},
    },
};

use crate::output::{Output, ReceiveKey, SendingKey};

/// Roots kept at most, as `Session` keeps them.
const MAX_ROOTS: usize = 4;

/// Digits in the call code, in groups of five.
const CALL_CODE_GROUPS: usize = 6;

/// The trailer carries the low 8 bits of the epoch.
fn epoch_byte(epoch: u64) -> u8 {
    epoch as u8
}

/// One epoch this member can decrypt: its frame root, and the senders it handed out keys for.
struct Root {
    epoch: u64,
    root: [u8; ROOT_LEN],
    senders: Vec<u64>,
}

impl Drop for Root {
    fn drop(&mut self) {
        self.root.fill(0);
    }
}

pub(crate) struct Keyring {
    member: Member,
    format: Option<Format>,
    /// Oldest first.
    roots: Vec<Root>,
    /// The epoch frames are sent under.
    sending: Option<u64>,
    /// Epochs to stop decrypting, each when its time comes. They go with the keys they belong
    /// to: a retire names its epoch by number only, and a new group counts its epochs from the
    /// start again, so one left over from a group whose keys are gone would take the new group's
    /// epoch of the same number, perhaps before its Execute, and then this member never sends.
    retiring: Vec<(Instant, u64)>,
}

impl Keyring {
    pub fn new(client_id: u64) -> Self {
        Self {
            member: Member::new(client_id),
            format: None,
            roots: Vec::new(),
            sending: None,
            retiring: Vec::new(),
        }
    }

    pub fn client_id(&self) -> u64 {
        self.member.client_id()
    }

    /// The channel's `GroupParams`. Fails if this build can't speak the node's ciphersuite or
    /// frame format, which means the client needs an update.
    pub fn set_params(
        &mut self,
        ciphersuite: u16,
        external_sender: &[u8],
        format: u8,
    ) -> Result<(), MlsError> {
        let format = Format::from_id(format).ok_or(MlsError::Rejected)?;
        if ciphersuite != u16::from(CIPHERSUITE) {
            return Err(MlsError::Rejected);
        }
        self.member.set_external_sender(external_sender)?;
        self.format = Some(format);
        Ok(())
    }

    /// A fresh key package. `now` is unix seconds.
    pub fn key_package(&mut self, now: u64) -> Result<Vec<u8>, MlsError> {
        self.member.key_package(now)
    }

    /// Founds the group (`CreateGroup`) and returns the group info for `GroupCreated`. The
    /// founder is alone, so it sends at once.
    pub fn found(
        &mut self,
        group_id: &[u8],
        now: u64,
        out: &mut Vec<Output>,
    ) -> Result<Vec<u8>, MlsError> {
        let info = self.member.found(group_id, now)?;
        self.forget_keys(out);
        let epoch = self.enter_epoch(out)?;
        self.execute(epoch)?;
        Ok(info)
    }

    /// Joins from a `Welcome` for `epoch`. Senders are still on the previous epoch, so this
    /// member keeps sending as before until `Execute`.
    pub fn join(
        &mut self,
        epoch: u64,
        welcome: &[u8],
        ratchet_tree: &[u8],
        out: &mut Vec<Output>,
    ) -> Result<(), MlsError> {
        let previous = self.member.group_id().map(<[u8]>::to_vec);
        let joined = self.member.join(welcome, ratchet_tree)?;
        if joined != epoch {
            self.leave(out);
            return Err(MlsError::WrongGroup);
        }
        // A rejoin into the same group keeps the old epochs: everyone else still sends under
        // them until `Execute`. A different group's keys are useless.
        if previous.as_deref() != self.member.group_id() {
            self.forget_keys(out);
        }
        self.enter_epoch(out)?;
        Ok(())
    }

    /// The node's proposals for `epoch`.
    pub fn proposals(&mut self, epoch: u64, proposals: &[Vec<u8>]) -> Result<(), MlsError> {
        self.member.proposals(epoch, proposals)
    }

    /// Commits as the designated committer: the commit, and a welcome if it adds anyone.
    pub fn commit(&mut self) -> Result<(Vec<u8>, Option<Vec<u8>>), MlsError> {
        self.member.commit()
    }

    /// Applies the commit the node accepted for `epoch`. Returns the new epoch, to report with
    /// `Ready`, or `None` if the commit removed this member.
    pub fn apply_commit(
        &mut self,
        epoch: u64,
        commit: &[u8],
        out: &mut Vec<Output>,
    ) -> Result<Option<u64>, MlsError> {
        match self.member.apply_commit(epoch, commit)? {
            Applied::Merged(_) => self.enter_epoch(out).map(Some),
            Applied::Removed => {
                self.leave(out);
                Ok(None)
            }
        }
    }

    /// Starts sending under `epoch` (`Execute`). Returns the epoch it replaces, to retire a
    /// little later. Fails if this member never entered `epoch`.
    pub fn execute(&mut self, epoch: u64) -> Result<Option<u64>, MlsError> {
        self.format.ok_or(MlsError::WrongGroup)?;
        if !self.roots.iter().any(|root| root.epoch == epoch) {
            return Err(MlsError::WrongGroup);
        }
        Ok(self.sending.replace(epoch).filter(|old| *old != epoch))
    }

    /// Stops decrypting `epoch` at `at`, unless this group's keys are forgotten first.
    pub fn retire_at(&mut self, at: Instant, epoch: u64) {
        self.retiring.push((at, epoch));
    }

    /// When the next epoch is due to retire.
    pub fn next_retire(&self) -> Option<Instant> {
        self.retiring.iter().map(|(at, _)| *at).min()
    }

    /// Retires the epoch due first.
    pub fn retire_next(&mut self, out: &mut Vec<Output>) {
        let Some(next) = self
            .retiring
            .iter()
            .enumerate()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(index, _)| index)
        else {
            return;
        };
        let (_, epoch) = self.retiring.remove(next);
        self.retire(epoch, out);
    }

    /// Stops decrypting `epoch`. Never retires the epoch being sent under.
    fn retire(&mut self, epoch: u64, out: &mut Vec<Output>) {
        if self.sending == Some(epoch) {
            return;
        }
        if let Some(at) = self.roots.iter().position(|root| root.epoch == epoch) {
            let root = self.roots.remove(at);
            remove_keys(&root, out);
        }
    }

    /// Drops the group and every key, e.g. on a channel move or when a commit removed us.
    pub fn leave(&mut self, out: &mut Vec<Output>) {
        self.member.leave();
        self.forget_keys(out);
    }

    fn forget_keys(&mut self, out: &mut Vec<Output>) {
        for root in self.roots.drain(..) {
            remove_keys(&root, out);
        }
        self.sending = None;
        self.retiring.clear();
    }

    /// Takes the frame root of the epoch just entered (one exporter call per epoch, the moment
    /// it's entered) and hands out a key under it for every other member of the epoch.
    fn enter_epoch(&mut self, out: &mut Vec<Output>) -> Result<u64, MlsError> {
        let format = self.format.ok_or(MlsError::WrongGroup)?;
        let epoch = self.member.epoch().ok_or(MlsError::WrongGroup)?;
        let root = self.member.root()?;
        let own = self.client_id();
        let mut senders: Vec<u64> = self
            .member
            .roster()
            .into_iter()
            .filter(|id| *id != own)
            .collect();
        senders.sort_unstable();
        senders.dedup();

        // Entering an epoch again (a rejoin into the same group) replaces its keys.
        if let Some(at) = self.roots.iter().position(|root| root.epoch == epoch) {
            let old = self.roots.remove(at);
            for sender in old.senders.iter().filter(|s| !senders.contains(s)) {
                out.push(Output::RemoveKey {
                    sender: *sender,
                    epoch: epoch_byte(epoch),
                });
            }
        }

        for sender in &senders {
            out.push(Output::SetKey(ReceiveKey {
                sender: *sender,
                format: format as u8,
                epoch: epoch_byte(epoch),
                key: sender_key(&root, *sender),
            }));
        }
        self.roots.push(Root {
            epoch,
            root,
            senders,
        });

        while self.roots.len() > MAX_ROOTS {
            let sending = self.sending;
            let Some(at) = self
                .roots
                .iter()
                .position(|root| Some(root.epoch) != sending)
            else {
                break;
            };
            let old = self.roots.remove(at);
            remove_keys(&old, out);
        }
        Ok(epoch)
    }

    pub fn epoch(&self) -> Option<u64> {
        self.member.epoch()
    }

    /// The epochs this member can decrypt, oldest first.
    pub fn kept_epochs(&self) -> Vec<u64> {
        self.roots.iter().map(|root| root.epoch).collect()
    }

    /// The format, epoch byte and this client's own sender key of the epoch it sends under.
    /// `None` when it isn't sending.
    pub fn sending_key(&self) -> Option<SendingKey> {
        let epoch = self.sending?;
        let format = self.format?;
        let root = self.roots.iter().find(|root| root.epoch == epoch)?;
        Some(SendingKey {
            format: format as u8,
            epoch: epoch_byte(epoch),
            key: sender_key(&root.root, self.client_id()),
        })
    }

    /// The client ids in the MLS group: who can decrypt the call.
    pub fn roster(&self) -> Vec<u64> {
        self.member.roster()
    }

    /// The call code: 30 digits from the epoch authenticator, as six groups of five. Everyone in
    /// the same epoch of the same group sees the same code.
    pub fn call_code(&self) -> Option<String> {
        let authenticator = self.member.epoch_authenticator()?;
        let groups: Vec<String> = authenticator
            .as_chunks::<5>()
            .0
            .iter()
            .take(CALL_CODE_GROUPS)
            .map(|chunk| {
                let value = chunk
                    .iter()
                    .fold(0u64, |value, byte| (value << 8) | u64::from(*byte));
                format!("{:05}", value % 100_000)
            })
            .collect();
        (groups.len() == CALL_CODE_GROUPS).then(|| groups.join(" "))
    }
}

fn remove_keys(root: &Root, out: &mut Vec<Output>) {
    for sender in &root.senders {
        out.push(Output::RemoveKey {
            sender: *sender,
            epoch: epoch_byte(root.epoch),
        });
    }
}
