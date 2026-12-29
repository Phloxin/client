//! What a view asks about activities before it draws them.

use pylon_activities_api::rooms::rooms_in_channel;
use pylon_activities_api::{ActivityCatalogItem, RoomId, RoomStatus};
use pylon_chat_api::{ChannelId, ClientId};

use crate::ClientModel;

use super::{Activities, PopoutId, PopoutTarget};

/// Why nothing of activities can be used on this server.
pub const UNSUPPORTED: &str = "This server does not support activities";
/// Why nothing can be started yet: the server's activities were asked for and are not here.
pub const LOADING: &str = "Loading activities";
/// Why nothing can be started: the server's activities could not be had. Opening the "+" menu asks
/// for them again.
pub const NOT_LOADED: &str = "Couldn't load this server's activities";
pub(super) const FORBIDDEN: &str = "You can't start activities here";

/// Whether an activity can be started in a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityAccess {
    Allowed,
    /// We lack the right. Open rooms can still be joined.
    Forbidden,
    /// The server has no activities we can take part in, or we are not connected.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardAction {
    Join,
    /// We have its tab.
    Open,
}

/// The button of a room's card and of its row in the "+" menu. Both send `ActivityAction::Join`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardButton {
    pub action: CardAction,
    /// Why it cannot be pressed.
    pub disabled: Option<&'static str>,
}

impl CardButton {
    pub fn label(self) -> &'static str {
        match self.action {
            CardAction::Join => "Join",
            CardAction::Open => "Open",
        }
    }
}

/// An open room of a channel, in its "+" menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRoom {
    pub room: RoomId,
    /// What is played in it.
    pub name: String,
    pub creator: ClientId,
    /// How many are in it.
    pub clients: usize,
    pub button: CardButton,
}

/// "Activities" of the "+" menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityMenu {
    /// Why the entry cannot be opened at all. While the server's activities are not here that is so
    /// only where no room is open either.
    pub disabled: Option<&'static str>,
    /// "In this channel", oldest first.
    pub rooms: Vec<MenuRoom>,
    /// "Start an activity".
    pub start: Vec<ActivityCatalogItem>,
    /// Why none of those can be started, or why `start` is empty.
    pub start_disabled: Option<&'static str>,
}

/// What stands in the tab of a room that has a window of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoppedOutRoom {
    pub popout: PopoutId,
    pub name: String,
}

impl Activities {
    /// The window an activity has to itself.
    pub fn popout_of(&self, room: &RoomId) -> Option<PopoutId> {
        self.popouts.iter().find_map(|(id, popout)| {
            matches!(&popout.target, PopoutTarget::Activity(out) if out == room).then_some(*id)
        })
    }
}

impl ClientModel {
    pub fn activity_access(&self, channel: &ChannelId) -> ActivityAccess {
        if !self.activities.supported || !self.can_write_in(channel) {
            ActivityAccess::Unsupported
        } else if !self.may_start_activities(channel) {
            ActivityAccess::Forbidden
        } else {
            ActivityAccess::Allowed
        }
    }

    /// Whether we may end a room for everyone: one we opened, or any where we moderate.
    pub fn can_end_room(&self, room: &RoomId) -> bool {
        let over = self.activities.sessions.get(room);
        let room = self.activities.room(room);
        !over.is_some_and(|session| session.is_over())
            && room.is_some_and(|room| {
                self.self_id() == Some(&room.creator) || self.moderates(&room.channel_id)
            })
    }

    /// What is played in a room: the server's name for it, or its id where the server lists none.
    pub fn activity_name(&self, room: &RoomId) -> String {
        let id = self.activities.room(room).map(|room| &room.activity_id);
        id.map(|id| self.name_of_activity(id)).unwrap_or_default()
    }

    fn name_of_activity(&self, id: &str) -> String {
        let mut catalogue = self.activities.catalogue().iter();
        let listed = catalogue.find(|activity| activity.id == id);
        listed.map_or(id, |activity| &activity.name).to_owned()
    }

    /// The button on the card of a room that is still open.
    pub fn room_button(&self, room: &RoomId) -> CardButton {
        CardButton {
            action: if self.activity_tab(room).is_some() {
                CardAction::Open
            } else {
                CardAction::Join
            },
            disabled: (!self.activities.supported).then_some(UNSUPPORTED),
        }
    }

    /// "Activities" in the "+" menu of a channel's composer.
    pub fn activity_menu(&self, channel: &ChannelId) -> ActivityMenu {
        let access = self.activity_access(channel);
        let unsupported = (access == ActivityAccess::Unsupported).then_some(UNSUPPORTED);
        let forbidden = (access == ActivityAccess::Forbidden).then_some(FORBIDDEN);
        let not_here = match self.activities.catalogue {
            Some(_) => None,
            None if self.activities.asks_catalogue() => Some(LOADING),
            None => Some(NOT_LOADED),
        };
        let rooms = rooms_in_channel(&self.activities.rooms, channel);
        ActivityMenu {
            disabled: unsupported.or(not_here.filter(|_| rooms.is_empty())),
            rooms: rooms
                .into_iter()
                .map(|room| MenuRoom {
                    room: room.id.clone(),
                    name: self.name_of_activity(&room.activity_id),
                    creator: room.creator.clone(),
                    clients: room.clients.len(),
                    button: self.room_button(&room.id),
                })
                .collect(),
            start: self.activities.catalogue().to_vec(),
            start_disabled: unsupported.or(forbidden).or(not_here),
        }
    }

    /// What stands in a room's tab while it has a window of its own.
    pub fn popped_out_room(&self, room: &RoomId) -> Option<PoppedOutRoom> {
        Some(PoppedOutRoom {
            popout: self.activities.popout_of(room)?,
            name: self.activity_name(room),
        })
    }

    /// What the banner over a room we are in says: nothing while we are joined.
    pub fn room_banner(&self, room: &RoomId) -> Option<&'static str> {
        let facts = &self.activities.sessions.get(room)?.facts;
        Some(match facts.status {
            RoomStatus::Joined => return None,
            RoomStatus::Connecting => "Connecting",
            RoomStatus::Reconnecting => "Reconnecting",
            RoomStatus::Failed => "This server has no room endpoint configured",
            RoomStatus::Closed => match facts.close_reason.as_deref() {
                Some("empty") => "Everyone left",
                Some("forced") => "The activity was ended",
                Some("shutdown") => "The server is restarting",
                Some("channel_deleted") => "The channel was deleted",
                Some("error") => "The activity stopped because of an error",
                Some("removed") => "You were removed from this activity",
                _ => "The activity ended",
            },
        })
    }

    /// Whether a room's tab shows the speaker: its player is heard and it is nowhere to be seen.
    pub fn plays_in_background(&self, room: &RoomId) -> bool {
        self.activities.speakers.contains(room)
    }
}
