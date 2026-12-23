/// The id of the call client to the desktop: its window's and that of its installed `.desktop` file.
pub const APP_ID: &str = "app.pylon.client.native";

/// What differs between the programs that host a call in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Program {
    /// What it calls itself in what it prints.
    pub name: &'static str,
    /// The folder it keeps its files in when it is given none.
    pub data_dir: DataDir,
    /// Where the call that is on is noted, under the data folder.
    pub state_file: &'static str,
    /// Where the last panic is written, under the data folder.
    pub crash_log: &'static str,
    pub on_third_failure: OnThirdFailure,
}

/// The name of a program's folder among those of the user's other programs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataDir {
    pub name: &'static str,
    /// Under `%LOCALAPPDATA%`, on Windows.
    pub local_app_data: &'static str,
}

/// What follows a worker's third failure within 60 s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnThirdFailure {
    /// The supervisor prints why and ends.
    Stop,
    /// The reason is shown in a window. The supervisor does not do this yet: it stops.
    SayWhy,
}

impl Program {
    /// The measuring viewer.
    pub const VIEWER: Self = Self {
        name: "pylon-native-viewer",
        data_dir: DataDir {
            name: "pylon-native",
            local_app_data: "PylonNative",
        },
        state_file: "active-call.json",
        crash_log: "logs/crash-last.log",
        on_third_failure: OnThirdFailure::Stop,
    };

    /// The call client.
    pub const CLIENT: Self = Self {
        name: "pylon-client",
        data_dir: DataDir {
            name: "pylon-client",
            local_app_data: "PylonClient",
        },
        state_file: "client-active-call.json",
        crash_log: "logs/client-crash-last.log",
        on_third_failure: OnThirdFailure::SayWhy,
    };
}
