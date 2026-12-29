// The rows of the notification settings in their sections, and what each is called.

use pylon_call_api::{Cue, NotificationRow};

pub(super) struct Section {
    pub id: &'static str,
    pub title: &'static str,
    pub rows: &'static [NotificationRow],
}

use NotificationRow::Sound;

pub(super) const SECTIONS: [Section; 10] = [
    Section {
        id: "connections",
        title: "Connections",
        rows: &[
            Sound(Cue::Connected),
            Sound(Cue::Disconnected),
            Sound(Cue::ConnectionLost),
            Sound(Cue::SomeoneConnectionLost),
        ],
    },
    Section {
        id: "messaging",
        title: "Messaging",
        rows: &[
            Sound(Cue::MessageReceived),
            Sound(Cue::MessageSent),
            NotificationRow::DirectMessage,
            NotificationRow::Mention,
            Sound(Cue::IncomingCall),
            Sound(Cue::MissedCall),
        ],
    },
    Section {
        id: "channel",
        title: "Channel Switching",
        rows: &[
            Sound(Cue::ChannelSwitched),
            Sound(Cue::SomeoneJoined),
            Sound(Cue::SomeoneLeft),
            Sound(Cue::SomeoneMovedIn),
            Sound(Cue::SomeoneMovedOut),
            Sound(Cue::YouWereMoved),
        ],
    },
    Section {
        id: "status",
        title: "Status",
        rows: &[
            Sound(Cue::MicMuted),
            Sound(Cue::MicUnmuted),
            Sound(Cue::SoundMuted),
            Sound(Cue::SoundUnmuted),
            Sound(Cue::AwayOn),
            Sound(Cue::AwayOff),
        ],
    },
    Section {
        id: "moderation",
        title: "Moderation",
        rows: &[
            Sound(Cue::TakenOut),
            Sound(Cue::YouKickedServer),
            Sound(Cue::SomeoneKickedChannel),
            Sound(Cue::SomeoneKickedServer),
            Sound(Cue::YouWereBanned),
            Sound(Cue::SomeoneBanned),
            Sound(Cue::Gagged),
            Sound(Cue::Ungagged),
            Sound(Cue::InsufficientPermissions),
        ],
    },
    Section {
        id: "settings",
        title: "Settings",
        rows: &[
            Sound(Cue::ChannelCreated),
            Sound(Cue::ChannelDeleted),
            Sound(Cue::ChannelEdited),
            Sound(Cue::ChannelMoved),
            Sound(Cue::YourChannelEdited),
        ],
    },
    Section {
        id: "whisper",
        title: "Whisper",
        rows: &[Sound(Cue::Poked)],
    },
    Section {
        id: "stream",
        title: "Stream Events",
        rows: &[Sound(Cue::StreamStarted), Sound(Cue::StreamStopped)],
    },
    Section {
        id: "activities",
        title: "Activities",
        rows: &[
            Sound(Cue::ActivityCardDeal),
            Sound(Cue::ActivityCardSlide),
            Sound(Cue::ActivityCardShuffle),
            Sound(Cue::ActivityCardPlace),
        ],
    },
    Section {
        id: "warnings",
        title: "Warnings",
        rows: &[Sound(Cue::Error), Sound(Cue::TalkingWhileMuted)],
    },
];

pub(super) fn label(row: NotificationRow) -> &'static str {
    let cue = match row {
        NotificationRow::DirectMessage => return "Direct message",
        NotificationRow::Mention => return "You were mentioned",
        Sound(cue) => cue,
    };
    match cue {
        Cue::Connected => "You connected to a server",
        Cue::Disconnected => "You disconnected from a server",
        Cue::ConnectionLost => "You lost connection to a server",
        Cue::SomeoneConnectionLost => "Someone lost connection in your channel",
        Cue::MessageReceived => "You received a message",
        Cue::MessageSent => "You sent a message",
        Cue::IncomingCall => "Incoming call",
        Cue::MissedCall => "Missed call",
        Cue::ChannelSwitched => "You moved to another channel",
        Cue::SomeoneJoined => "Someone joined your channel",
        Cue::SomeoneLeft => "Someone has left your channel",
        Cue::SomeoneMovedIn => "Someone was moved to your channel",
        Cue::SomeoneMovedOut => "Someone was moved out of your channel",
        Cue::YouWereMoved => "You were moved to another channel",
        Cue::MicMuted => "Microphone muted",
        Cue::MicUnmuted => "Microphone unmuted",
        Cue::SoundMuted => "Sound muted / deafened",
        Cue::SoundUnmuted => "Sound unmuted / undeafened",
        Cue::AwayOn => "Mark self as away",
        Cue::AwayOff => "Unmark self as away",
        Cue::TakenOut => "You were kicked from a channel",
        Cue::YouKickedServer => "You were kicked from the server",
        Cue::SomeoneKickedChannel => "Someone was kicked from your channel",
        Cue::SomeoneKickedServer => "Someone was kicked from the server",
        Cue::YouWereBanned => "You were banned",
        Cue::SomeoneBanned => "Someone was banned from the server",
        Cue::Gagged => "You were gagged",
        Cue::Ungagged => "You were ungagged",
        Cue::InsufficientPermissions => "Insufficient permissions",
        Cue::ChannelCreated => "Channel created",
        Cue::ChannelDeleted => "Channel deleted",
        Cue::ChannelEdited => "Channel edited",
        Cue::ChannelMoved => "Channel moved",
        Cue::YourChannelEdited => "Current channel was edited",
        Cue::Poked => "Someone poked you",
        Cue::StreamStarted => "Stream started",
        Cue::StreamStopped => "Stream stopped",
        Cue::ActivityCardDeal => "A card is dealt or flipped",
        Cue::ActivityCardSlide => "A card is passed or discarded",
        Cue::ActivityCardShuffle => "The deck is shuffled",
        Cue::ActivityCardPlace => "A card is played onto the pile",
        Cue::Error => "An error occurred",
        Cue::TalkingWhileMuted => "You spoke while muted",
    }
}
