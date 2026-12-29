pub use pylon_activities_api::{
    ActivityCard, ActivityCardEnded, ActivityProtocolSupport, ActivityRest, ActivityResult,
    ActivityRoom, ActivityRoomClosed, ActivityRoomUpdate, RestError, RestFuture, RoomId,
    youtube::Described,
};

/// Why an activity request came to nothing, as far as its reasons are told apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityError {
    /// We opened too many rooms in the last minute. Refused attempts count too.
    TooFast,
    /// The channel has as many open rooms as it may have.
    ChannelFull,
    /// Our roles do not allow it.
    Forbidden,
    /// The room is over, or is in a channel we cannot see.
    RoomNotFound,
    /// Anything else, in the server's words, or why there was no answer.
    Other(String),
}

impl From<RestError> for ActivityError {
    fn from(error: RestError) -> Self {
        match error.code.as_deref() {
            Some("rate_limited") => Self::TooFast,
            Some("too_many_rooms") => Self::ChannelFull,
            Some("missing_permission") => Self::Forbidden,
            Some("room_not_found") => Self::RoomNotFound,
            _ => Self::Other(error.message),
        }
    }
}
