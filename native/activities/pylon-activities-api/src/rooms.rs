//! The open rooms this client can see, kept from `Ready.rooms` and the room events with the rules
//! of docs/API.md "Activities": an opened room already known replaces it, an update or a close of a
//! room not known is ignored, a deleted channel takes its rooms with it, and a new `Ready` replaces
//! the list. The functions that change the list return whether they did.

use serde::Deserialize;
use serde_json::Value;

use crate::types::{ActivityRoom, ActivityRoomClosed, ActivityRoomUpdate, ChannelId, RoomId};

/// The rooms of a `Ready`. An entry that is not a room is left out, so that it costs neither the
/// others nor the `Ready`.
pub fn rooms_from_ready(rooms: &Value) -> Vec<ActivityRoom> {
    rooms
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|room| ActivityRoom::deserialize(room).ok())
        .collect()
}

pub fn room_opened(list: &mut Vec<ActivityRoom>, room: ActivityRoom) -> bool {
    match list.iter_mut().find(|known| known.id == room.id) {
        Some(known) if *known == room => false,
        Some(known) => {
            *known = room;
            true
        }
        None => {
            list.push(room);
            true
        }
    }
}

pub fn room_updated(list: &mut [ActivityRoom], update: ActivityRoomUpdate) -> bool {
    let Some(room) = list.iter_mut().find(|room| room.id == update.room_id) else {
        return false;
    };
    let changed = room.clients != update.clients || room.detail != update.detail;
    room.clients = update.clients;
    room.detail = update.detail;
    changed
}

pub fn room_closed(list: &mut Vec<ActivityRoom>, closed: &ActivityRoomClosed) -> bool {
    let before = list.len();
    list.retain(|room| room.id != closed.room_id);
    list.len() != before
}

pub fn channel_rooms_deleted(list: &mut Vec<ActivityRoom>, channel_id: &ChannelId) -> bool {
    let before = list.len();
    list.retain(|room| room.channel_id != *channel_id);
    list.len() != before
}

pub fn find_room<'a>(list: &'a [ActivityRoom], room_id: &RoomId) -> Option<&'a ActivityRoom> {
    list.iter().find(|room| room.id == *room_id)
}

/// A channel's open rooms, oldest first.
pub fn rooms_in_channel<'a>(
    list: &'a [ActivityRoom],
    channel_id: &ChannelId,
) -> Vec<&'a ActivityRoom> {
    let mut rooms: Vec<_> = list
        .iter()
        .filter(|room| room.channel_id == *channel_id)
        .collect();
    rooms.sort_by_key(|room| room.opened_at);
    rooms
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, json};

    use super::*;
    use crate::types::Snowflake;

    fn wire(id: &str, channel: u64, extra: Value) -> Value {
        let mut room = json!({
            "id": id, "channel_id": channel.to_string(), "activity_id": "connect4",
            "creator": "1", "clients": [], "opened_at": 1000
        });
        let fields: &mut Map<_, _> = room.as_object_mut().unwrap();
        fields.extend(extra.as_object().unwrap().clone());
        room
    }

    fn room_with(id: &str, channel: u64, extra: Value) -> ActivityRoom {
        serde_json::from_value(wire(id, channel, extra)).unwrap()
    }

    fn room(id: &str, channel: u64) -> ActivityRoom {
        room_with(id, channel, json!({}))
    }

    fn update(value: Value) -> ActivityRoomUpdate {
        serde_json::from_value(value).unwrap()
    }

    fn closed(id: &str) -> ActivityRoomClosed {
        serde_json::from_value(json!({"room_id": id, "channel_id": "1"})).unwrap()
    }

    fn found<'a>(list: &'a [ActivityRoom], id: &str) -> Option<&'a ActivityRoom> {
        find_room(list, &RoomId::new(id).unwrap())
    }

    fn ids(list: &[ActivityRoom]) -> Vec<&str> {
        list.iter().map(|room| room.id.as_str()).collect()
    }

    fn clients(ids: &[u64]) -> Vec<Snowflake> {
        ids.iter().copied().map(Snowflake::from).collect()
    }

    #[test]
    fn ready_gives_the_list_and_a_missing_or_bad_rooms_field_gives_none() {
        let ready = json!([wire("r1", 1, json!({})), wire("r2", 2, json!({}))]);
        assert_eq!(rooms_from_ready(&ready), [room("r1", 1), room("r2", 2)]);
        // Indexing a missing field gives null.
        assert!(rooms_from_ready(&json!({})["rooms"]).is_empty());
        assert!(rooms_from_ready(&json!("rooms")).is_empty());
        let mixed =
            json!([null, {"id": ""}, {"id": 5}, wire("", 1, json!({})), wire("r1", 1, json!({}))]);
        assert_eq!(rooms_from_ready(&mixed), [room("r1", 1)]);
    }

    #[test]
    fn a_room_without_clients_reads_as_empty_clients() {
        let mut bare = wire("r1", 1, json!({}));
        bare.as_object_mut().unwrap().remove("clients");
        assert!(rooms_from_ready(&json!([bare]))[0].clients.is_empty());
        let mut list = Vec::new();
        room_opened(&mut list, serde_json::from_value(bare).unwrap());
        assert!(list[0].clients.is_empty());
        assert!(
            room_with("r1", 1, json!({"clients": null}))
                .clients
                .is_empty()
        );
    }

    #[test]
    fn opened_adds_a_new_room_and_replaces_a_known_one() {
        let mut list = Vec::new();
        assert!(room_opened(&mut list, room("r1", 1)));
        assert!(room_opened(&mut list, room("r2", 1)));
        assert_eq!(ids(&list), ["r1", "r2"]);
        let fuller = room_with("r1", 1, json!({"clients": ["1", "2"]}));
        assert!(room_opened(&mut list, fuller.clone()));
        assert_eq!(ids(&list), ["r1", "r2"]);
        assert_eq!(found(&list, "r1").unwrap().clients, clients(&[1, 2]));
        assert!(!room_opened(&mut list, fuller));
        assert!(ActivityRoom::deserialize(&Value::Null).is_err());
    }

    #[test]
    fn updated_changes_a_known_room_and_ignores_an_unknown_one() {
        let before = [room("r1", 1), room("r2", 1)];
        let mut list = before.to_vec();
        assert!(room_updated(
            &mut list,
            update(json!({"room_id": "r2", "channel_id": "1", "clients": ["3"]}))
        ));
        assert_eq!(found(&list, "r2").unwrap().clients, clients(&[3]));
        assert_eq!(list[0], before[0]);

        let after = list.clone();
        assert!(!room_updated(
            &mut list,
            update(json!({"room_id": "nope", "channel_id": "1", "clients": ["3"]}))
        ));
        assert_eq!(list, after);

        // An update without clients leaves the room with none.
        room_updated(
            &mut list,
            update(json!({"room_id": "r2", "channel_id": "1"})),
        );
        assert!(found(&list, "r2").unwrap().clients.is_empty());
    }

    #[test]
    fn closed_removes_a_known_room_and_ignores_an_unknown_one() {
        let mut list = vec![room("r1", 1), room("r2", 1)];
        assert!(room_closed(&mut list, &closed("r1")));
        assert_eq!(ids(&list), ["r2"]);
        assert!(!room_closed(&mut list, &closed("nope")));
        assert_eq!(ids(&list), ["r2"]);
    }

    #[test]
    fn a_deleted_channel_takes_its_rooms() {
        let mut list = vec![room("r1", 1), room("r2", 2), room("r3", 1)];
        assert!(!channel_rooms_deleted(&mut list, &Snowflake::from(9)));
        assert_eq!(list.len(), 3);
        assert!(channel_rooms_deleted(&mut list, &Snowflake::from(1)));
        assert_eq!(ids(&list), ["r2"]);
    }

    #[test]
    fn a_channel_lists_its_own_rooms_oldest_first() {
        let list = [
            room_with("r1", 1, json!({"opened_at": 30})),
            room_with("r2", 2, json!({"opened_at": 10})),
            room_with("r3", 1, json!({"opened_at": 20})),
        ];
        let in_channel = |channel: u64| -> Vec<&str> {
            rooms_in_channel(&list, &Snowflake::from(channel))
                .iter()
                .map(|room| room.id.as_str())
                .collect()
        };
        assert_eq!(in_channel(1), ["r3", "r1"]);
        assert!(in_channel(9).is_empty());
        assert!(found(&list, "r9").is_none());
    }

    #[test]
    fn a_room_keeps_its_detail_from_ready_and_from_opened() {
        let playing = json!({"detail": "Now playing: Clocks"});
        let ready = rooms_from_ready(&json!([wire("r1", 1, playing.clone())]));
        assert_eq!(ready[0].detail.as_deref(), Some("Now playing: Clocks"));
        let mut list = Vec::new();
        room_opened(&mut list, room_with("r1", 1, playing));
        assert_eq!(list[0].detail.as_deref(), Some("Now playing: Clocks"));
        assert_eq!(room("r1", 1).detail, None);
    }

    #[test]
    fn updated_replaces_the_detail_and_a_missing_one_clears_it() {
        let old = [room_with("r1", 1, json!({"detail": "old"}))];
        let mut list = old.to_vec();
        room_updated(
            &mut list,
            update(json!({"room_id": "r1", "channel_id": "1", "clients": [], "detail": "new"})),
        );
        assert_eq!(list[0].detail.as_deref(), Some("new"));
        let mut list = old.to_vec();
        room_updated(
            &mut list,
            update(json!({"room_id": "r1", "channel_id": "1", "clients": ["2"]})),
        );
        assert_eq!(list[0].detail, None);
        assert_eq!(list[0].clients, clients(&[2]));
    }

    #[test]
    fn a_detail_that_is_not_a_string_is_dropped() {
        let ready = rooms_from_ready(&json!([wire("r1", 1, json!({"detail": 5}))]));
        assert_eq!(ready[0].detail, None);
        assert_eq!(room_with("r1", 1, json!({"detail": null})).detail, None);
        let mut list = vec![room_with("r1", 1, json!({"detail": "old"}))];
        room_updated(
            &mut list,
            update(json!({"room_id": "r1", "channel_id": "1", "clients": [], "detail": {}})),
        );
        assert_eq!(list[0].detail, None);
    }
}
