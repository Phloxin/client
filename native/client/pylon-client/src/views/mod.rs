// Modular GPUI view entities for `pylon-client`.
//
// Each submodule owns an entity subscribed to its own `Changed` bits on `ClientApp` so views can
// be developed and refined independently without modifying `app.rs` or `root.rs`.

pub mod activity_card;
pub mod activity_renderer;
pub mod activity_view;
pub mod add_channel;
pub mod admin;
pub mod attachment_inline;
pub mod bell_inbox;
pub mod bookmarks;
pub mod call_page;
pub mod chat_feed;
pub mod chat_view;
pub mod chrome;
pub mod composer;
pub mod confirm;
pub mod connection;
pub mod connection_info;
pub mod crop_dialog;
pub mod dock;
pub mod embed_card;
pub mod emoji_popover;
pub mod files_tab;
pub mod header;
pub mod incoming;
pub mod media;
pub mod member_menu;
pub mod menus;
pub mod message_row;
pub mod notices;
pub mod pane_layout;
pub mod parts;
pub mod player;
pub mod poll_card;
pub mod poll_dialog;
pub mod popout_window;
pub mod profile;
pub mod reconnecting;
pub mod reset_code;
pub mod roles_popup;
pub mod server_traffic;
pub mod settings;
pub mod share_picker;
pub mod sidebar;
pub mod sign_in;
pub mod stage;
pub mod stage_mount;
pub mod stream_settings;
pub mod tile;
pub mod tile_menu;
pub mod update_prompt;
pub mod viewers;
pub mod web_surface;

#[cfg(test)]
pub(crate) mod test_window;
