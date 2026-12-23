// What a program needs to host a call in a window: a supervisor around the process that does it,
// that process's heartbeat, crash log and way out, the recovery of a lost video layer, and what
// joins that layer to the window.

pub mod crash;
pub mod exit;
pub mod heartbeat;
pub mod layer_glue;
pub mod parent;
pub mod program;
pub mod recovery_driver;
pub mod supervisor;
