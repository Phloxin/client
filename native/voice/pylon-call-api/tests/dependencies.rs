/// An interface is built against this crate without the call core, a media engine or an async
/// runtime, so nothing of those may come in with it.
#[test]
fn the_crate_depends_only_on_the_ids_the_sink_id_and_serde() {
    let manifest = include_str!("../Cargo.toml");
    let tables: Vec<&str> = manifest
        .lines()
        .filter(|line| line.starts_with('[') && line.contains("dependencies"))
        .collect();
    assert_eq!(tables, ["[dependencies]", "[dev-dependencies]"]);
    let names: Vec<&str> = manifest
        .lines()
        .skip_while(|line| *line != "[dependencies]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('=').map(|(name, _)| name.trim()))
        .collect();
    assert_eq!(names, ["pylon-voice-signal", "pylon-video-output", "serde"]);
}
