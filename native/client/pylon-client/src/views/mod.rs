// Modular GPUI view entities for `pylon-client`.
//
// Each submodule owns an entity subscribed to its own `Changed` bits on `ClientApp` so views can
// be developed and refined independently without modifying `app.rs` or `root.rs`.

pub mod call_page;
pub mod confirm;
pub mod connection;
pub mod dock;
pub mod incoming;
pub mod member_menu;
pub mod notices;
pub mod settings;
pub mod share_picker;
pub mod sidebar;
pub mod sign_in;
pub mod stage;
pub mod stream_settings;
pub mod tile;
pub mod tile_menu;
