//! The activity REST calls (docs/API.md "Activities"), as a trait: whoever holds the login's HTTP
//! client implements it.

use std::{fmt, future::Future, pin::Pin};

use crate::types::{ActivityCatalogItem, ChannelId, OpenRoomResponse, RoomId, RoomTicket};

/// A refused or failed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestError {
    /// The server's `code` (`room_not_found`, `rate_limited`, ...). None when no answer came or it
    /// had none.
    pub code: Option<String>,
    /// The HTTP status. None when no answer came.
    pub status: Option<u16>,
    pub message: String,
}

impl fmt::Display for RestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RestError {}

pub type RestFuture<T> = Pin<Box<dyn Future<Output = Result<T, RestError>> + Send>>;

pub trait ActivityRest: Send + Sync {
    /// `GET /activities`: what a room can be opened for.
    fn list_activities(&self) -> RestFuture<Vec<ActivityCatalogItem>>;
    /// `POST /channels/{id}/activities`.
    fn open_room(&self, channel_id: &ChannelId, activity_id: &str) -> RestFuture<OpenRoomResponse>;
    /// `POST /activities/rooms/{id}/ticket`.
    fn room_ticket(&self, room_id: &RoomId) -> RestFuture<RoomTicket>;
    /// `DELETE /activities/rooms/{id}`: closes the room for everyone.
    fn end_room(&self, room_id: &RoomId) -> RestFuture<()>;
}
