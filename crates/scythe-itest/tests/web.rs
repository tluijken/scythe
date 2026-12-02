//! The web UI's pages in headless Chromium against `scythe-server`: each page loads, one action
//! on it reaches the session, and no page throws.

use std::time::Duration;

use scythe_itest::cdp::Browser;
use scythe_itest::{ADMIN, Scythe, live_fixture, test_dir};
use serde_json::json;

#[test]
fn editor_monitor_and_setlist_pages_drive_the_session() {
    let dir = test_dir("web_pages");
    let project = live_fixture(&dir);
    let s = Scythe::server(&dir, Some(&project));
    let Some(mut b) = Browser::start(&dir, "editor_monitor_and_setlist_pages_drive_the_session") else { return };
    s.ok(json!({"cmd": "mix.create", "musician": "Drummer", "own": ["Drums"]}));
    s.ok(json!({"cmd": "setlist.create", "name": "Gig", "songs": ["Opener", "Ballad"]}));
    let drummer = s.ok(json!({"cmd": "access.create", "role": "musician", "musician": "Drummer"}));
    let stage = s.ok(json!({"cmd": "access.create", "role": "stage", "name": "Stage"}));
    let base = format!("http://{}", s.addr);

    b.navigate(&format!("{base}/?token={ADMIN}"));
    b.wait_for(
        "the editor's track list",
        "document.body.innerText.includes('Keys') && !!document.querySelector('button.btn.small')",
    );
    let tracks = || s.snapshot()["tracks"].as_array().unwrap().len();
    let before = tracks();
    let clicked = b.eval(
        "(() => { const b = [...document.querySelectorAll('button.btn.small')].find(b => b.textContent.trim() === 'Track'); \
         if (!b) return false; b.click(); return true; })()",
    );
    assert_eq!(clicked, true, "no Track button on the editor page");
    s.wait_for("the track the page added", Duration::from_secs(5), json!({"cmd": "track.list"}), |l| {
        l.as_array().unwrap().len() == before + 1
    });
    b.wait_for(
        "the new track shown",
        &format!("document.querySelectorAll('button.flag.mute').length >= {}", before + 1),
    );

    b.navigate(&format!("{base}{}", drummer["path"].as_str().unwrap()));
    b.wait_for(
        "the drummer's mix",
        "document.body.innerText.includes('Drummer') && !!document.querySelector('button[title=\"More me\"]')",
    );
    b.eval("document.querySelector('button[title=\"More me\"]').click()");
    s.wait_for("more me from the page", Duration::from_secs(5), json!({"cmd": "mix.get", "mix": "MON Drummer"}), |m| {
        m["more_me"].as_f64().unwrap() > 0.5
    });

    b.navigate(&format!("{base}{}", stage["path"].as_str().unwrap()));
    b.wait_for(
        "the setlist",
        "document.body.innerText.includes('Opener') && !!document.querySelector('button[aria-label=\"Next song\"]')",
    );
    let before = s.ok(json!({"cmd": "setlist.status"}));
    assert_eq!(before["current"]["name"], "Opener", "{before}");
    b.eval("document.querySelector('button[aria-label=\"Next song\"]').click()");
    s.wait_for("the next song cued from the page", Duration::from_secs(5), json!({"cmd": "setlist.status"}), |st| {
        st["current"]["name"] == "Ballad"
    });
    b.eval("document.querySelector('button[aria-label=\"Play\"]').click()");
    s.wait_for("play from the page", Duration::from_secs(5), json!({"cmd": "transport.state"}), |t| {
        t["playing"] == true
    });
    s.ok(json!({"cmd": "transport.stop"}));
    assert_eq!(b.eval("!document.querySelector('button[title=\"Tuner\"]')"), true, "no tuner without a ScyTune");
    b.eval("[...document.querySelectorAll('button.btn')].find(b => b.textContent.trim() === 'Edit').click()");
    b.wait_for("the setlist editor on the stage page", "!!document.querySelector('.setlists-modal .pool-song')");
    b.eval("document.querySelector('.setlists-modal .pool-song').click()");
    s.wait_for("a song added from the stage page", Duration::from_secs(5), json!({"cmd": "setlist.get"}), |l| {
        l["entries"].as_array().unwrap().len() == 3
    });
    std::thread::sleep(Duration::from_millis(300));
    b.eval("1");
    assert!(b.errors.is_empty(), "the pages logged errors: {:#?}", b.errors);
}

/// A fresh ReaTune (correction off) as REAPER stores it in a project.
const REATUNE: &str = r#"    <FXCHAIN
      SHOW 0
      LASTSEL 0
      DOCKED 0
      BYPASS 0 0 0
      <VST "VST: ReaTune (Cockos)" reatune.vst.so 0 "" 1919251566<5653547265746E72656174756E650000> ""
        bnRlcu5e7f4CAAAAAQAAAAAAAAACAAAAAAAAAAIAAAABAAAAAAAAAAIAAAAAAAAAaAAAAAEAAAAAABAA
        AAAAAAAAAAAeAAAAuAEAAAAAAAD/DwAA+gAAADIAAAAyAAAAAAAAAAAAAAAAAAAAAACAQgAAQEEAAAAAAAAgQgEAAAABAAAAAAALAAEAAAAAAAAAAAAAAAAAAAAAAAAA
        AAAAAAAAAAA=
        AFByb2dyYW0gMQAQAAAA
      >
      WAK 0 0
    >
"#;

/// Plays the tone (220 Hz, A3) on Drums, which the opener holds, and waits for the open tuner
/// to show it.
fn tuner_shows_a3(s: &Scythe, b: &mut Browser) {
    s.ok(json!({"cmd": "transport.seek", "position": 0.0}));
    s.ok(json!({"cmd": "transport.play"}));
    b.wait_for(
        "A3 on the tuner",
        "document.querySelector('.tuner-name')?.textContent === 'A' \
         && document.querySelector('.tuner-octave')?.textContent === '3'",
    );
    s.ok(json!({"cmd": "transport.stop"}));
}

#[test]
fn the_tuner_shows_the_note_on_the_stage_and_monitor_pages() {
    let dir = test_dir("web_tuner");
    let project = live_fixture(&dir);
    let text = std::fs::read_to_string(&project).unwrap();
    // A tuner on every track; in the opener only Drums plays the tone.
    let text = text.replace("    NCHAN 2\n", &format!("    NCHAN 2\n{REATUNE}"));
    std::fs::write(&project, text).unwrap();
    let s = Scythe::server(&dir, Some(&project));
    let Some(mut b) = Browser::start(&dir, "the_tuner_shows_the_note_on_the_stage_and_monitor_pages") else { return };
    s.ok(json!({"cmd": "mix.create", "musician": "Bassist", "own": ["Bass"]}));
    let tuners = s.ok(json!({"cmd": "tuner.read"}));
    let names: Vec<&str> =
        tuners["tuners"].as_array().unwrap().iter().map(|t| t["track_name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Drums", "Bass", "Keys"], "{tuners}");
    let bassist = s.ok(json!({"cmd": "access.create", "role": "musician", "musician": "Bassist"}));
    let stage = s.ok(json!({"cmd": "access.create", "role": "stage", "name": "Stage"}));
    let base = format!("http://{}", s.addr);

    b.navigate(&format!("{base}{}", stage["path"].as_str().unwrap()));
    b.wait_for("the tuner button on the stage page", "!!document.querySelector('button[title=\"Tuner\"]')");
    b.eval("document.querySelector('button[title=\"Tuner\"]').click()");
    b.wait_for("a choice of three tuners", "document.querySelectorAll('.tuner-choice').length === 3");
    b.eval("[...document.querySelectorAll('.tuner-choice')].find(c => c.textContent === 'Drums').click()");
    tuner_shows_a3(&s, &mut b);

    b.navigate(&format!("{base}{}", bassist["path"].as_str().unwrap()));
    b.wait_for("the tuner button on the monitor page", "!!document.querySelector('button[title=\"Tuner\"]')");
    b.eval("document.querySelector('button[title=\"Tuner\"]').click()");
    b.wait_for("the remembered tuner", "document.querySelector('.tuner-choice.on')?.textContent === 'Drums'");
    tuner_shows_a3(&s, &mut b);
    assert!(b.errors.is_empty(), "the pages logged errors: {:#?}", b.errors);
}

/// Phones in portrait, and tablets 768 and 1024 px wide either way up.
const VIEWPORTS: [(u32, u32); 6] = [(360, 780), (390, 844), (768, 1024), (1024, 768), (1024, 1366), (1366, 1024)];

/// How far the page and the element `header` reach past the viewport's width, in CSS px.
const OVERFLOW: &str = "(() => { const h = document.querySelector(HEADER); const w = innerWidth; \
    const right = Math.max(...[...h.querySelectorAll('*')].map(e => e.getBoundingClientRect().right)); \
    return Math.max(0, document.documentElement.scrollWidth - w, h.scrollWidth - h.clientWidth, Math.ceil(right) - w); })()";

fn overflow(b: &mut Browser, header: &str) -> f64 {
    b.eval(&OVERFLOW.replace("HEADER", &format!("'{header}'"))).as_f64().unwrap()
}

#[test]
fn the_stage_and_monitor_headers_fit_a_phone() {
    let dir = test_dir("web_phone");
    let bands = dir.join("bands");
    let mut opened = None;
    for band in ["The Saturday Night Band", "Wedding Covers"] {
        std::fs::create_dir_all(bands.join(band)).unwrap();
        let project = live_fixture(&bands.join(band));
        let text =
            std::fs::read_to_string(&project).unwrap().replacen("    NCHAN 2\n", &format!("    NCHAN 2\n{REATUNE}"), 1);
        std::fs::write(&project, text).unwrap();
        opened.get_or_insert(project);
    }
    let s = Scythe::server_with(&dir, opened.as_deref(), &["--live", bands.to_str().unwrap()]);
    let Some(mut b) = Browser::start(&dir, "the_stage_and_monitor_headers_fit_a_phone") else { return };
    s.ok(json!({"cmd": "mix.create", "musician": "Keyboard player", "own": ["Keys"]}));
    s.ok(json!({"cmd": "setlist.create", "name": "Saturday main set", "songs": ["Opener", "Ballad"]}));
    s.ok(json!({"cmd": "setlist.create", "name": "Encores", "songs": ["Ballad"]}));
    let keys = s.ok(json!({"cmd": "access.create", "role": "musician", "musician": "Keyboard player"}));
    let stage = s.ok(json!({"cmd": "access.create", "role": "stage", "name": "Stage"}));
    let base = format!("http://{}", s.addr);
    let mut wide = Vec::new();

    for (width, height) in VIEWPORTS {
        b.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": width, "height": height, "deviceScaleFactor": 2, "mobile": width < 1366}),
        );
        // On a phone the band switch is in the stage menu.
        let phone = width <= 560;
        let band = if phone { "button[aria-label=\"More\"]" } else { ".setlist-head .live-switch" };
        let stage_ready = format!(
            "!!document.querySelector('{band}') && !!document.querySelector('button[title=\"Tuner\"]') \
             && !!document.querySelector('select.setlist-switch')"
        );
        let monitor_ready = "!!document.querySelector('button[title=\"Tuner\"]')".to_owned();
        for (page, path, header, ready) in [
            ("setlist", stage["path"].as_str().unwrap(), ".setlist-head", stage_ready),
            ("monitor", keys["path"].as_str().unwrap(), ".monitor-head", monitor_ready),
        ] {
            b.navigate(&format!("{base}{path}"));
            b.wait_for(&format!("the {page} page's header at {width} px"), &ready);
            std::thread::sleep(Duration::from_millis(300));
            let mut check = |b: &mut Browser, what: &str, selector: &str| {
                let over = overflow(b, selector);
                if over > 0.0 {
                    wide.push(format!("{what} reaches {over} px past a {width} px wide screen"));
                }
            };
            check(&mut b, page, header);
            if page == "setlist" && phone {
                b.eval("document.querySelector('button[aria-label=\"More\"]').click()");
                b.wait_for("the band switch in the stage menu", "!!document.querySelector('.stage-menu .live-switch')");
                check(&mut b, "setlist-menu", ".stage-menu");
            }
        }
    }
    assert!(wide.is_empty(), "{wide:#?}");
    assert!(b.errors.is_empty(), "the pages logged errors: {:#?}", b.errors);
}
