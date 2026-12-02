//! ScySampler from the plugin browser: it arrives without a sample, its editor offers to choose
//! one, and a sample loaded into the running effect shows there by name.

use egui::accesskit::Role;
use scythe_engine::builtin::{Builtin, stock_state};
use serde_json::json;

use super::TestApp;
use crate::file_dialog::{Fake, fake};

#[test]
fn the_sampler_is_added_from_the_browser_and_its_editor_loads_a_sample() {
    let mut t = TestApp::live("sampler");
    t.click("Track Drums");
    t.wait_has("Add plugin");
    let over = egui::pos2(t.rect("Add plugin").center().x, super::SIZE.y / 2.0);
    t.scroll_to(over, "Add plugin");
    t.click("Add plugin");
    t.scroll_to(over, "Sampler");
    t.click("Sampler");
    let slot = t.track("Drums").fx[0].clone();
    assert_eq!(slot.name, "VSTi: ReaSamplOmatic5000 (Cockos)");
    assert_eq!(stock_state(&slot), Some(Builtin::Sampler.default_state()));
    let drums = t.track("Drums").id;
    t.until("the sampler to run", 10.0, move |t| {
        let slot = t.track("Drums").fx[0].clone();
        crate::ui::fx_editor::kind(t.app(), Some(drums), &slot, 0).is_some()
    });

    t.click_role(Role::Button, "Edit");
    assert!(crate::ui::fx_editor::is_open(t.app(), Some(drums), 0), "the editor opened");
    t.wait_has("No sample loaded");
    fake(Some(Fake::NoDialog));
    t.click("Choose sample…");
    t.wait_has(scythe_chooser::NO_DIALOG);
    fake(None);

    let file = t.dir.join("tone.wav");
    let loaded = scythe_session::api::execute_json(
        &mut t.app().session,
        json!({"cmd": "fx.sample", "track": "Drums", "index": 0, "file": "tone.wav"}),
    )
    .unwrap();
    assert_eq!(loaded["file"], file.to_string_lossy().as_ref());
    t.wait_has("tone.wav");
    let state = stock_state(&t.track("Drums").fx[0]).unwrap();
    assert!(state.starts_with(file.to_string_lossy().as_bytes()));
}
