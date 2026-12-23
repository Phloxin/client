// What a program needs to host a call in a window: a supervisor around the process that does it,
// that process's heartbeat, crash log and way out, the recovery of a lost video layer, what joins
// that layer to the window, single-instance locking, rotating log output, and display wake
// inhibition.

pub mod awake;
pub mod crash;
pub mod exit;
pub mod heartbeat;
pub mod instance;
pub mod layer_glue;
pub mod log_file;
pub mod parent;
pub mod program;
pub mod recovery_driver;
pub mod supervisor;
