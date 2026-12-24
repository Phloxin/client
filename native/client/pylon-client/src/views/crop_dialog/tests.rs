use gpui::{TestAppContext, point};
use pylon_chat_api::{AdminAsk, Permissions};
use pylon_client_state::AdminAction;

use super::*;
use crate::views::{
    roles_popup::tests::{Asked, window},
    test_window::TestWindow,
};

/// "Roles and Groups" is open and the picture of a new group was pressed.
fn asked_for_a_picture(cx: &mut TestAppContext) -> (TestWindow<'_>, Asked) {
    let (mut w, asked) = window(Permissions::MANAGE_ROLES, 0, cx);
    w.act(Action::Admin(AdminAction::OpenRoles));
    w.click("group-icon");
    (w, asked)
}

/// Picks a wide picture, blue at its left and yellow at its right.
pub(crate) fn pick(w: &mut TestWindow<'_>) {
    let path = std::env::temp_dir().join(format!("pylon-crop-{}.png", std::process::id()));
    std::fs::write(&path, crate::fixture::picture_to_pick(0)).unwrap();
    let picked = path.clone();
    w.cx.simulate_path_prompt_response(move |_| Some(vec![picked]));
    w.cx.run_until_parked();
    let _ = std::fs::remove_file(path);
}

fn made(name: &str, w: &mut TestWindow<'_>, asked: &Asked) -> Option<String> {
    w.click("group-name");
    w.type_text(name);
    w.click("group-create");
    match &asked.take()[..] {
        [AdminAsk::CreateGroup { name: made, icon }] if made == name => icon.clone(),
        other => panic!("{other:?}"),
    }
}

#[gpui::test]
fn the_square_that_was_chosen_goes_to_who_asked_for_the_picture(cx: &mut TestAppContext) {
    let (mut w, asked) = asked_for_a_picture(cx);
    pick(&mut w);
    assert!(w.shows("crop-dialog"));
    w.click("crop-apply");
    assert!(!w.shows("crop-dialog") && w.shows("roles-popup"));
    let middle = made("Owls", &mut w, &asked).unwrap();
    assert!(middle.starts_with("data:image/jpeg;base64,"));

    // The picture went with the group, and is not that of the next one.
    assert_eq!(made("Larks", &mut w, &asked), None);

    // Dragged aside it is another square.
    w.click("group-icon");
    pick(&mut w);
    let at = w.at("cropper-frame");
    w.press_and_drag(at, at + point(px(90.0), px(0.0)));
    w.release(at);
    w.click("crop-apply");
    let aside = made("Rooks", &mut w, &asked).unwrap();
    assert_ne!(aside, middle);
}

#[gpui::test]
fn turning_back_leaves_everything_as_it_was(cx: &mut TestAppContext) {
    let (mut w, asked) = asked_for_a_picture(cx);
    pick(&mut w);
    w.click("crop-cancel");
    assert!(!w.shows("crop-dialog"));
    w.click("group-icon");
    pick(&mut w);
    w.keys("escape");
    // Escape is the upper dialog's alone.
    assert!(!w.shows("crop-dialog") && w.shows("roles-popup"));
    assert_eq!(made("Larks", &mut w, &asked), None);
}
