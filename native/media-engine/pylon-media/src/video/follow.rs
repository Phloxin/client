// Which window a share moves to when the window it was on is replaced by another window of the
// same application: a game that opens in a window of its own and hides the client that launched
// it, and the client coming back when the game exits.
//
// The rule is narrow on purpose. A share moves only once its window can no longer be captured:
// going after a new window while the shared one is still there would take the share into a window
// the person never picked.
//
// No I/O: the windows there are and the processes that run are handed in.

use std::collections::{HashMap, HashSet};

use audio_capture_core::ProcessEntry;

/// Where the walk up the parents stops: the shell, the service hosts and the usual script hosts.
/// Walking past them would root everything the person launched at the shell, and every window
/// would be related to every other one.
const HOSTS: [&str; 16] = [
    "system",
    "idle",
    "explorer.exe",
    "services.exe",
    "svchost.exe",
    "wininit.exe",
    "winlogon.exe",
    "userinit.exe",
    "runtimebroker.exe",
    "dllhost.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "windowsterminal.exe",
    "conhost.exe",
    "applicationframehost.exe",
];

fn is_host(exe: &str) -> bool {
    HOSTS.iter().any(|host| exe.eq_ignore_ascii_case(host))
}

/// The most parents walked up, so that a long chain of launchers cannot make a long loop.
const MAX_DEPTH: usize = 8;

/// The window being shared, and the root process of its application as it was when the share
/// started.
#[derive(Clone, Copy, Debug)]
pub struct SharedWindow<'a> {
    pub id: &'a str,
    pub root: Option<u32>,
}

/// A window that can be captured now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub name: String,
    /// The process that owns it, 0 when not known.
    pub pid: u32,
}

/// The window to move to, and which rule chose it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowTarget {
    pub id: String,
    pub name: String,
    pub via: FollowRule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowRule {
    /// A window the share was on before is back.
    Previous,
    /// A new window of the same application.
    Related,
}

/// The oldest ancestor of `pid` that is still the same application: two windows are of one
/// application when their roots are the same. `None` when the process is not running or `pid` is
/// not known (0).
pub fn app_root(pid: u32, processes: &[ProcessEntry]) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    let by_pid: HashMap<u32, &ProcessEntry> = processes.iter().map(|entry| (entry.pid, entry)).collect();
    let mut current = *by_pid.get(&pid)?;
    // A window owned directly by a shared shell or host process must never match another
    // unrelated window hosted by that same process.
    if is_host(&current.exe) {
        return None;
    }
    let mut seen = HashSet::from([current.pid]);
    for _ in 0..MAX_DEPTH {
        // A parent that has exited, or whose number has been given again further down the chain,
        // ends the walk.
        let Some(&parent) = by_pid.get(&current.ppid) else { break };
        if is_host(&parent.exe) || !seen.insert(parent.pid) {
            break;
        }
        current = parent;
    }
    Some(current.pid)
}

/// The window the share should move to, `None` to stay. `known_ids` are the windows that were
/// there when the share started or last moved, `previous` those it has come from, oldest first.
pub fn pick_follow_target(
    shared: &SharedWindow<'_>,
    candidates: &[Candidate],
    processes: &[ProcessEntry],
    known_ids: &[String],
    previous: &[String],
) -> Option<FollowTarget> {
    let there = |id: &str| candidates.iter().find(|candidate| candidate.id == id);
    let target = |candidate: &Candidate, via| FollowTarget {
        id: candidate.id.clone(),
        name: candidate.name.clone(),
        via,
    };
    if shared.id.is_empty() || there(shared.id).is_some() {
        return None;
    }

    // A window the share came from can be captured again: the game exited and put the client back.
    // Asked first, since it is an exact match, and the only way back to a window that was already
    // there when the share started.
    if let Some(back) = previous.iter().rev().find_map(|id| there(id)) {
        return Some(target(back, FollowRule::Previous));
    }

    // Else a window of the same application that was not there before. One that was is left alone:
    // moving into it would show something the person never chose to share.
    let root = shared.root?;
    let mut related = candidates
        .iter()
        .filter(|candidate| !known_ids.contains(&candidate.id) && app_root(candidate.pid, processes) == Some(root));
    // Two that would do are none: the wrong window would show what is in it.
    match (related.next(), related.next()) {
        (Some(only), None) => Some(target(only, FollowRule::Related)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, ppid: u32, exe: &str) -> ProcessEntry {
        ProcessEntry { pid, ppid, exe: exe.into() }
    }

    /// The shell launches the Riot client, which launches the League client, which launches the
    /// game as a process of its own. Notepad is another program the person has open.
    fn processes() -> Vec<ProcessEntry> {
        vec![
            process(1, 0, "explorer.exe"),
            process(10, 1, "RiotClientServices.exe"),
            process(11, 10, "LeagueClient.exe"),
            process(12, 11, "LeagueClientUx.exe"),
            process(13, 11, "League of Legends.exe"),
            process(20, 1, "notepad.exe"),
        ]
    }

    const CLIENT: &str = "window:100:0";
    const GAME: &str = "window:200:0";
    const NOTEPAD: &str = "window:300:0";

    fn window(id: &str, name: &str, pid: u32) -> Candidate {
        Candidate { id: id.into(), name: name.into(), pid }
    }

    fn client_window() -> Candidate {
        window(CLIENT, "League of Legends", 12)
    }

    fn game_window() -> Candidate {
        window(GAME, "League of Legends (TM) Client", 13)
    }

    fn notepad_window() -> Candidate {
        window(NOTEPAD, "Untitled - Notepad", 20)
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|&id| id.to_owned()).collect()
    }

    fn pick(id: &str, root: Option<u32>, candidates: &[Candidate], known: &[&str], previous: &[&str]) -> Option<FollowTarget> {
        pick_follow_target(&SharedWindow { id, root }, candidates, &processes(), &ids(known), &ids(previous))
    }

    // Both League processes root at the Riot client. The walk must not carry on into
    // explorer.exe, or every window on the desktop would be related.
    #[test]
    fn the_application_root_stops_below_the_shell() {
        let processes = processes();
        assert_eq!(app_root(12, &processes), Some(10));
        assert_eq!(app_root(13, &processes), Some(10));
        assert_ne!(app_root(20, &processes), app_root(12, &processes));
        assert_eq!(app_root(9999, &processes), None);
    }

    #[test]
    fn a_cycle_of_parents_ends_the_walk() {
        let cyclic = [process(5, 6, "a.exe"), process(6, 5, "b.exe")];
        assert_eq!(app_root(5, &cyclic), Some(6));
    }

    #[test]
    fn a_share_stays_while_its_window_can_still_be_captured() {
        let found = pick(CLIENT, Some(10), &[client_window(), game_window()], &[CLIENT, NOTEPAD], &[]);
        assert_eq!(found, None);
    }

    #[test]
    fn a_share_follows_the_game_window_once_the_client_hides() {
        let found = pick(CLIENT, Some(10), &[game_window(), notepad_window()], &[CLIENT, NOTEPAD], &[]);
        assert_eq!(
            found,
            Some(FollowTarget { id: GAME.into(), name: "League of Legends (TM) Client".into(), via: FollowRule::Related })
        );
    }

    // A window that was open when the share started was not chosen by the person.
    #[test]
    fn a_window_that_was_already_open_is_never_taken() {
        let sibling = window("window:400:0", "Second League Window", 13);
        let found = pick(CLIENT, Some(10), &[sibling], &[CLIENT, "window:400:0"], &[]);
        assert_eq!(found, None);
    }

    #[test]
    fn a_new_window_of_another_application_is_ignored() {
        let found = pick(CLIENT, Some(10), &[notepad_window()], &[CLIENT], &[]);
        assert_eq!(found, None);
    }

    #[test]
    fn two_new_related_windows_are_not_guessed_between() {
        let extra = window("window:400:0", "League Extra", 13);
        let found = pick(CLIENT, Some(10), &[game_window(), extra], &[CLIENT], &[]);
        assert_eq!(found, None);
    }

    // The client was open when the share started, so only the windows the share came from can
    // bring it back there when the game exits.
    #[test]
    fn a_share_goes_back_to_the_client_when_the_game_window_closes() {
        let found = pick(GAME, Some(10), &[client_window(), notepad_window()], &[GAME, NOTEPAD], &[CLIENT]);
        assert_eq!(
            found,
            Some(FollowTarget { id: CLIENT.into(), name: "League of Legends".into(), via: FollowRule::Previous })
        );
    }

    #[test]
    fn nothing_is_followed_when_the_root_was_not_known() {
        let found = pick(CLIENT, None, &[game_window()], &[CLIENT], &[]);
        assert_eq!(found, None);
    }

    // The client can exit when the game starts, which is why the root is recorded when the share
    // starts and not looked up from the window that is gone.
    #[test]
    fn a_share_follows_after_the_launching_process_has_exited() {
        let processes: Vec<_> = processes().into_iter().filter(|p| p.pid != 12).collect();
        let shared = SharedWindow { id: CLIENT, root: Some(10) };
        let found = pick_follow_target(&shared, &[game_window()], &processes, &ids(&[CLIENT]), &[]);
        assert_eq!(found.map(|target| target.id).as_deref(), Some(GAME));
    }

    #[test]
    fn the_window_left_last_is_gone_back_to_first() {
        let found = pick("window:900:0", Some(10), &[client_window(), game_window()], &[], &[CLIENT, GAME]);
        assert_eq!(found.map(|target| target.id).as_deref(), Some(GAME));
    }

    #[test]
    fn an_unknown_process_has_no_root_and_is_never_related() {
        assert_eq!(app_root(0, &[process(0, 0, "idle")]), None);
        let found = pick(CLIENT, Some(10), &[window(GAME, "unknown", 0)], &[CLIENT], &[]);
        assert_eq!(found, None);
    }

    #[test]
    fn the_shell_is_told_by_its_name_in_any_case() {
        let processes = [process(1, 0, "Explorer.EXE"), process(2, 1, "game.exe")];
        assert_eq!(app_root(2, &processes), Some(2));
    }

    // Eight parents up and no further.
    #[test]
    fn a_long_chain_of_launchers_is_walked_eight_parents_up() {
        let chain: Vec<_> = (1..=12).map(|pid| process(pid, pid - 1, "launcher.exe")).collect();
        assert_eq!(app_root(12, &chain), Some(4));
    }

    #[test]
    fn host_processes_themselves_have_no_root_and_never_follow_unrelated_windows() {
        for exe in ["explorer.exe", "windowsterminal.exe", "applicationframehost.exe", "ApplicationFrameHost.EXE"] {
            let procs = [process(100, 1, exe), process(101, 100, "child.exe")];
            assert_eq!(app_root(100, &procs), None, "{exe} itself must not be an application root");
            assert_eq!(app_root(101, &procs), Some(101), "child of {exe} must stop at itself");
            let shared = SharedWindow { id: "window:1:0", root: app_root(100, &procs) };
            let other = Candidate { id: "window:2:0".into(), name: "Unrelated".into(), pid: 100 };
            assert_eq!(pick_follow_target(&shared, &[other], &procs, &ids(&["window:1:0"]), &[]), None, "{exe}");
        }
    }
}
