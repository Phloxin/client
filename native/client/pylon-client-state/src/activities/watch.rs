//! "Watch together" on a video of the chat: the video goes to a Watch Together room.

use std::time::{Duration, Instant};

use pylon_activities_api::RoomId;
use pylon_activities_api::rooms::rooms_in_channel;
use pylon_chat_api::ChannelId;

use crate::embeds::youtube_id;
use crate::{Changed, ClientModel};

use super::{ActivityAccess, ActivityEffect, Asked, EmbedKey, RoomSession};

/// The server's id of the activity.
pub const WATCH_TOGETHER: &str = "watch_together";
/// How long the button says that the video was added.
pub const WATCH_ADDED: Duration = Duration::from_secs(2);

/// The button under a video of the chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WatchButton {
    #[default]
    Idle,
    /// The video is on its way: the button cannot be pressed.
    Busy,
    /// It went to a room we were in already. The button cannot be pressed.
    Added,
}

impl WatchButton {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle | Self::Busy => "Watch together",
            Self::Added => "Added",
        }
    }
}

/// A video on its way to a room.
#[derive(Debug, Clone)]
pub(super) struct Watch {
    video_id: String,
    title: Option<String>,
    step: Step,
}

#[derive(Debug, Clone)]
enum Step {
    /// The room is being opened or joined by this request.
    Entering(u64),
    /// The room is being given the video by this request.
    Adding {
        req_id: u64,
        room: RoomId,
        /// We were in it when the button was pressed.
        ours: bool,
    },
    Added {
        until: Instant,
    },
}

impl ClientModel {
    /// Whether the videos of a channel have the button: the server has Watch Together, and there is
    /// a room for the video or we may open one.
    pub fn offers_watch_together(&self, channel: &ChannelId) -> bool {
        let access = self.activity_access(channel);
        let mut catalogue = self.activities.catalogue().iter();
        access != ActivityAccess::Unsupported
            && catalogue.any(|activity| activity.id == WATCH_TOGETHER)
            && (access == ActivityAccess::Allowed || self.open_watch_room(channel).is_some())
    }

    /// The oldest open Watch Together room of a channel. One that is over for us does not count,
    /// though it may still be listed: we cannot go in again while we have its tab.
    fn open_watch_room(&self, channel: &ChannelId) -> Option<RoomId> {
        let sessions = &self.activities.sessions;
        let is_over = |room| sessions.get(room).is_some_and(RoomSession::is_over);
        let mut rooms = rooms_in_channel(&self.activities.rooms, channel).into_iter();
        rooms
            .find(|room| room.activity_id == WATCH_TOGETHER && !is_over(&room.id))
            .map(|room| room.id.clone())
    }

    pub fn watch_button(&self, embed: &EmbedKey) -> WatchButton {
        match self.activities.watches.get(embed).map(|watch| &watch.step) {
            None => WatchButton::Idle,
            Some(Step::Entering(_) | Step::Adding { .. }) => WatchButton::Busy,
            Some(Step::Added { .. }) => WatchButton::Added,
        }
    }

    /// The video a link preview is about, and what it is called.
    pub(super) fn video_of(&self, key: &EmbedKey) -> Option<(String, Option<String>)> {
        let window = self.chat.messages.window(&key.channel);
        let embed = window.message(&key.message)?.embeds.get(key.index)?;
        let title = embed.title.clone().filter(|title| !title.is_empty());
        Some((youtube_id(embed.url.as_deref()?)?, title))
    }

    /// Sends a video to our own Watch Together room in the channel, else to the oldest open one,
    /// else to a new one.
    pub(super) fn watch_together(&mut self, key: EmbedKey) {
        if self.activities.watches.contains_key(&key) {
            return;
        }
        let Some((video_id, title)) = self.video_of(&key) else {
            return;
        };
        let ours = {
            let sessions = self.activities.sessions.values();
            let mut ours: Vec<_> = sessions
                .filter(|session| {
                    session.room.activity_id == WATCH_TOGETHER
                        && session.room.channel_id == key.channel
                        && !session.is_over()
                })
                .map(|session| (session.room.opened_at, session.room.id.clone()))
                .collect();
            ours.sort();
            ours.into_iter().next().map(|(_, room)| room)
        };
        let step = if let Some(room) = ours {
            let req_id = self.add_video(&key, &room, &video_id, &title);
            Step::Adding {
                req_id,
                room,
                ours: true,
            }
        } else {
            let entering = match self.open_watch_room(&key.channel) {
                Some(room) => self.join_room(&room),
                None => self.open_room(key.channel.clone(), WATCH_TOGETHER.to_owned()),
            };
            let Some(req_id) = entering else {
                return;
            };
            Step::Entering(req_id)
        };
        self.stop_inline();
        let watch = Watch {
            video_id,
            title,
            step,
        };
        self.activities.watches.insert(key, watch);
        self.chat.mark(Changed::ACTIVITIES);
    }

    fn add_video(
        &mut self,
        key: &EmbedKey,
        room: &RoomId,
        video_id: &str,
        title: &Option<String>,
    ) -> u64 {
        self.ask(Asked::AddVideo(key.clone()), |req_id| {
            ActivityEffect::AddVideo {
                req_id,
                room: room.clone(),
                video_id: video_id.to_owned(),
                title: title.clone(),
            }
        })
    }

    fn watches_entering(&self, entered: u64) -> Vec<EmbedKey> {
        let watches = self.activities.watches.iter();
        watches
            .filter(|(_, watch)| matches!(watch.step, Step::Entering(req_id) if req_id == entered))
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// We are in the room that was opened or joined by this request: the videos that waited for it
    /// go there.
    pub(super) fn watches_opened(&mut self, entered: u64, room: &RoomId) {
        for key in self.watches_entering(entered) {
            let Some(watch) = self.activities.watches.get(&key).cloned() else {
                continue;
            };
            let req_id = self.add_video(&key, room, &watch.video_id, &watch.title);
            let step = Step::Adding {
                req_id,
                room: room.clone(),
                ours: false,
            };
            self.activities.watches.insert(key, Watch { step, ..watch });
        }
    }

    pub(super) fn watches_failed(&mut self, entered: u64) {
        for key in self.watches_entering(entered) {
            self.activities.watches.remove(&key);
            self.chat.mark(Changed::ACTIVITIES);
        }
    }

    /// We left a room: nobody waits any more for what became of a video there.
    pub(super) fn watches_left(&mut self, left: &RoomId) {
        let activities = &mut self.activities;
        activities.watches.retain(|_, watch| match &watch.step {
            Step::Adding { req_id, room, .. } if room == left => {
                activities.asked.remove(req_id);
                false
            }
            _ => true,
        });
    }

    pub(super) fn on_video_added(&mut self, added: u64, result: Result<(), String>, now: Instant) {
        let Some(Asked::AddVideo(key)) = self.activities.asked.remove(&added) else {
            return;
        };
        let Some(watch) = self.activities.watches.get_mut(&key) else {
            return;
        };
        if result.is_ok() && matches!(watch.step, Step::Adding { ours: true, .. }) {
            watch.step = Step::Added {
                until: now + WATCH_ADDED,
            };
        } else {
            // In a room we only now went to, the video is there to be seen.
            self.activities.watches.remove(&key);
        }
        self.chat.mark(Changed::ACTIVITIES);
        if let Err(text) = result {
            self.say_error(text, None, now);
        }
    }

    pub(super) fn end_added_marks(&mut self, now: Instant) {
        let watches = &mut self.activities.watches;
        let before = watches.len();
        watches.retain(|_, watch| !matches!(watch.step, Step::Added { until } if until <= now));
        if watches.len() != before {
            self.chat.mark(Changed::ACTIVITIES);
        }
    }

    pub(crate) fn activity_wake_at(&self) -> Option<Instant> {
        let watches = self.activities.watches.values();
        watches
            .filter_map(|watch| match watch.step {
                Step::Added { until } => Some(until),
                _ => None,
            })
            .min()
    }
}
