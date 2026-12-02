//! The editors of ScyStream, ScyCast, ScyNINJAM and ScyTune: typed settings and switches land
//! in REAPER's state and undo, a NINJAM login reaches the effect and is kept outside the
//! project for the next window, and the remote channels of a session on a local test server
//! are muted and panned. The plugin browser adds every stock emulation.

use egui::accesskit::{Role, Toggled};
use egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use scythe_engine::builtin::{stock_slot, stock_state};
use scythe_engine::fx::FxOwner;
use scythe_engine::stock::ninjam::server::{BOT, Config, Server};
use scythe_engine::stock::ninjam::{self, Login, Status};
use scythe_engine::stock::reaninjam::{ChannelMix, NEW_CHANNEL_GAIN, Ninjam};
use scythe_engine::stock::{reacast, reastream, reatune};

use super::TestApp;

/// Adds stock effect `name` holding `state` to Drums and opens its editor.
fn open(t: &mut TestApp, name: &str, state: &[u8]) -> usize {
    let slot = stock_slot(scythe_engine::stock::by_name(name).unwrap(), state);
    let drums = t.track("Drums").id;
    t.app().edit("Add FX", |p| p.track_mut(drums).unwrap().fx.push(slot));
    let index = t.track("Drums").fx.len() - 1;
    t.until("the effect to run", 10.0, move |t| {
        let slot = t.track("Drums").fx[index].clone();
        crate::ui::fx_editor::kind(t.app(), Some(drums), &slot, index).is_some()
    });
    crate::ui::fx_editor::toggle(t.app(), Some(drums), index);
    t.frames(3);
    index
}

fn is_mute(n: &egui_kittest::Node<'_>) -> bool {
    n.accesskit_node().label().is_some_and(|l| l.starts_with("Mute "))
}

/// Where the pan field of the remote channel with mute switch `mute` is: just right of it.
fn pan_field(t: &TestApp, mute: &str) -> egui::Rect {
    let m = t.h.get_by_role_and_label(Role::CheckBox, mute).rect();
    egui::Rect::from_min_size(egui::pos2(m.right() + 8.0, m.top()), egui::vec2(92.0, m.height()))
}

/// The volume field right of that pan field, to the row's end.
fn volume_field(t: &TestApp, mute: &str) -> egui::Rect {
    let pan = pan_field(t, mute);
    egui::Rect::from_min_size(egui::pos2(pan.right() + 8.0, pan.top()), egui::vec2(168.0, pan.height()))
}

/// Double-clicks a value field, types `text` over its number and presses Enter.
fn type_over(t: &mut TestApp, field: egui::Rect, text: &str) {
    t.double_click_at(field.center());
    t.type_text(text);
    t.key(Key::Enter);
}

fn amp_db(gain: f32) -> f32 {
    20.0 * gain.log10()
}

fn close(t: &mut TestApp, index: usize) {
    let drums = t.track("Drums").id;
    crate::ui::fx_editor::toggle(t.app(), Some(drums), index);
    t.frames(2);
}

fn state(t: &TestApp, index: usize) -> Vec<u8> {
    stock_state(&t.track("Drums").fx[index]).expect("a stock state")
}

/// Types `text` over the field that shows `placeholder` when empty, and presses Enter.
fn type_into(t: &mut TestApp, placeholder: &str, text: &str) {
    let wanted = placeholder.to_owned();
    t.until(placeholder, 10.0, move |t| t.h.query_by(|n| n.data().placeholder() == Some(wanted.as_str())).is_some());
    let rect = t.h.get_by(|n| n.data().placeholder() == Some(placeholder)).rect();
    t.click_at(rect.center());
    t.key_mod(Modifiers::COMMAND, Key::A);
    t.type_text(text);
    t.key(Key::Enter);
}

#[test]
fn network_and_tuner_editors_change_their_effects() {
    let mut t = TestApp::live("network_fx");

    let mut fresh = Vec::new();
    reastream::Settings { send: false, channels: 2, enabled: true, identifier: "default".into(), host: String::new() }
        .write(&mut fresh);
    let stream = open(&mut t, "ReaStream", &fresh);
    type_into(&mut t, "Identifier", "stage");
    assert_eq!(reastream::Settings::parse(&state(&t, stream)).unwrap().identifier, "stage");
    assert!(t.has("Waiting for \u{201c}stage\u{201d} on UDP port 58710"), "{:#?}", t.labels());
    t.click("Send");
    assert!(reastream::Settings::parse(&state(&t, stream)).unwrap().send);
    type_into(&mut t, "Destination", "127.0.0.1:58799");
    assert_eq!(&state(&t, stream)[44..60], b"127.0.0.1:58799\0");
    let channels = t.h.get_by_role_and_label(Role::SpinButton, "2").rect();
    type_over(&mut t, channels, "4");
    assert_eq!(reastream::Settings::parse(&state(&t, stream)).unwrap().channels, 4, "a typed parameter");
    for _ in 0..4 {
        t.key_mod(Modifiers::COMMAND, Key::Z);
    }
    assert_eq!(state(&t, stream), fresh, "undo takes the typed settings back");
    close(&mut t, stream);

    let mut fresh = vec![0u8; reacast::STATE_LEN];
    let mut s = reacast::Settings::parse(&fresh).unwrap();
    (s.gain, s.host, s.sample_rate, s.channels, s.bitrate) = (1.0, "localhost:8000".into(), 44100, 2, 128);
    s.write(&mut fresh);
    let cast = open(&mut t, "ReaCast", &fresh);
    type_into(&mut t, "Title", "Encore");
    type_into(&mut t, "Port", "8010");
    type_into(&mut t, "Password", "hunter2");
    let s = reacast::Settings::parse(&state(&t, cast)).unwrap();
    assert_eq!((s.title.as_str(), s.host.as_str(), s.password.as_str()), ("Encore", "localhost:8010", "hunter2"));
    let shown = |t: &TestApp| t.h.query_all_by_role(Role::PasswordInput).count();
    assert_eq!(shown(&t), 1, "the password is hidden");
    t.click("Show");
    assert_eq!(shown(&t), 0, "and shown on request");
    t.click_role(Role::CheckBox, "Broadcast");
    assert!(reacast::Settings::parse(&state(&t, cast)).unwrap().broadcast);
    let listed =
        |t: &TestApp| t.h.get_by_role_and_label(Role::CheckBox, "List in directory").accesskit_node().toggled();
    assert_eq!(listed(&t), Some(Toggled::False));
    t.click_role(Role::CheckBox, "List in directory");
    assert!(reacast::Settings::parse(&state(&t, cast)).unwrap().public, "the public flag is set");
    assert_eq!(state(&t, cast)[1032..1036], 1u32.to_le_bytes(), "where REAPER keeps it");
    assert_eq!(listed(&t), Some(Toggled::True));
    t.key_mod(Modifiers::COMMAND, Key::Z);
    assert!(!reacast::Settings::parse(&state(&t, cast)).unwrap().public, "undone");
    close(&mut t, cast);

    let markers = [0xef, 0xbe, 0xad, 0xde, 0x0d, 0xf0, 0xad, 0xde];
    let kept = t.app().ninjam_login.clone();
    let _ = std::fs::remove_file(kept.path());
    let ninjam = open(&mut t, "ReaNINJAM", &markers);
    type_into(&mut t, "Server", "127.0.0.1:1");
    type_into(&mut t, "User name", "drums");
    type_into(&mut t, "Password", "pw");
    t.click("Connect");
    let last = kept.load().expect("the login is kept in Scythe's settings");
    assert_eq!((last.host.as_str(), last.user.as_str(), last.password), ("127.0.0.1:1", "drums", None));
    assert!(!std::fs::read_to_string(kept.path()).unwrap().contains("pw"), "no password unless remembered");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(kept.path()).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let drums = t.track("Drums").id;
    let owner = FxOwner::Track(drums);
    let slots = crate::ui::fx_editor::chain_slots(t.app(), &owner);
    let inst = t.app().engine.fx().instance_at(&owner, &slots, &[ninjam]).unwrap();
    let status = || inst.with(|e| e.as_any_mut()?.downcast_mut::<Ninjam>().map(|n| n.status())).flatten();
    t.until("the refusal", 20.0, |_| matches!(status(), Some(Status::Failed(_))));
    let Some(Status::Failed(why)) = status() else { unreachable!() };
    t.wait_has(&why);
    let login = inst.with(|e| e.as_any_mut()?.downcast_mut::<Ninjam>()?.login().cloned()).flatten();
    let want = Login {
        host: "127.0.0.1:1".into(),
        user: "drums".into(),
        password: "pw".into(),
        anonymous: true,
        ..Default::default()
    };
    assert_eq!(login, Some(want), "the typed login reached the effect");
    assert_eq!(state(&t, ninjam), markers, "REAPER keeps no login in the project");

    let server = Server::start(Config { bpm: 120, bpi: 8, ..Default::default() }, 0).unwrap();
    let tone: Vec<f32> = (0..4800).flat_map(|i| [0.1 * (i as f32 * 0.05).sin(); 2]).collect();
    server.inject(0, ninjam::encode(&tone, 2, 48000, 4.0).unwrap());
    let mut keys = Ninjam::new(&markers, 48000, true);
    keys.channel_name = "piano".into();
    let login = Login { host: server.addr.to_string(), user: "keys".into(), anonymous: true, ..Default::default() };
    keys.connect(login).unwrap();
    type_into(&mut t, "Server", &server.addr.to_string());
    t.click_role(Role::CheckBox, "Remember password");
    t.click("Connect");
    let last = kept.load().unwrap();
    assert_eq!((last.host, last.password.as_deref()), (server.addr.to_string(), Some("pw")), "remembered on request");
    t.until("two remote channels", 20.0, |t| t.h.query_all_by_role(Role::CheckBox).filter(is_mute).count() == 2);
    t.click_role(Role::CheckBox, "Mute bot \u{b7} bot");
    let pan = pan_field(&t, "Mute keys \u{b7} piano");
    t.drag(pan.center(), pan.center() - egui::vec2(60.0, 0.0));
    let mix = |user: &str| {
        let user = user.to_owned();
        inst.with(move |e| {
            let n = e.as_any_mut()?.downcast_mut::<Ninjam>()?;
            let found = n.session()?.channels.lock().ok()?.iter().find(|c| c.user.starts_with(&user))?.clone();
            Some(n.channel_mix(&found.user, found.index))
        })
        .flatten()
    };
    assert_eq!(mix(BOT), Some(ChannelMix { gain: NEW_CHANNEL_GAIN, pan: 0.0, mute: true }));
    let keys_mix = mix("keys@").unwrap();
    assert_eq!((keys_mix.gain, keys_mix.mute), (NEW_CHANNEL_GAIN, false));
    assert!((-0.6..=-0.3).contains(&keys_mix.pan), "dragging left pans left: {}", keys_mix.pan);
    type_over(&mut t, pan, "R25");
    let volume = volume_field(&t, "Mute keys \u{b7} piano");
    type_over(&mut t, volume, "-3");
    let keys_mix = mix("keys@").unwrap();
    assert_eq!(keys_mix.pan, 0.25, "a typed pan");
    assert!((amp_db(keys_mix.gain) + 3.0).abs() < 1e-3, "a typed volume: {}", keys_mix.gain);
    assert_eq!(mix(BOT), Some(ChannelMix { gain: NEW_CHANNEL_GAIN, pan: 0.0, mute: true }), "only that row");
    assert_eq!(state(&t, ninjam), markers, "REAPER keeps no channel mix in the project");
    close(&mut t, ninjam);
    let other = open(&mut t, "ReaNINJAM", &markers);
    let field = |t: &TestApp, placeholder: &str| t.h.get_by(|n| n.data().placeholder() == Some(placeholder)).value();
    assert_eq!(field(&t, "Server"), Some(server.addr.to_string()), "a new window starts from the last login");
    assert_eq!(field(&t, "User name").as_deref(), Some("drums"));
    let remember = t.h.get_by_role_and_label(Role::CheckBox, "Remember password");
    assert_eq!(remember.accesskit_node().toggled(), Some(Toggled::True));
    close(&mut t, other);

    let fresh: Vec<u8> = reatune::DEFAULTS.iter().flat_map(|w| w.to_le_bytes()).collect();
    let tune = open(&mut t, "ReaTune", &fresh);
    t.click_role(Role::CheckBox, "Automatic correction");
    t.click_role(Role::CheckBox, "Note C");
    let s = reatune::TuneSettings::parse(&state(&t, tune));
    assert!(s.correct);
    assert_eq!(s.scale, 0xfff & !(1 << 3));
    t.key_mod(Modifiers::COMMAND, Key::Z);
    assert_eq!(reatune::TuneSettings::parse(&state(&t, tune)).scale, 0xfff);
}

/// The plugin browser offers every stock emulation, adds it in the state REAPER gives a fresh
/// instance, and the effect runs.
#[test]
fn the_plugin_browser_adds_every_stock_emulation() {
    use scythe_engine::builtin::Builtin;
    let mut t = TestApp::live("browser_stock");
    let drums = t.track("Drums").id;
    for b in Builtin::ALL.into_iter().filter(|b| b.stock().is_some()) {
        t.click("Track Drums");
        t.wait_has("Add plugin");
        let over = egui::pos2(t.rect("Add plugin").center().x, super::SIZE.y / 2.0);
        t.scroll_to(over, "Add plugin");
        t.click("Add plugin");
        t.scroll_to(over, b.label());
        t.click(b.label());
        let index = t.track("Drums").fx.len() - 1;
        let slot = t.track("Drums").fx[index].clone();
        assert_eq!(slot.name, b.slot().name, "{}", b.label());
        assert_eq!(stock_state(&slot), Some(b.default_state()), "{}", b.label());
        let owner = FxOwner::Track(drums);
        t.until(b.label(), 10.0, move |t| {
            let slots = crate::ui::fx_editor::chain_slots(t.app(), &owner);
            t.app().engine.fx().instance_at(&owner, &slots, &[index]).is_some()
        });
    }
}
