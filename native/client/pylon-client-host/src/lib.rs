// What a program needs to host a call in a window: a supervisor around the process that does it,
// that process's heartbeat, crash log and way out, the recovery of a lost video layer, what joins
// that layer to the window, single-instance locking, rotating log output, and display wake
// inhibition. And what it needs from the desktop besides its window: notifications, a tray item, the
// unread count on the dock, how long the user has been away, where the window was, the handoff
// from a second start, whether things are to move less, and the saved servers with their passwords'
// way into the keyring.

pub mod activation;
pub mod attention;
pub mod awake;
pub mod bounds;
pub mod crash;
pub mod exit;
pub mod heartbeat;
pub mod idle;
pub mod instance;
pub mod keychain;
pub mod layer_glue;
pub mod log_file;
pub mod migration;
pub mod notifications;
pub mod parent;
pub mod program;
pub mod recovery_driver;
mod redact;
pub mod reduced_motion;
pub mod supervisor;
mod token_pipe;
pub mod tray;
pub mod updater;
pub mod windows_install;
