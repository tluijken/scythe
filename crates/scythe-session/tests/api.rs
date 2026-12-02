use std::env::consts::{DLL_PREFIX, DLL_SUFFIX};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scythe_core::render_settings::ResampleMode;
use scythe_core::{Item, Take};
use scythe_engine::{Engine, MediaPool};
use scythe_session::Session;
use scythe_session::api::{self, ErrorKind, Event, execute_json};
use scythe_session::control;
use serde_json::{Value, json};

fn session() -> Session {
    let pool = Arc::new(MediaPool::with_resample(ResampleMode::PLAYBACK));
    let mut s = Session::new(Engine::start_offline(pool, 48_000));
    // The process-wide catalog keeps its scan cache in the user's cache folder.
    let config = scythe_engine::plugin_scan::ScanConfig {
        cache_dir: None,
        ..scythe_engine::plugin_scan::ScanConfig::from_env()
    };
    s.engine.set_plugin_catalog(scythe_engine::plugin_scan::Catalog::new(config));
    s
}

fn ok(session: &mut Session, command: Value) -> Value {
    execute_json(session, command.clone()).unwrap_or_else(|e| panic!("{command} failed: {e}"))
}

fn add_track(session: &mut Session, name: &str) -> u64 {
    ok(session, json!({"cmd": "track.add", "name": name}))["id"].as_u64().unwrap()
}

#[test]
fn tracks_are_added_changed_and_undone() {
    let mut s = session();
    let drums = add_track(&mut s, "Drums");
    let bass = add_track(&mut s, "Bass");
    let first = ok(&mut s, json!({"cmd": "track.add", "name": "Click", "index": 0}));
    assert_eq!(first["index"], 0);

    let renamed = ok(&mut s, json!({"cmd": "track.rename", "track": drums, "name": "Kit"}));
    assert_eq!(renamed["name"], "Kit");
    let v = ok(&mut s, json!({"cmd": "track.volume", "track": "Kit", "db": -6.0}));
    assert!((v["volume_db"].as_f64().unwrap() + 6.0).abs() < 1e-9);
    ok(&mut s, json!({"cmd": "track.pan", "track": bass, "pan": -0.5}));
    ok(&mut s, json!({"cmd": "track.mute", "track": bass}));
    ok(&mut s, json!({"cmd": "track.solo", "track": bass, "solo": true}));
    ok(&mut s, json!({"cmd": "track.arm", "track": bass, "armed": true}));
    ok(&mut s, json!({"cmd": "track.input", "track": bass, "input": 1025}));
    let c = ok(&mut s, json!({"cmd": "track.color", "track": bass, "color": "#ff8000"}));
    assert_eq!(c["color"], "#ff8000");
    ok(&mut s, json!({"cmd": "track.folder", "track": "Click", "depth": 1}));
    let moved = ok(&mut s, json!({"cmd": "track.move", "track": bass, "index": 0}));
    assert_eq!(moved["index"], 0);

    let bass_info = ok(&mut s, json!({"cmd": "track.get", "track": bass}));
    assert_eq!(bass_info["muted"], true);
    assert_eq!(bass_info["solo"], true);
    assert_eq!(bass_info["armed"], true);
    assert_eq!(bass_info["input"], 1025);
    assert_eq!(bass_info["pan"], -0.5);

    let master = ok(&mut s, json!({"cmd": "track.volume", "track": "master", "volume": 0.5}));
    assert_eq!(master["volume"], 0.5);
    assert_eq!(s.project.master.volume, 0.5);

    let undone = ok(&mut s, json!({"cmd": "project.undo"}));
    assert_eq!(undone["label"], "Track volume");
    assert_eq!(s.project.master.volume, 1.0);
    ok(&mut s, json!({"cmd": "project.redo"}));
    assert_eq!(s.project.master.volume, 0.5);

    ok(&mut s, json!({"cmd": "track.delete", "track": drums}));
    assert_eq!(ok(&mut s, json!({"cmd": "track.list"})).as_array().unwrap().len(), 2);
}

#[test]
fn a_remote_fader_is_one_undo_step() {
    let mut s = session();
    let t = add_track(&mut s, "Vox");
    for db in [-10.0, -8.0, -6.0, -4.0] {
        ok(&mut s, json!({"cmd": "track.volume", "track": t, "db": db}));
    }
    ok(&mut s, json!({"cmd": "project.undo"}));
    assert_eq!(s.project.tracks[0].volume, 1.0);
    assert_eq!(s.history.undo_label(), Some("Add track"));
}

#[test]
fn errors_say_what_is_wrong() {
    let mut s = session();
    let err = execute_json(&mut s, json!({"cmd": "track.volume", "track": 99, "db": 0})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    let err = execute_json(&mut s, json!({"cmd": "nonsense.do"})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    let err = execute_json(&mut s, json!({"cmd": "track.add", "name": 5})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    let err = execute_json(&mut s, json!({"no": "cmd"})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    let t = add_track(&mut s, "A");
    let err = execute_json(&mut s, json!({"cmd": "track.pan", "track": t, "pan": 3})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    let err = execute_json(&mut s, json!({"cmd": "transport.record"})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Failed);
    let err = execute_json(&mut s, json!({"cmd": "project.redo"})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Failed);
}

#[test]
fn sends_route_between_tracks() {
    let mut s = session();
    let vox = add_track(&mut s, "Vox");
    let mon = add_track(&mut s, "IEM Singer");
    let send = ok(&mut s, json!({"cmd": "send.add", "track": vox, "dest": mon}));
    assert_eq!(send["dest"], mon);
    assert_eq!(send["index"], 0);
    let v = ok(&mut s, json!({"cmd": "send.volume", "track": vox, "send": 0, "db": -3.0}));
    assert!((v["volume_db"].as_f64().unwrap() + 3.0).abs() < 1e-9);
    ok(&mut s, json!({"cmd": "send.pan", "track": vox, "send": 0, "pan": 0.25}));
    let m = ok(&mut s, json!({"cmd": "send.mute", "track": vox, "send": 0}));
    assert_eq!(m["muted"], true);
    assert_eq!(
        execute_json(&mut s, json!({"cmd": "send.add", "track": vox, "dest": vox})).unwrap_err().kind,
        ErrorKind::Invalid
    );
    let missing =
        execute_json(&mut s, json!({"cmd": "send.volume", "track": vox, "send": 4, "volume": 1})).unwrap_err();
    assert_eq!(missing.kind, ErrorKind::NotFound);
    let left = ok(&mut s, json!({"cmd": "send.remove", "track": vox, "send": 0}));
    assert_eq!(left.as_array().unwrap().len(), 0);
}

#[test]
fn effects_are_added_bypassed_and_removed() {
    let mut s = session();
    let t = add_track(&mut s, "Guitar");
    let chain = ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor"}));
    assert_eq!(chain.as_array().unwrap().len(), 1);
    let chain = ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "Equalizer", "index": 0}));
    assert_eq!(chain[0]["name"], "ScyEQ");
    assert_eq!(chain[0]["running"], true);
    let chain = ok(&mut s, json!({"cmd": "fx.bypass", "track": t, "index": 1, "bypassed": true}));
    assert_eq!(chain[1]["enabled"], false);
    let chain = ok(&mut s, json!({"cmd": "fx.remove", "track": t, "index": 0}));
    assert_eq!(chain.as_array().unwrap().len(), 1);
    ok(&mut s, json!({"cmd": "fx.add", "track": "master", "plugin": "builtin:delay"}));
    assert_eq!(s.project.master.fx.len(), 1);
    let unknown = execute_json(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:nothing-like-it"}));
    assert_eq!(unknown.unwrap_err().kind, ErrorKind::NotFound);
}

/// Every stock emulation is in the catalog and runs once added, by catalog id or by its
/// Scythe or REAPER name, holding the state REAPER writes for a fresh instance; a saved
/// project keeps it as REAPER's plugin.
#[test]
fn every_stock_emulation_can_be_added() {
    use scythe_engine::builtin::{Builtin, stock_state};
    let mut s = session();
    let t = add_track(&mut s, "All");
    let catalog = ok(&mut s, json!({"cmd": "fx.catalog", "query": "built in"}));
    let ids: Vec<&str> = catalog["plugins"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    for (id, own) in [
        ("builtin:pitch-shifter", "ScyPitch"),
        ("builtin:tuner", "ScyTune"),
        ("builtin:drum-synth", "ScySynDr"),
        ("builtin:sampler", "ScySampler"),
        ("builtin:voice-multiplier", "ScyVoice"),
        ("builtin:vocoder", "ScyVocode"),
        ("builtin:surround-panner", "ScySurroundPan"),
        ("builtin:classic-surround-panner", "ScySurround"),
        ("builtin:network-audio-stream", "ScyStream"),
        ("builtin:ninjam-client", "ScyNINJAM"),
        ("builtin:shoutcast-stream", "ScyCast"),
    ] {
        assert!(ids.contains(&id), "{id} is not in the catalog");
        let chain = ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": id}));
        let last = chain.as_array().unwrap().last().unwrap().clone();
        assert_eq!((last["name"].as_str(), &last["running"]), (Some(own), &json!(true)), "{id}: {last}");
        let by_name = ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": own}));
        assert_eq!(by_name.as_array().unwrap().last().unwrap()["name"], own);
    }
    let instruments: Vec<&str> = catalog["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["instrument"] == true)
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(instruments, ["Synth", "Drum synth", "Sampler", "Voice multiplier"]);
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "ReaTune"}));

    let fx = &s.project.tracks[0].fx;
    let tuner = fx.iter().find(|f| f.name == "VST: ReaTune (Cockos)").unwrap();
    assert_eq!(stock_state(tuner), Some(Builtin::Tuner.default_state()));
    let rpp = scythe_core::rpp::project_to_rpp(&s.project);
    for title in ["VSTi: ReaSynDr (Cockos) (4 out)", "VST: ReaNINJAM (Cockos)", "VST: ReaStream (Cockos) (8ch)"] {
        assert!(rpp.contains(&format!("<VST \"{title}\"")), "{title} is not saved as REAPER's plugin");
    }
    let reloaded = scythe_core::rpp::project_from_rpp(&rpp).unwrap();
    assert_eq!(&reloaded.tracks[0].fx, fx);
}

/// A sampler loads its sample by a path relative to the project folder and stores it
/// absolute, as REAPER does, in an undo step of its own.
#[test]
fn a_sampler_loads_its_sample() {
    use scythe_engine::builtin::{Builtin, stock_state};
    use scythe_engine::sampler::Rs5kSettings;
    let dir = std::env::temp_dir().join(format!("scythe-sample-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("samples")).unwrap();
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(dir.join("samples/kick.wav"), spec).unwrap();
    for i in 0..4800 {
        w.write_sample(((i % 100) * 100) as i16).unwrap();
    }
    w.finalize().unwrap();
    let mut s = session();
    let t = add_track(&mut s, "Drums");
    ok(&mut s, json!({"cmd": "project.save", "path": dir.join("kit.RPP")}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:sampler"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:delay"}));
    let file = |s: &Session| Rs5kSettings::parse(&stock_state(&s.project.tracks[0].fx[0]).unwrap()).unwrap().file;
    assert_eq!(file(&s), "");

    let loaded = ok(&mut s, json!({"cmd": "fx.sample", "track": t, "index": 0, "file": "samples/kick.wav"}));
    let want = dir.join("samples/kick.wav").to_string_lossy().into_owned();
    assert_eq!(loaded["file"], want.as_str());
    assert_eq!(file(&s), want);
    assert_eq!(s.history.undo_label(), Some("Load sample"));
    let chain = ok(&mut s, json!({"cmd": "fx.list", "track": t}));
    assert_eq!(chain[0]["running"], true);
    let state = stock_state(&s.project.tracks[0].fx[0]).unwrap();
    assert_eq!(state, [want.as_bytes(), &Builtin::Sampler.default_state()[..]].concat());

    s.undo();
    assert_eq!(file(&s), "");
    let missing = execute_json(&mut s, json!({"cmd": "fx.sample", "track": t, "index": 0, "file": "gone.wav"}));
    assert_eq!(missing.unwrap_err().kind, ErrorKind::Invalid);
    let delay = execute_json(&mut s, json!({"cmd": "fx.sample", "track": t, "index": 1, "file": want}));
    assert_eq!(delay.unwrap_err().kind, ErrorKind::Invalid);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn chains_take_wet_parallel_and_containers() {
    let mut s = session();
    let t = add_track(&mut s, "Bass");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "container"}));
    let chain = ok(&mut s, json!({"cmd": "fx.container.move_in", "track": t, "index": 0, "container": 1}));
    assert_eq!(chain.as_array().unwrap().len(), 1);
    assert_eq!(chain[0]["container"]["effects"][0]["name"], "ScyComp");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "Equalizer", "inside": [0]}));
    let chain = ok(&mut s, json!({"cmd": "fx.parallel", "track": t, "index": 1, "mode": "parallel", "inside": [0]}));
    assert_eq!(chain[0]["container"]["effects"][1]["parallel"], "parallel");
    let chain = ok(&mut s, json!({"cmd": "fx.wet", "track": t, "index": 0, "wet": 0.25, "inside": [0]}));
    assert_eq!(chain[0]["container"]["effects"][0]["wet"], 0.25);
    let chain = ok(&mut s, json!({"cmd": "fx.container.config", "track": t, "index": 0, "channels": 4}));
    assert_eq!(chain[0]["container"]["channels"], 4);
    ok(&mut s, json!({"cmd": "fx.container.pins", "track": t, "index": 0, "pins": [[2], [1]]}));
    assert_eq!(s.project.tracks[0].fx[0].listed_pins(false), Some(vec![2, 1]));
    let chain = ok(&mut s, json!({"cmd": "fx.offline", "track": t, "index": 1, "inside": [0]}));
    assert_eq!(chain[0]["container"]["effects"][1]["offline"], true);
    let first = execute_json(&mut s, json!({"cmd": "fx.parallel", "track": t, "index": 0, "mode": "parallel"}));
    assert_eq!(first.unwrap_err().kind, ErrorKind::Invalid);
    let chain = ok(&mut s, json!({"cmd": "fx.container.move_out", "track": t, "index": 0, "child": 0}));
    assert_eq!(chain.as_array().unwrap().len(), 2);

    let input = ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor", "chain": "input"}));
    assert_eq!(input.as_array().unwrap().len(), 1);
    assert_eq!(s.project.tracks[0].input_fx().len(), 1);
    let params = ok(&mut s, json!({"cmd": "fx.params", "track": t, "index": 0, "chain": "input"}));
    assert!(!params.as_array().unwrap().is_empty(), "input FX run on a track that is not armed, as in REAPER");
    let item = Item::new(0.0, 1.0, Take::from_file("/nonexistent/take.wav".into()));
    let id = item.id.0;
    s.edit("Add item", |p| p.tracks[0].items.push(item));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor", "chain": "take", "item": id}));
    assert_eq!(s.project.tracks[0].items[0].takes[0].fx().len(), 1);
    ok(&mut s, json!({"cmd": "fx.take_channels", "item": id, "channels": 4}));
    assert_eq!(s.project.tracks[0].items[0].takes[0].fx_channels(), Some(4));
    let monitor =
        ok(&mut s, json!({"cmd": "fx.add", "track": "master", "plugin": "builtin:compressor", "chain": "monitor"}));
    assert_eq!(monitor.as_array().unwrap().len(), 1);
    assert_eq!(s.monitor_fx().len(), 1);
    assert!(s.project.master.fx.is_empty());
}

#[test]
fn fx_param_changes_undo() {
    let mut s = session();
    let t = add_track(&mut s, "Bass");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor"}));
    let params = ok(&mut s, json!({"cmd": "fx.params", "track": t, "index": 0}));
    let p = &params[0];
    let (id, before) = (p["id"].as_u64().unwrap(), p["value"].as_f64().unwrap());
    let (min, max) = (p["min"].as_f64().unwrap(), p["max"].as_f64().unwrap());
    let target = if (before - max).abs() > 1e-9 { max } else { min };
    let set = ok(&mut s, json!({"cmd": "fx.param", "track": t, "index": 0, "param": id, "value": target}));
    assert!((set["value"].as_f64().unwrap() - target).abs() < 1e-9, "{set}");
    ok(&mut s, json!({"cmd": "project.undo"}));
    let params = ok(&mut s, json!({"cmd": "fx.params", "track": t, "index": 0}));
    let after = params.as_array().unwrap().iter().find(|p| p["id"].as_u64() == Some(id)).unwrap();
    assert!((after["value"].as_f64().unwrap() - before).abs() < 1e-9, "{after}");
}

#[test]
fn items_move_split_and_go() {
    let mut s = session();
    let a = add_track(&mut s, "A");
    let b = add_track(&mut s, "B");
    let item = Item::new(1.0, 4.0, Take::from_file("/nonexistent/take.wav".into()));
    let id = item.id.0;
    s.edit("Add item", |p| p.tracks[0].items.push(item));

    let listed = ok(&mut s, json!({"cmd": "item.list", "track": a}));
    assert_eq!(listed[0]["id"], id);
    let moved = ok(&mut s, json!({"cmd": "item.move", "item": id, "position": 2.0, "track": b}));
    assert_eq!(moved["track"], b);
    assert_eq!(moved["position"], 2.0);
    let halves = ok(&mut s, json!({"cmd": "item.split", "item": id, "at": 3.0}));
    assert_eq!(halves[0]["length"], 1.0);
    assert_eq!(halves[1]["position"], 3.0);
    let outside = execute_json(&mut s, json!({"cmd": "item.split", "item": id, "at": 30.0})).unwrap_err();
    assert_eq!(outside.kind, ErrorKind::Invalid);
    let v = ok(&mut s, json!({"cmd": "item.volume", "item": id, "volume": 0.5}));
    assert_eq!(v["volume"], 0.5);
    ok(&mut s, json!({"cmd": "item.delete", "item": id}));
    assert_eq!(ok(&mut s, json!({"cmd": "item.list"})).as_array().unwrap().len(), 1);
}

#[test]
fn markers_and_regions() {
    let mut s = session();
    let intro = ok(&mut s, json!({"cmd": "marker.add", "position": 0.0, "name": "Intro"}));
    let song = ok(&mut s, json!({"cmd": "marker.add", "position": 10.0, "end": 200.0, "name": "Song 1"}));
    assert_eq!(song["region"], true);
    let edited =
        ok(&mut s, json!({"cmd": "marker.edit", "marker": song["number"], "name": "Opener", "color": "#00ff00"}));
    assert_eq!(edited["name"], "Opener");
    assert_eq!(edited["end"], 200.0);
    let at = ok(&mut s, json!({"cmd": "marker.goto", "marker": song["number"], "region": true}));
    assert_eq!(at["cursor"], 10.0);
    assert_eq!(s.project.cursor, 10.0);
    let bad = execute_json(&mut s, json!({"cmd": "marker.edit", "marker": intro["number"], "end": 5.0}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::Invalid);
    ok(&mut s, json!({"cmd": "marker.delete", "marker": intro["number"]}));
    let list = ok(&mut s, json!({"cmd": "marker.list"}));
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[test]
fn transport_seeks_loops_and_plays() {
    let mut s = session();
    let state = ok(&mut s, json!({"cmd": "transport.seek", "position": 12.5}));
    assert_eq!(state["cursor"], 12.5);
    let state = ok(&mut s, json!({"cmd": "transport.loop", "enabled": true, "start": 4.0, "end": 8.0}));
    assert_eq!(state["loop_enabled"], true);
    assert_eq!(state["loop_range"], json!([4.0, 8.0]));
    let state = ok(&mut s, json!({"cmd": "transport.play"}));
    assert_eq!(state["playing"], true);
    let state = ok(&mut s, json!({"cmd": "transport.stop"}));
    assert_eq!(state["playing"], false);
    let state = ok(&mut s, json!({"cmd": "transport.metronome", "enabled": true}));
    assert_eq!(state["metronome"], true);
}

#[test]
fn projects_save_and_open() {
    let dir = std::env::temp_dir().join(format!("scythe-api-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("set.RPP");
    let mut s = session();
    add_track(&mut s, "Keys");
    assert_eq!(execute_json(&mut s, json!({"cmd": "project.save"})).unwrap_err().kind, ErrorKind::Invalid);
    let saved = ok(&mut s, json!({"cmd": "project.save", "path": path}));
    assert_eq!(saved["dirty"], false);

    let fresh = ok(&mut s, json!({"cmd": "project.new"}));
    assert_eq!(fresh["tracks"].as_array().unwrap().len(), 0);
    let opened = ok(&mut s, json!({"cmd": "project.open", "path": path}));
    assert_eq!(opened["tracks"][0]["name"], "Keys");
    let snap = ok(&mut s, json!({"cmd": "snapshot"}));
    assert_eq!(snap["name"], "set");
    assert!(snap["revision"].as_u64().unwrap() > 0);
    let missing = execute_json(&mut s, json!({"cmd": "project.open", "path": dir.join("gone.RPP")}));
    assert_eq!(missing.unwrap_err().kind, ErrorKind::Failed);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_pump_answers_other_threads_and_publishes_events() {
    let mut s = session();
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let seen = events.clone();
    let (handle, mut pump) =
        control::channel(Arc::new(|| {}), Arc::new(move |e: &Event| seen.lock().unwrap().push(e.clone())));
    let (tx, rx) = std::sync::mpsc::channel();
    let client = std::thread::spawn(move || {
        let command = serde_json::from_value(json!({"cmd": "track.add", "name": "Remote"})).unwrap();
        assert!(handle.send(command, move |answer| tx.send(answer).unwrap()));
    });
    client.join().unwrap();
    pump.wait(&mut s, Duration::from_millis(100));
    let answer = rx.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
    assert_eq!(answer["name"], "Remote");
    let events = events.lock().unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::ProjectChanged { revision } if *revision == s.revision())));
    assert!(events.iter().any(|e| matches!(e, Event::Transport(t) if !t.playing)));
    assert!(events.iter().any(|e| matches!(e, Event::Meters(m) if m.tracks.len() == 1)));
}

#[test]
fn monitor_mixes_through_the_api() {
    let mut s = session();
    let ids: Vec<u64> = ["Kick", "Bass", "Vocal", "Click"].iter().map(|n| add_track(&mut s, n)).collect();
    let mix = ok(&mut s, json!({"cmd": "mix.create", "musician": "Drummer", "own": [ids[0]], "output": 2}));
    let id = mix["id"].as_u64().unwrap();
    assert_eq!(mix["name"], "MON Drummer");
    assert_eq!(mix["output"]["label"], "Out 3/4");
    assert_eq!(mix["limiter"], true);
    assert_eq!(mix["sources"].as_array().unwrap().len(), 4);
    assert!(mix["sources"].as_array().unwrap().iter().all(|x| x["mode"] == "post_fx"));
    assert_eq!(mix["sources"][0]["own"], true);

    let m = ok(&mut s, json!({"cmd": "mix.level", "mix": id, "source": "Click", "db": -6.0}));
    assert!((m["sources"][3]["volume_db"].as_f64().unwrap() + 6.0).abs() < 1e-9);
    ok(&mut s, json!({"cmd": "mix.pan", "mix": "MON Drummer", "source": ids[1], "pan": -0.5}));
    ok(&mut s, json!({"cmd": "mix.mute", "mix": id, "source": "Vocal"}));
    let m = ok(&mut s, json!({"cmd": "mix.more_me", "mix": id, "db": 6.0}));
    assert_eq!(m["more_me"], 6.0);
    assert!((m["sources"][0]["volume_db"].as_f64().unwrap() - 3.0).abs() < 1e-9);
    assert!((m["sources"][1]["volume_db"].as_f64().unwrap() + 3.0).abs() < 1e-9);
    assert_eq!(m["sources"][1]["pan"], -0.5);
    assert_eq!(m["sources"][2]["muted"], true);
    let m = ok(&mut s, json!({"cmd": "mix.own", "mix": id, "source": "Bass", "own": true}));
    assert!((m["sources"][1]["volume_db"].as_f64().unwrap() - 3.0).abs() < 1e-9);
    let m = ok(&mut s, json!({"cmd": "mix.output", "mix": id, "output": 5, "mono": true}));
    assert_eq!(m["output"]["label"], "Out 6 (mono)");
    let m = ok(&mut s, json!({"cmd": "mix.limiter", "mix": id}));
    assert_eq!(m["limiter"], false);
    let m = ok(&mut s, json!({"cmd": "mix.volume", "mix": id, "db": -3.0}));
    assert!((m["volume_db"].as_f64().unwrap() + 3.0).abs() < 1e-9);
    let m = ok(&mut s, json!({"cmd": "mix.remove_source", "mix": id, "source": "Click"}));
    assert_eq!(m["sources"].as_array().unwrap().len(), 3);
    ok(&mut s, json!({"cmd": "mix.add_source", "mix": id, "source": "Click"}));
    let again = execute_json(&mut s, json!({"cmd": "mix.add_source", "mix": id, "source": "Click"}));
    assert_eq!(again.unwrap_err().kind, ErrorKind::Invalid);

    let copy = ok(&mut s, json!({"cmd": "mix.copy", "mix": id, "musician": "Singer"}));
    let copy_id = copy["id"].as_u64().unwrap();
    assert_eq!(copy["output"]["label"], "Out 3 (mono)", "the copy takes the next free output");
    ok(&mut s, json!({"cmd": "mix.rename", "mix": copy_id, "musician": "Lead singer"}));
    let mixes = ok(&mut s, json!({"cmd": "mix.list"}));
    assert_eq!(mixes.as_array().unwrap().len(), 2);
    assert_eq!(mixes[1]["musician"], "Lead singer");
    assert_eq!(ok(&mut s, json!({"cmd": "snapshot"}))["mixes"].as_array().unwrap().len(), 2);
    let not_a_mix = execute_json(&mut s, json!({"cmd": "mix.get", "mix": "Kick"}));
    assert_eq!(not_a_mix.unwrap_err().kind, ErrorKind::Invalid);

    // A remote "more me" drag is one undo step.
    for db in [7.0, 8.0, 9.0] {
        ok(&mut s, json!({"cmd": "mix.more_me", "mix": copy_id, "db": db}));
    }
    ok(&mut s, json!({"cmd": "project.undo"}));
    assert_eq!(ok(&mut s, json!({"cmd": "mix.get", "mix": copy_id}))["more_me"], 6.0);

    let left = ok(&mut s, json!({"cmd": "mix.delete", "mix": id}));
    assert_eq!(left.as_array().unwrap().len(), 1);
    assert!(s.project.tracks.iter().all(|t| t.sends.iter().all(|x| x.dest.0 != id)));

    let bus = ok(
        &mut s,
        json!({"cmd": "mix.cue_bus", "sources": ["Bass", "Vocal"], "mode": "pre_fx", "volumes_from_tracks": true, "output": 8}),
    );
    assert_eq!(bus["name"], "Cue Buss");
    assert_eq!(bus["main_send"], false);
    assert_eq!(bus["hw_outs"][0]["label"], "Out 9/10");
    let receives = s.project.monitor_sources(scythe_core::TrackId(bus["id"].as_u64().unwrap()));
    assert_eq!(receives.len(), 2);
    assert!(receives.iter().all(|r| r.mode == scythe_core::SendMode::PreFx));
}

#[test]
fn hardware_outputs_and_send_modes_through_the_api() {
    let mut s = session();
    let a = add_track(&mut s, "Click");
    let b = add_track(&mut s, "Bus");
    let hw = ok(&mut s, json!({"cmd": "send.hw_add", "track": a, "output": 6, "mono": true}));
    assert_eq!(hw["label"], "Out 7 (mono)");
    let set = json!({"cmd": "send.hw_set", "track": "Click", "hw": 0, "mode": "post_fx", "db": -6.0, "pan": 0.25});
    let hw = ok(&mut s, set);
    assert_eq!((hw["mode"].as_str(), hw["pan"].as_f64()), (Some("post_fx"), Some(0.25)));
    assert!((hw["volume_db"].as_f64().unwrap() + 6.0).abs() < 1e-9);
    let hw = ok(&mut s, json!({"cmd": "send.hw_set", "track": a, "hw": 0, "mono": false, "muted": true}));
    assert_eq!((hw["label"].as_str(), hw["muted"].as_bool()), (Some("Out 7/8"), Some(true)));
    let next = ok(&mut s, json!({"cmd": "send.hw_add", "track": b}));
    assert_eq!(next["output"], 2, "the next pair after the master's 1/2");
    let t = ok(&mut s, json!({"cmd": "track.main_send", "track": a, "on": false}));
    assert_eq!(t["main_send"], false);
    assert_eq!(t["hw_outs"].as_array().unwrap().len(), 1);

    let master = ok(&mut s, json!({"cmd": "send.hw_list", "track": "master"}));
    assert_eq!(master[0]["label"], "Out 1/2");
    ok(&mut s, json!({"cmd": "send.hw_add", "track": "master", "output": 10}));
    ok(&mut s, json!({"cmd": "send.hw_remove", "track": "master", "hw": 0}));
    assert_eq!(s.project.master.hw_outs[0].first_output(), 10);
    let missing = execute_json(&mut s, json!({"cmd": "send.hw_remove", "track": a, "hw": 3}));
    assert_eq!(missing.unwrap_err().kind, ErrorKind::NotFound);

    ok(&mut s, json!({"cmd": "send.add", "track": a, "dest": b}));
    let send = ok(&mut s, json!({"cmd": "send.mode", "track": a, "send": 0, "mode": "pre_fx", "phase": true}));
    assert_eq!(send["mode"], "pre_fx");
    assert_eq!((send["phase"].as_bool(), send["mono"].as_bool()), (Some(true), Some(false)));
    assert_eq!(s.project.tracks[0].sends[0].mode, scythe_core::SendMode::PreFx);
}

#[test]
fn meters_carry_the_monitor_mixes() {
    let mut s = session();
    add_track(&mut s, "Kick");
    ok(&mut s, json!({"cmd": "mix.create", "musician": "Drummer"}));
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let seen = events.clone();
    let (_handle, mut pump) =
        control::channel(Arc::new(|| {}), Arc::new(move |e: &Event| seen.lock().unwrap().push(e.clone())));
    pump.wait(&mut s, Duration::from_millis(100));
    let events = events.lock().unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::Meters(m) if m.tracks.len() == 2 && m.mixes.len() == 1)));
}

/// Three short songs on one timeline, each ending at a `!1016` stop marker, with a cue inside
/// the second.
fn live_set(s: &mut Session) {
    for (position, name) in [
        (0.0, "Opener"),
        (0.15, "!1016"),
        (0.3, "Ballad"),
        (0.35, "solo"),
        (0.45, "!1016"),
        (0.6, "Closer"),
        (0.75, "!1016"),
    ] {
        ok(s, json!({"cmd": "marker.add", "position": position, "name": name}));
    }
}

/// Lets the null engine play until `ready`, then lets the session follow up on marker actions.
/// A fixed sleep is not enough: a slow runner can wake the test a whole short song late.
fn play_until(s: &mut Session, what: &str, ready: impl Fn(&Session) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ready(s) {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        s.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    s.poll();
}

#[test]
fn setlists_are_built_from_marker_songs() {
    let mut s = session();
    live_set(&mut s);
    let songs = ok(&mut s, json!({"cmd": "setlist.songs"}));
    let names: Vec<&str> = songs.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Opener", "Ballad", "Closer"]);
    assert_eq!(songs[1]["ends_at"], "stop_marker");
    assert_eq!(songs[1]["sections"][0]["name"], "solo");
    assert!((songs[1]["duration"].as_f64().unwrap() - 0.15).abs() < 1e-9);

    let gig = ok(&mut s, json!({"cmd": "setlist.create", "name": "Gig", "songs": ["closer", 0]}));
    assert_eq!(gig["entries"][0]["name"], "Closer");
    assert_eq!(gig["entries"][1]["song"], 0);
    let copy = ok(&mut s, json!({"cmd": "setlist.duplicate", "setlist": "Gig"}));
    assert_eq!(copy["name"], "Gig copy");
    let renamed = ok(&mut s, json!({"cmd": "setlist.rename", "setlist": 1, "name": "Gig"}));
    assert_eq!(renamed["name"], "Gig 2");
    ok(&mut s, json!({"cmd": "setlist.set", "setlist": 1, "songs": [0, 1, 2]}));
    let moved = ok(&mut s, json!({"cmd": "setlist.move", "setlist": 1, "from": 2, "to": 0}));
    let order: Vec<&str> = moved["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(order, ["Closer", "Opener", "Ballad"]);
    let text = ok(&mut s, json!({"cmd": "setlist.export", "setlist": 1}));
    assert_eq!(text["text"], "Gig 2\n1. Closer\n2. Opener\n3. Ballad\n");

    let imported = ok(&mut s, json!({"cmd": "setlist.import", "text": "Encore\n- Ballad\n- Missing song\n"}));
    assert_eq!(imported["name"], "Encore");
    assert_eq!(imported["entries"][1]["song"], Value::Null);
    let list = ok(&mut s, json!({"cmd": "setlist.list"}));
    assert_eq!(list["setlists"].as_array().unwrap().len(), 3);
    assert_eq!(list["current"], 2);
    ok(&mut s, json!({"cmd": "setlist.delete", "setlist": "Encore"}));
    assert_eq!(ok(&mut s, json!({"cmd": "setlist.list"}))["setlists"].as_array().unwrap().len(), 2);
    ok(&mut s, json!({"cmd": "project.undo"}));
    assert_eq!(ok(&mut s, json!({"cmd": "setlist.list"}))["setlists"].as_array().unwrap().len(), 3);

    let bad = execute_json(&mut s, json!({"cmd": "setlist.create", "songs": ["Nope"]}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::NotFound);
    let bad = execute_json(&mut s, json!({"cmd": "setlist.move", "setlist": 0, "from": 0, "to": 9}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::Invalid);
}

#[test]
fn a_setlist_plays_to_the_stop_marker_and_cues_the_next_song() {
    let mut s = session();
    live_set(&mut s);
    ok(&mut s, json!({"cmd": "setlist.create", "name": "Gig", "songs": ["Ballad", "Closer"]}));
    let st = ok(&mut s, json!({"cmd": "setlist.auto_advance", "enabled": true}));
    assert_eq!(st["current"]["name"], "Ballad");
    assert_eq!(st["next"]["name"], "Closer");

    let st = ok(&mut s, json!({"cmd": "setlist.play"}));
    assert_eq!(st["playing"], true);
    play_until(&mut s, "the song to get under way", |s| s.position() > 0.3);
    let st = ok(&mut s, json!({"cmd": "setlist.status"}));
    assert!(st["elapsed"].as_f64().unwrap() > 0.0 && st["remaining"].as_f64().unwrap() < 0.15);
    play_until(&mut s, "the song's stop marker", |s| !s.is_playing());
    let st = ok(&mut s, json!({"cmd": "setlist.status"}));
    assert_eq!(st["playing"], false, "stopped at the song's stop marker");
    assert_eq!(st["current"]["name"], "Closer", "auto-advance cued the next song");
    assert_eq!(s.project.cursor, 0.6);

    let st = ok(&mut s, json!({"cmd": "setlist.previous"}));
    assert_eq!(st["current"]["name"], "Ballad");
    assert_eq!(s.project.cursor, 0.3);
    ok(&mut s, json!({"cmd": "setlist.cue", "entry": 1}));
    assert_eq!(s.project.cursor, 0.6);

    ok(&mut s, json!({"cmd": "setlist.auto_advance", "enabled": false}));
    let st = ok(&mut s, json!({"cmd": "setlist.marker_actions", "enabled": false}));
    assert_eq!(st["marker_actions"], false);
    ok(&mut s, json!({"cmd": "setlist.play", "entry": 0}));
    play_until(&mut s, "the stop marker to pass", |s| s.position() > 0.5);
    assert!(s.is_playing(), "without marker actions playback runs past the stop marker");
    let st = ok(&mut s, json!({"cmd": "setlist.stop"}));
    assert_eq!(st["playing"], false);
    assert_eq!(st["current"]["name"], "Ballad");
    ok(&mut s, json!({"cmd": "setlist.marker_actions", "enabled": true}));
    ok(&mut s, json!({"cmd": "setlist.play"}));
    play_until(&mut s, "the stop marker", |s| !s.is_playing());
    assert_eq!(s.project.cursor, 0.3, "Stop returns to the edit cursor, the song's start");

    let missing = execute_json(&mut s, json!({"cmd": "setlist.play", "entry": 5}));
    assert_eq!(missing.unwrap_err().kind, ErrorKind::NotFound);
}

#[test]
fn setlist_changes_are_published() {
    let mut s = session();
    live_set(&mut s);
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let seen = events.clone();
    let (_handle, mut pump) =
        control::channel(Arc::new(|| {}), Arc::new(move |e: &Event| seen.lock().unwrap().push(e.clone())));
    pump.pump(&mut s);
    ok(&mut s, json!({"cmd": "setlist.create", "name": "Gig", "songs": [0, 1]}));
    pump.pump(&mut s);
    pump.pump(&mut s);
    ok(&mut s, json!({"cmd": "setlist.next"}));
    pump.pump(&mut s);
    let events = events.lock().unwrap();
    let statuses: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Setlist(st) => Some(st.current.as_ref().map(|c| c.name.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(statuses, [None, Some("Opener".into()), Some("Ballad".into())]);
}

#[test]
fn tempo_changes_and_bars_follow() {
    let mut s = session();
    let snap = ok(&mut s, json!({"cmd": "snapshot"}));
    assert_eq!(snap["bpm"], 120.0);
    assert_eq!(snap["transport"]["bar_beat"], "1.1.00");
    let bars = snap["bars"].as_array().unwrap();
    assert_eq!(bars[0], 0.0);
    assert!((bars[1].as_f64().unwrap() - 2.0).abs() < 1e-9);

    let answer = ok(&mut s, json!({"cmd": "project.tempo", "bpm": 60.0}));
    assert_eq!(answer["bpm"], 60.0);
    let snap = ok(&mut s, json!({"cmd": "snapshot"}));
    assert!((snap["bars"][1].as_f64().unwrap() - 4.0).abs() < 1e-9);
    ok(&mut s, json!({"cmd": "transport.seek", "position": 5.0}));
    assert_eq!(ok(&mut s, json!({"cmd": "transport.state"}))["bar_beat"], "2.2.00");

    let err = execute_json(&mut s, json!({"cmd": "project.tempo", "bpm": 1000.0})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    assert_eq!(ok(&mut s, json!({"cmd": "project.undo"}))["label"], "Change tempo");
    assert_eq!(s.project.tempo.bpm_at(0.0), 120.0);
}

#[test]
fn tempo_markers_are_listed_added_edited_and_deleted() {
    let mut s = session();
    let map = ok(&mut s, json!({"cmd": "tempo.list"}));
    assert_eq!((map["bpm"].as_f64(), map["markers"].as_array().map(Vec::len)), (Some(120.0), Some(0)));

    let map = ok(&mut s, json!({"cmd": "tempo.add", "time": 4.0, "bpm": 90.0}));
    let markers = map["markers"].as_array().unwrap();
    assert_eq!(markers.len(), 2, "a marker at the start keeps the base tempo: {map}");
    assert_eq!((markers[0]["time"].as_f64(), markers[0]["bpm"].as_f64()), (Some(0.0), Some(120.0)));
    assert_eq!((markers[1]["bpm"].as_f64(), markers[1]["bar_beat"].as_str()), (Some(90.0), Some("3.1.00")));

    // A time signature starts a bar: 5 s at 90 bpm lands mid-bar and moves to the next line.
    let map = ok(&mut s, json!({"cmd": "tempo.add", "time": 5.0, "time_signature": [7, 8]}));
    let seven = &map["markers"][2];
    assert_eq!(seven["time_signature"], json!([7, 8]));
    assert_eq!(seven["bar_beat"].as_str().map(|b| b.ends_with(".1.00")), Some(true));
    assert!(seven["time"].as_f64().unwrap() > 5.0);
    assert_eq!(seven["bpm"].as_f64(), Some(90.0));

    let undo_before = s.history.undo_label().map(str::to_owned);
    for bpm in [100.0, 110.0, 128.0] {
        ok(&mut s, json!({"cmd": "tempo.edit", "index": 1, "bpm": bpm, "time": 4.0}));
    }
    assert_eq!(s.project.tempo.points[1].bpm, 128.0);
    assert_eq!(ok(&mut s, json!({"cmd": "project.undo"}))["label"], "Edit tempo marker");
    assert_eq!(s.project.tempo.points[1].bpm, 90.0, "a dragged marker is one undo step");
    assert_eq!(s.history.undo_label().map(str::to_owned), undo_before);

    let map = ok(&mut s, json!({"cmd": "tempo.edit", "index": 2, "time_signature": null}));
    assert_eq!(map["markers"][2]["time_signature"], Value::Null);
    let map = ok(&mut s, json!({"cmd": "tempo.edit", "index": 0, "bpm": 140.0, "time_signature": [3, 4]}));
    assert_eq!((map["bpm"].as_f64(), map["time_signature"].clone()), (Some(140.0), json!([3, 4])));
    // The later markers keep their beat: 8 quarter notes at 140 bpm.
    let second = map["markers"][1]["time"].as_f64().unwrap();
    assert!((second - 8.0 * 60.0 / 140.0).abs() < 1e-9, "{map}");
    assert_eq!(ok(&mut s, json!({"cmd": "snapshot"}))["tempo"].as_array().map(Vec::len), Some(3));

    let map = ok(&mut s, json!({"cmd": "tempo.delete", "index": 2}));
    assert_eq!(map["markers"].as_array().map(Vec::len), Some(2));
    for bad in [
        json!({"cmd": "tempo.delete", "index": 9}),
        json!({"cmd": "tempo.edit", "index": 1, "bpm": 5.0}),
        json!({"cmd": "tempo.add", "time": 1.0, "time_signature": [4, 3]}),
        json!({"cmd": "tempo.add", "time": second}),
    ] {
        assert!(execute_json(&mut s, bad.clone()).is_err(), "{bad}");
    }
}

/// A 16-bit mono WAV of `samples`.
fn write_wav(path: &std::path::Path, rate: u32, samples: &[f32]) {
    let data: Vec<u8> = samples.iter().flat_map(|s| ((s * 32767.0) as i16).to_le_bytes()).collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    std::fs::write(path, out).unwrap();
}

#[test]
fn item_peaks_follow_the_audio() {
    let dir = std::env::temp_dir().join(format!("scythe-peaks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("half.wav");
    // One second of silence, then one second at half scale.
    let samples: Vec<f32> = (0..96_000).map(|i| if i < 48_000 { 0.0 } else { 0.5 }).collect();
    write_wav(&wav, 48_000, &samples);
    let mut s = session();
    s.import_files(vec![wav], None, 0.0);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while s.project.tracks.first().is_none_or(|t| t.items.is_empty()) && std::time::Instant::now() < deadline {
        s.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    let item = s.project.tracks[0].items[0].id.0;
    let mut peaks = ok(&mut s, json!({"cmd": "item.peaks", "item": item, "width": 8}));
    assert_eq!(peaks["state"], "loading", "the waveform is computed off the session's thread");
    while peaks["state"] == "loading" && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
        peaks = ok(&mut s, json!({"cmd": "item.peaks", "item": item, "width": 8}));
    }
    assert_eq!(peaks["state"], "ready");
    let max: Vec<f64> = peaks["max"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert_eq!(max.len(), 8);
    assert!(max[..3].iter().all(|m| *m < 0.01), "{max:?}");
    assert!(max[4..].iter().all(|m| (m - 0.5).abs() < 0.01), "{max:?}");
    let part = ok(&mut s, json!({"cmd": "item.peaks", "item": item, "from": 1.0, "to": 1.5, "width": 2}));
    assert_eq!((part["from"].as_f64(), part["to"].as_f64()), (Some(1.0), Some(1.5)));
    assert!(part["max"].as_array().unwrap().iter().all(|v| (v.as_f64().unwrap() - 0.5).abs() < 0.01));

    ok(&mut s, json!({"cmd": "item.volume", "item": item, "volume": 0.5}));
    let quieter = ok(&mut s, json!({"cmd": "item.peaks", "item": item, "width": 4}));
    assert!((quieter["max"][3].as_f64().unwrap() - 0.25).abs() < 0.01);
    for bad in [
        json!({"cmd": "item.peaks", "item": item, "width": 0}),
        json!({"cmd": "item.peaks", "item": 999_999, "width": 8}),
    ] {
        assert!(execute_json(&mut s, bad.clone()).is_err(), "{bad}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

mod scopes {
    use scythe_session::access::{self, Scope};

    use super::*;

    fn band() -> Session {
        let mut s = session();
        add_track(&mut s, "Kick");
        add_track(&mut s, "Vox");
        ok(&mut s, json!({"cmd": "mix.create", "musician": "Drummer", "own": ["Kick"]}));
        ok(&mut s, json!({"cmd": "mix.create", "musician": "Singer", "own": ["Vox"]}));
        live_set(&mut s);
        ok(&mut s, json!({"cmd": "setlist.create", "name": "Gig", "songs": [0, 1, 2]}));
        s
    }

    fn run(s: &mut Session, scope: &Scope, command: Value) -> Result<Value, scythe_session::api::ApiError> {
        access::run(s, scope, serde_json::from_value(command).unwrap())
    }

    fn forbidden(s: &mut Session, scope: &Scope, command: Value) {
        let err = run(s, scope, command.clone()).expect_err(&command.to_string());
        assert_eq!(err.kind, ErrorKind::Forbidden, "{command}: {err}");
    }

    #[test]
    fn a_musician_reaches_only_their_own_mix() {
        let mut s = band();
        let drummer = Scope::Musician { musician: "drummer".into() };
        let mixes = run(&mut s, &drummer, json!({"cmd": "mix.list"})).unwrap();
        assert_eq!(mixes.as_array().map(Vec::len), Some(1));
        assert_eq!(mixes[0]["musician"], "Drummer");
        let own = mixes[0]["id"].as_u64().unwrap();
        let singer = s.project.monitor_mixes().into_iter().find(|m| m.musician == "Singer").unwrap().track.0;

        for allowed in [
            json!({"cmd": "mix.get", "mix": own}),
            json!({"cmd": "mix.level", "mix": own, "source": "Vox", "db": -3.0}),
            json!({"cmd": "mix.pan", "mix": "MON Drummer", "source": "Vox", "pan": 0.5}),
            json!({"cmd": "mix.mute", "mix": own, "source": "Vox", "muted": true}),
            json!({"cmd": "mix.more_me", "mix": own, "db": 6.0}),
            json!({"cmd": "mix.volume", "mix": own, "db": -2.0}),
            json!({"cmd": "mix.click", "mix": own, "db": -6.0}),
            json!({"cmd": "transport.state"}),
            json!({"cmd": "setlist.status"}),
        ] {
            run(&mut s, &drummer, allowed.clone()).unwrap_or_else(|e| panic!("{allowed}: {e}"));
        }
        let snap = run(&mut s, &drummer, json!({"cmd": "snapshot"})).unwrap();
        assert!(snap.get("tracks").is_none() && snap.get("path").is_none(), "{snap}");
        assert_eq!(snap["access"], json!({"role": "musician", "musician": "drummer"}));

        for refused in [
            json!({"cmd": "mix.level", "mix": singer, "source": "Vox", "db": 6.0}),
            json!({"cmd": "mix.get", "mix": "MON Singer"}),
            json!({"cmd": "mix.output", "mix": own, "output": 4}),
            json!({"cmd": "mix.limiter", "mix": own, "on": false}),
            json!({"cmd": "mix.add_source", "mix": own, "source": "Kick"}),
            json!({"cmd": "mix.delete", "mix": own}),
            json!({"cmd": "mix.create", "musician": "Me"}),
            json!({"cmd": "track.volume", "track": "Vox", "db": -6.0}),
            json!({"cmd": "transport.play"}),
            json!({"cmd": "setlist.next"}),
            json!({"cmd": "project.save", "path": "/tmp/x.RPP"}),
            json!({"cmd": "project.open", "path": "/etc/passwd"}),
            json!({"cmd": "item.list"}),
            json!({"cmd": "mix.click", "mix": singer, "db": 0.0}),
            json!({"cmd": "transport.health"}),
            json!({"cmd": "transport.count_in", "playback": true}),
            json!({"cmd": "tempo.list"}),
        ] {
            forbidden(&mut s, &drummer, refused);
        }
        let singer_mix = s.project.monitor_mix(scythe_core::TrackId(singer)).unwrap();
        assert_eq!(singer_mix.more_me, 0.0);

        let nobody = Scope::Musician { musician: "Keys".into() };
        assert_eq!(run(&mut s, &nobody, json!({"cmd": "mix.list"})).unwrap(), json!([]));
        let err = run(&mut s, &nobody, json!({"cmd": "mix.get", "mix": own})).unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }

    #[test]
    fn the_stage_plays_and_edits_the_setlists_and_nothing_else() {
        let mut s = band();
        for allowed in [
            json!({"cmd": "setlist.list"}),
            json!({"cmd": "setlist.songs"}),
            json!({"cmd": "setlist.get"}),
            json!({"cmd": "setlist.status"}),
            json!({"cmd": "setlist.export"}),
            json!({"cmd": "setlist.select", "setlist": 0}),
            json!({"cmd": "setlist.cue", "entry": 1}),
            json!({"cmd": "setlist.next"}),
            json!({"cmd": "setlist.previous"}),
            json!({"cmd": "setlist.auto_advance", "enabled": true}),
            json!({"cmd": "setlist.count_in", "enabled": true}),
            json!({"cmd": "transport.health"}),
            json!({"cmd": "transport.performance"}),
            json!({"cmd": "setlist.play"}),
            json!({"cmd": "setlist.stop"}),
            json!({"cmd": "transport.play"}),
            json!({"cmd": "transport.stop"}),
            json!({"cmd": "transport.state"}),
            json!({"cmd": "setlist.create", "name": "New"}),
            json!({"cmd": "setlist.rename", "name": "Renamed"}),
            json!({"cmd": "setlist.duplicate"}),
            json!({"cmd": "setlist.set", "songs": [0, 1]}),
            json!({"cmd": "setlist.move", "from": 0, "to": 1}),
            json!({"cmd": "setlist.import", "text": "Set\nOpener"}),
            json!({"cmd": "setlist.delete"}),
        ] {
            run(&mut s, &Scope::Stage, allowed.clone()).unwrap_or_else(|e| panic!("{allowed}: {e}"));
        }
        for refused in [
            json!({"cmd": "setlist.marker_actions", "enabled": false}),
            json!({"cmd": "transport.record"}),
            json!({"cmd": "transport.seek", "position": 3.0}),
            json!({"cmd": "mix.list"}),
            json!({"cmd": "track.add"}),
            json!({"cmd": "marker.add"}),
            json!({"cmd": "project.undo"}),
            json!({"cmd": "project.new"}),
            json!({"cmd": "project.save", "path": "/tmp/stage.RPP"}),
            json!({"cmd": "project.open", "path": "/tmp/stage.RPP"}),
            json!({"cmd": "item.peaks", "item": 1, "width": 10}),
            json!({"cmd": "transport.count_in", "playback": true}),
            json!({"cmd": "transport.metronome", "enabled": true}),
            json!({"cmd": "transport.metronome_output", "output": 2}),
            json!({"cmd": "mix.click", "mix": "MON Drummer", "db": 0.0}),
            json!({"cmd": "nam.preview", "track": 0, "index": 0, "model": "/m/a.nam"}),
            json!({"cmd": "nam.keep"}),
            json!({"cmd": "nam.revert"}),
            json!({"cmd": "rig.preview", "track": 0, "ir": "/irs/a.wav"}),
            json!({"cmd": "rig.keep"}),
            json!({"cmd": "rig.revert"}),
        ] {
            forbidden(&mut s, &Scope::Stage, refused);
        }
        assert!(!s.project.ext_state_section("SCYTHE_SETLISTS").is_empty());
        let snap = run(&mut s, &Scope::Stage, json!({"cmd": "snapshot"})).unwrap();
        assert_eq!(snap["access"]["role"], "stage");
        assert!(snap.get("tracks").is_none());
    }

    #[test]
    fn the_stage_saves_its_setlists_to_the_projects_own_file() {
        let dir = std::env::temp_dir().join(format!("scythe-stage-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("set.RPP");
        let mut s = band();
        ok(&mut s, json!({"cmd": "project.save", "path": path}));
        run(&mut s, &Scope::Stage, json!({"cmd": "setlist.create", "name": "Encore", "songs": [2]})).unwrap();
        run(&mut s, &Scope::Stage, json!({"cmd": "project.save"})).unwrap();
        ok(&mut s, json!({"cmd": "project.open", "path": path}));
        let names: Vec<Value> = ok(&mut s, json!({"cmd": "setlist.list"}))["setlists"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["name"].clone())
            .collect();
        assert_eq!(names, [json!("Gig"), json!("Encore")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn events_are_narrowed_to_the_scope() {
        let mut s = band();
        let events: Arc<Mutex<Vec<Event>>> = Arc::default();
        let seen = events.clone();
        let (_handle, mut pump) =
            control::channel(Arc::new(|| {}), Arc::new(move |e: &Event| seen.lock().unwrap().push(e.clone())));
        pump.wait(&mut s, Duration::from_millis(100));
        let events = events.lock().unwrap();
        let meters = events.iter().find(|e| matches!(e, Event::Meters(_))).unwrap();
        let Event::Meters(all) = meters else { unreachable!() };
        assert_eq!(all.mixes.len(), 2);

        let drummer = Scope::Musician { musician: "Drummer".into() };
        let Some(Event::Meters(mine)) = drummer.event(meters) else { panic!("a musician hears their meters") };
        assert_eq!(mine.mixes.len(), 1);
        assert_eq!(mine.mixes[0].musician.as_deref(), Some("Drummer"));
        assert!(mine.tracks.is_empty());
        assert!(drummer.event(&Event::ProjectChanged { revision: 3 }).is_some());
        assert!(drummer.event(&Event::Notice { message: "Saved /home/band/set.RPP".into() }).is_none());
        let transport = events.iter().find(|e| matches!(e, Event::Transport(_))).unwrap();
        assert!(drummer.event(transport).is_none());

        assert!(Scope::Stage.event(meters).is_none());
        assert!(Scope::Stage.event(transport).is_some());
        let setlist = events.iter().find(|e| matches!(e, Event::Setlist(_))).unwrap();
        assert!(Scope::Stage.event(setlist).is_some());
        assert!(drummer.event(setlist).is_none());
        let health = events.iter().find(|e| matches!(e, Event::Health(_))).unwrap();
        assert!(Scope::Stage.event(health).is_some(), "the stage sees when the audio is in trouble");
        assert!(drummer.event(health).is_none());
        assert!(Scope::Admin.event(&Event::Notice { message: "x".into() }).is_some());
    }

    #[test]
    fn the_pump_checks_the_scope_of_each_command() {
        let mut s = band();
        let (handle, mut pump) = control::channel(Arc::new(|| {}), Arc::new(|_: &Event| {}));
        let (tx, rx) = std::sync::mpsc::channel();
        let command = |v: Value| serde_json::from_value(v).unwrap();
        let out = tx.clone();
        handle.send_as(Scope::Stage, command(json!({"cmd": "track.add"})), move |a| out.send(a).unwrap());
        handle.send(command(json!({"cmd": "track.add", "name": "Admin"})), move |a| tx.send(a).unwrap());
        pump.pump(&mut s);
        assert_eq!(rx.recv().unwrap().unwrap_err().kind, ErrorKind::Forbidden);
        assert_eq!(rx.recv().unwrap().unwrap()["name"], "Admin");
    }
}

#[test]
fn tempo_markers_survive_saving() {
    let dir = std::env::temp_dir().join(format!("scythe-tempo-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tempo.RPP");
    let mut s = session();
    ok(&mut s, json!({"cmd": "tempo.add", "time": 4.0, "bpm": 90.0}));
    ok(&mut s, json!({"cmd": "tempo.add", "time": 9.0, "time_signature": [7, 8]}));
    let before = ok(&mut s, json!({"cmd": "tempo.list"}));
    ok(&mut s, json!({"cmd": "project.save", "path": path}));
    ok(&mut s, json!({"cmd": "project.open", "path": path}));
    assert_eq!(ok(&mut s, json!({"cmd": "tempo.list"})), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn count_in_and_metronome_settings() {
    let mut s = session();
    let st = ok(&mut s, json!({"cmd": "transport.count_in", "playback": true, "measures": 1}));
    assert_eq!(st["count_in"]["playback"], true);
    assert_eq!(st["count_in"]["record"], false);
    assert_eq!(st["count_in"]["measures"], 1.0);
    assert_eq!(s.project.metronome.flags, 6 | 8, "REAPER's count-in before playback bit");
    let bad = execute_json(&mut s, json!({"cmd": "transport.count_in", "measures": 0}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::Invalid);

    let st = ok(&mut s, json!({"cmd": "transport.metronome", "db": -6.0}));
    assert_eq!(st["metronome"], false, "the level alone leaves it off");
    assert!((st["metronome_volume"].as_f64().unwrap() - 0.501).abs() < 1e-3);
    let st = ok(&mut s, json!({"cmd": "transport.metronome_output", "output": 4, "mono": true}));
    assert_eq!(st["metronome_outputs"], json!([{"output": 4, "mono": true}]));
    assert_eq!(s.project.metronome.outputs, [1028]);
    let st = ok(&mut s, json!({"cmd": "transport.metronome_output", "output": null}));
    assert_eq!(st["metronome_outputs"], json!([]));

    // As in REAPER, a disabled metronome does not count in.
    ok(&mut s, json!({"cmd": "transport.seek", "position": 3.0}));
    let st = ok(&mut s, json!({"cmd": "transport.play"}));
    assert_eq!((st["playing"].clone(), st["count_in"]["position"].clone()), (json!(true), Value::Null));
    ok(&mut s, json!({"cmd": "transport.stop"}));

    // At 120 bpm one 4/4 bar is two seconds, padded to whole blocks of the null device; the
    // playhead waits at the cursor meanwhile.
    ok(&mut s, json!({"cmd": "transport.metronome", "enabled": true}));
    let st = ok(&mut s, json!({"cmd": "transport.play"}));
    assert_eq!(st["playing"], true);
    let position = st["count_in"]["position"].as_f64().unwrap();
    assert!((-2.02..=-1.5).contains(&position), "{position}");
    assert_eq!(st["count_in"]["beats"], 4);
    assert_eq!(st["position"], 3.0);
    std::thread::sleep(Duration::from_millis(150));
    let st = ok(&mut s, json!({"cmd": "transport.state"}));
    assert!(st["count_in"]["position"].as_f64().unwrap() > position);
    assert_eq!(st["position"], 3.0);
    let st = ok(&mut s, json!({"cmd": "transport.stop"}));
    assert_eq!(st["count_in"]["position"], Value::Null);
    assert!(s.dirty, "the settings are saved with the project");
}

#[test]
fn preroll_and_count_in_preferences() {
    let mut s = session();
    let dir = std::env::temp_dir().join(format!("scythe-prefs-{}", std::process::id()));
    let file = dir.join("preferences.ini");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&file, "[REAPER]\nother=1\n").unwrap();
    s.load_preferences(file.clone());
    let st = ok(&mut s, json!({"cmd": "transport.state"}));
    assert_eq!(st["preroll"], json!({"playback": false, "record": false, "measures": 2.0, "measure_start": true}));
    assert_eq!(st["metronome_default_output"], Value::Null);

    let st = ok(&mut s, json!({"cmd": "transport.preroll", "playback": true, "measures": 1}));
    assert_eq!(st["preroll"], json!({"playback": true, "record": false, "measures": 1.0, "measure_start": true}));
    let st = ok(&mut s, json!({"cmd": "transport.count_in", "measure_start": true}));
    assert_eq!(st["count_in"]["measure_start"], true);
    let st = ok(&mut s, json!({"cmd": "transport.metronome_output", "output": 2, "default": true}));
    assert_eq!(st["metronome_default_output"], json!({"output": 2, "mono": false}));
    assert_eq!(st["metronome_outputs"], json!([]), "the project's own stays empty");
    assert!(!s.dirty, "preferences are not part of the project");
    let saved = std::fs::read_to_string(&file).unwrap();
    assert_eq!(saved, "[REAPER]\nother=1\npreroll=9\nprerollmeas=1.00000000000000\nmetronome_defout=2\n");
    let bad = execute_json(&mut s, json!({"cmd": "transport.preroll", "measures": 17}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::Invalid);

    // Bar 3 beat 3 at 120 bpm pre-rolls from the bar line a bar back: bar 2, 2.0 s.
    ok(&mut s, json!({"cmd": "transport.seek", "position": 5.0}));
    let st = ok(&mut s, json!({"cmd": "transport.play"}));
    assert_eq!(st["playing"], true);
    assert!((2.0..2.2).contains(&st["position"].as_f64().unwrap()), "{}", st["position"]);
    ok(&mut s, json!({"cmd": "transport.stop"}));
    assert_eq!(ok(&mut s, json!({"cmd": "transport.state"}))["position"], 5.0, "stop returns to the cursor");

    // From the project start the pre-roll waits a bar before the playhead moves.
    ok(&mut s, json!({"cmd": "transport.seek", "position": 0.0}));
    let st = ok(&mut s, json!({"cmd": "transport.play"}));
    let lead = st["count_in"]["position"].as_f64().unwrap();
    assert!((-2.0..=-1.8).contains(&lead), "{lead}");
    assert_eq!(st["position"], 0.0);
    ok(&mut s, json!({"cmd": "transport.stop"}));

    // A recording's pre-roll lasts whole blocks of the device, so the recording starts on a
    // block's first frame: from 5 s, 144000 frames, it becomes 282 of the null device's 512.
    ok(&mut s, json!({"cmd": "transport.preroll", "record": true}));
    let until = s.start_playback(5.0, true, false);
    assert!((until - 144_384.0 / 48_000.0).abs() < 1e-9, "{until}");
    assert!((s.engine.transport().position_seconds() - (5.0 - until)).abs() < 1e-6);
    s.stop();
    assert!((s.start_playback(5.0, false, false) - 3.0).abs() < 1e-9, "playback is not padded");
    s.stop();

    let mut reloaded = session();
    reloaded.load_preferences(file);
    assert_eq!(reloaded.prefs, s.prefs);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn setlist_songs_count_in() {
    let mut s = session();
    live_set(&mut s);
    ok(&mut s, json!({"cmd": "setlist.create", "name": "Gig", "songs": ["Ballad"]}));
    let list = ok(&mut s, json!({"cmd": "setlist.count_in", "enabled": true}));
    assert_eq!(list["count_in"], true);
    assert_eq!(ok(&mut s, json!({"cmd": "setlist.status"}))["count_in"], true);
    let st = ok(&mut s, json!({"cmd": "setlist.play"}));
    assert_eq!(st["playing"], true);
    let state = ok(&mut s, json!({"cmd": "transport.state"}));
    assert!(state["count_in"]["position"].as_f64().unwrap() < 0.0, "the drummer does not count");
    assert_eq!(state["position"], 0.3);
    ok(&mut s, json!({"cmd": "setlist.stop"}));
    let list = ok(&mut s, json!({"cmd": "setlist.count_in"}));
    assert_eq!(list["count_in"], false);
    ok(&mut s, json!({"cmd": "setlist.play"}));
    assert_eq!(ok(&mut s, json!({"cmd": "transport.state"}))["count_in"]["position"], Value::Null);
}

#[test]
fn a_monitor_mix_takes_the_click_at_its_own_level() {
    let mut s = session();
    add_track(&mut s, "Kick");
    let mix = ok(&mut s, json!({"cmd": "mix.create", "musician": "Drummer"}));
    assert_eq!(mix["click"], Value::Null);
    let mix = ok(&mut s, json!({"cmd": "mix.click", "mix": "MON Drummer", "db": -6.0}));
    assert!((mix["click"].as_f64().unwrap() - 0.501).abs() < 1e-3);
    let mix = ok(&mut s, json!({"cmd": "mix.click", "mix": "MON Drummer", "volume": 0}));
    assert_eq!(mix["click"], Value::Null);
    ok(&mut s, json!({"cmd": "project.undo"}));
    assert!(ok(&mut s, json!({"cmd": "mix.get", "mix": "MON Drummer"}))["click"].is_number());
}

#[test]
fn health_reports_the_device() {
    let mut s = session();
    let h = ok(&mut s, json!({"cmd": "transport.health"}));
    assert_eq!(h["status"], "silent");
    assert_eq!(h["sample_rate"], 48_000);
    assert_eq!(h["block_size"], 512);
    assert!((h["buffer_ms"].as_f64().unwrap() - 10.67).abs() < 0.01);
    assert_eq!(h["xruns"], 0);

    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let seen = events.clone();
    let (_handle, mut pump) =
        control::channel(Arc::new(|| {}), Arc::new(move |e: &Event| seen.lock().unwrap().push(e.clone())));
    pump.pump(&mut s);
    let events = events.lock().unwrap();
    assert!(events.iter().any(|e| matches!(e, Event::Health(h) if h.status == "silent" && h.cpu >= 0.0)));
}

#[test]
fn groups_carry_edits_to_followers() {
    let mut s = session();
    let lead = add_track(&mut s, "Drums");
    let kick = add_track(&mut s, "Kick");
    let snare = add_track(&mut s, "Snare");
    ok(&mut s, json!({"cmd": "group.name", "group": 1, "name": "Kit"}));
    ok(
        &mut s,
        json!({"cmd": "group.set", "track": lead, "group": 1, "params": ["volume_lead", "mute_lead", "pan_lead"]}),
    );
    ok(&mut s, json!({"cmd": "group.set", "track": kick, "group": 1, "params": ["VOLUME_FOLLOW", "MUTE_FOLLOW"]}));
    let groups = ok(
        &mut s,
        json!({"cmd": "group.set", "track": snare, "group": 1, "params": ["volume_follow", "volume_reverse", "pan_follow"]}),
    );
    assert_eq!(groups[0]["name"], "Kit");
    assert_eq!(groups[0]["members"].as_array().map(Vec::len), Some(3));
    ok(&mut s, json!({"cmd": "track.volume", "track": lead, "volume": 0.5}));
    let get = |s: &mut Session, id: u64| ok(s, json!({"cmd": "track.get", "track": id}));
    assert_eq!(get(&mut s, kick)["volume"], 0.5);
    assert_eq!(get(&mut s, snare)["volume"], 2.0);
    ok(&mut s, json!({"cmd": "track.mute", "track": lead, "muted": true}));
    assert_eq!(get(&mut s, kick)["muted"], true);
    assert_eq!(get(&mut s, snare)["muted"], false);
    ok(&mut s, json!({"cmd": "track.pan", "track": lead, "pan": 0.25}));
    assert_eq!(get(&mut s, snare)["pan"], 0.25);
    assert_eq!(get(&mut s, kick)["pan"], 0.0);
    assert_eq!(get(&mut s, kick)["groups"][0]["params"], json!(["VOLUME_FOLLOW", "MUTE_FOLLOW"]));
    ok(&mut s, json!({"cmd": "group.clear", "group": 1}));
    assert_eq!(ok(&mut s, json!({"cmd": "group.list"})), json!([]));
    let err = execute_json(&mut s, json!({"cmd": "group.set", "track": lead, "group": 65, "params": ["pan_lead"]}));
    assert_eq!(err.unwrap_err().kind, ErrorKind::Invalid);
}

#[test]
fn polarity_pan_modes_and_solo_through_the_api() {
    let mut s = session();
    let t = add_track(&mut s, "Keys");
    let info = ok(&mut s, json!({"cmd": "track.phase", "track": t}));
    assert_eq!(info["phase"], true);
    let info = ok(&mut s, json!({"cmd": "track.pan_mode", "track": t, "mode": "stereo"}));
    assert_eq!(info["pan_mode"], "stereo");
    let info = ok(&mut s, json!({"cmd": "track.width", "track": t, "width": 0.3}));
    assert_eq!(info["width"], 0.3);
    let info = ok(&mut s, json!({"cmd": "track.dual_pan", "track": t, "left": -0.5, "right": 0.25}));
    assert_eq!(info["dual_pan"], json!([-0.5, 0.25]));
    let info = ok(&mut s, json!({"cmd": "track.pan_mode", "track": t, "mode": null}));
    assert_eq!(info["pan_mode"], Value::Null);
    let info = ok(&mut s, json!({"cmd": "track.solo", "track": t, "solo": true, "mode": "ignore_routing"}));
    assert_eq!((info["solo"].clone(), info["solo_mode"].clone()), (json!(true), json!("ignore_routing")));
    let info = ok(&mut s, json!({"cmd": "track.solo_defeat", "track": t}));
    assert_eq!(info["solo_defeat"], true);
    let bad = execute_json(&mut s, json!({"cmd": "track.pan_mode", "track": t, "mode": "surround"}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::Invalid);
    let bad = execute_json(&mut s, json!({"cmd": "track.width", "track": t, "width": 2.0}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::Invalid);
}

#[test]
fn control_surfaces_are_kept_as_reaper_ini_lines() {
    let dir = std::env::temp_dir().join(format!("scythe-surface-api-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let prefs = dir.join("preferences.ini");
    std::fs::write(&prefs, "[REAPER]\ncsurf_cnt=1\ncsurf_0=BCF2000 0 1\nother=1\n").unwrap();
    let mut s = session();
    s.load_preferences(prefs.clone());
    let osc =
        json!({"type": "osc", "name": "Tablet", "local_port": 8000, "device_ip": "10.0.0.5", "device_port": 9000});
    let list = ok(&mut s, json!({"cmd": "surface.add", "surface": osc}));
    assert_eq!(list[1]["line"], "OSC \"Tablet\" 3 8000 \"10.0.0.5\" 9000 1024 10 \"\"");
    let mcu = json!({"type": "midi", "kind": "mcu", "input": 2, "output": 3});
    ok(&mut s, json!({"cmd": "surface.add", "surface": mcu}));
    let xt = json!({"type": "line", "line": "MCUEX 8 0 4 5 0"});
    let list = ok(&mut s, json!({"cmd": "surface.set", "index": 0, "surface": xt}));
    assert_eq!(
        list[0]["surface"],
        json!({"type": "midi", "kind": "mcu_extender", "input": 4, "output": 5, "offset": 8, "size": 0, "flags": 0})
    );
    let text = std::fs::read_to_string(&prefs).unwrap();
    assert!(text.contains("other=1"), "{text}");
    for line in [
        "csurf_0=MCUEX 8 0 4 5 0",
        "csurf_1=OSC \"Tablet\" 3 8000 \"10.0.0.5\" 9000 1024 10 \"\"",
        "csurf_2=MCU 0 0 2 3 0",
        "csurf_cnt=3",
    ] {
        assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
    }
    ok(&mut s, json!({"cmd": "surface.remove", "index": 0}));
    assert_eq!(s.prefs.surfaces.len(), 2);
    let err = execute_json(&mut s, json!({"cmd": "surface.remove", "index": 5})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    let actions = ok(&mut s, json!({"cmd": "surface.action_list"}));
    assert!(actions.as_array().unwrap().iter().any(|a| a["id"] == "_SCYTHE_SETLIST_NEXT"));
    ok(&mut s, json!({"cmd": "surface.run_action", "action": "40364"}));
    assert!(s.metronome());
    let err = execute_json(&mut s, json!({"cmd": "surface.run_action", "action": "99999"})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
}

#[test]
fn midi_routing_and_sync_through_the_api() {
    let mut s = session();
    let keys = add_track(&mut s, "Keys");
    let synth = add_track(&mut s, "Synth");
    let t = ok(&mut s, json!({"cmd": "track.midi_input", "track": keys, "device": "keyboard", "channel": 2}));
    assert_eq!(t["input"], 4096 + (62 << 5) + 2);
    let t = ok(&mut s, json!({"cmd": "track.midi_input", "track": keys, "device": 5}));
    assert_eq!(t["input"], 4096 + (5 << 5));
    let bad = execute_json(&mut s, json!({"cmd": "track.midi_input", "track": keys, "device": 63}));
    assert_eq!(bad.unwrap_err().kind, ErrorKind::Invalid);

    ok(&mut s, json!({"cmd": "send.add", "track": keys, "dest": synth}));
    let list = ok(&mut s, json!({"cmd": "send.list", "track": keys}));
    assert!(list[0]["midi"].is_null(), "a new send carries no MIDI");
    let send = ok(
        &mut s,
        json!({"cmd": "send.midi", "track": keys, "send": 0, "enabled": true, "audio": false, "dst_channel": 10, "dst_bus": 2}),
    );
    assert_eq!(send["audio"], false);
    assert_eq!(send["midi"]["dst_channel"], 10);
    assert_eq!(send["midi"]["dst_bus"], 2);
    assert_eq!(send["midi"]["src_channel"], 0);
    let flags = s.project.tracks[0].sends[0].midi_flags;
    assert_eq!(flags, 10 << 5 | 2 << 22);
    assert!(scythe_core::rpp::project_to_rpp(&s.project).contains(&format!("-1:U {flags} ")));

    let sync = ok(&mut s, json!({"cmd": "sync.set", "enabled": true, "source": "mtc", "device": 3, "offset": 3600.0}));
    assert_eq!(
        (sync["enabled"].as_bool(), sync["source"].as_str(), sync["device"].as_u64()),
        (Some(true), Some("mtc"), Some(3))
    );
    assert_eq!(s.project.timecode_sync.input, 4096 + (3 << 5));
    let sync = ok(&mut s, json!({"cmd": "sync.set", "source": "clock", "device": 63}));
    assert_eq!((sync["source"].as_str(), sync["device"].as_u64()), (Some("clock"), None));
    let sync = ok(&mut s, json!({"cmd": "sync.set", "source": "ltc", "channel": 2, "frame_rate": 25.0}));
    assert_eq!((sync["source"].as_str(), sync["channel"].as_u64()), (Some("ltc"), Some(2)));
    assert!(execute_json(&mut s, json!({"cmd": "sync.set", "frame_rate": 31.0})).is_err());
    assert_eq!(ok(&mut s, json!({"cmd": "sync.get"}))["frame_rate"], 25.0);
    ok(&mut s, json!({"cmd": "midi.keyboard", "note": 60, "velocity": 100}));
    assert!(execute_json(&mut s, json!({"cmd": "midi.keyboard", "note": 60, "velocity": 0, "channel": 17})).is_err());
    let devices = ok(&mut s, json!({"cmd": "midi.devices"}));
    assert!(devices["inputs"].is_array() && devices["outputs"].is_array());
    let missing = execute_json(&mut s, json!({"cmd": "midi.device", "kind": "output", "number": 120, "clock": true}));
    assert_eq!(missing.unwrap_err().kind, ErrorKind::NotFound);
}

#[test]
fn midi_device_settings_are_kept_in_the_preferences() {
    let dir = std::env::temp_dir().join(format!("scythe-midi-prefs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("reaper.ini");
    // The name an earlier Scythe gave the device cache on every system: it is read, and saved
    // under the name REAPER gives its own.
    std::fs::write(dir.join("reaper-midihw-linux.ini"), "[mididevcache]\not0=1\non0=Synth Out\nit0=1\nin0=Keys In\n")
        .unwrap();
    let mut s = session();
    s.load_preferences(file.clone());
    assert_eq!(s.midi_devices.output(0).map(|p| p.name.as_str()), Some("Synth Out"));
    ok(
        &mut s,
        json!({"cmd": "midi.device", "kind": "output", "number": 0, "clock": true, "spp": false, "alias": "Modular"}),
    );
    ok(&mut s, json!({"cmd": "midi.device", "kind": "input", "number": 0, "enabled": false}));
    let ini = std::fs::read_to_string(&file).unwrap();
    assert!(
        ini.contains("midiouts_clock=1\n") && ini.contains("midiouts_clock_nospp=1\n") && ini.contains("midiins=-2\n"),
        "{ini}"
    );
    let cache = std::fs::read_to_string(dir.join(scythe_engine::midi_io::DEVICE_CACHE_FILE)).unwrap();
    assert!(cache.contains("oa0=Modular"), "{cache}");
    let mut again = session();
    again.load_preferences(file);
    let devices = ok(&mut again, json!({"cmd": "midi.devices"}));
    assert_eq!(devices["outputs"][0]["alias"], "Modular");
    assert_eq!(
        (devices["outputs"][0]["clock"].as_bool(), devices["outputs"][0]["spp"].as_bool()),
        (Some(true), Some(false))
    );
    assert_eq!(devices["inputs"][0]["enabled"], false);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The positions REAPER 7.73 gives the same items after `SetTempoTimeSigMarker` halves the
/// starting tempo of a map with markers at 0 and 4 s.
#[test]
fn items_and_markers_follow_tempo_edits_by_their_timebase() {
    let mut s = session();
    add_track(&mut s, "A");
    ok(&mut s, json!({"cmd": "tempo.add", "time": 4.0, "bpm": 120.0}));
    ok(&mut s, json!({"cmd": "marker.add", "position": 3.0}));
    let mut ids = Vec::new();
    for timebase in ["project", "time", "beats", "beats_position"] {
        let item = Item::new(2.0, 1.0, Take::from_file("/nonexistent/take.wav".into()));
        ids.push(item.id.0);
        s.edit("Add item", |p| p.tracks[0].items.push(item));
        ok(&mut s, json!({"cmd": "item.timebase", "item": ids.last(), "timebase": timebase}));
    }
    let tb = ok(&mut s, json!({"cmd": "project.timebase"}));
    assert_eq!((tb["timebase"].as_str(), tb["tempo_follows_beats"].as_bool()), (Some("beats"), Some(true)));
    ok(&mut s, json!({"cmd": "tempo.edit", "index": 0, "bpm": 60.0}));
    let at = |s: &Session, id: u64| {
        let it = s.project.find_item(scythe_core::ItemId(id)).unwrap().1;
        (it.position, it.length, it.takes[0].playrate)
    };
    assert_eq!(at(&s, ids[0]), (4.0, 2.0, 0.5));
    assert_eq!(at(&s, ids[1]), (2.0, 1.0, 1.0));
    assert_eq!(at(&s, ids[2]), (4.0, 2.0, 0.5));
    assert_eq!(at(&s, ids[3]), (4.0, 1.0, 1.0));
    assert_eq!(s.project.tempo.points[1].time, 8.0);
    assert_eq!(s.project.markers[0].position, 6.0);

    ok(&mut s, json!({"cmd": "project.undo"}));
    ok(&mut s, json!({"cmd": "project.timebase", "timebase": "time", "tempo_follows_beats": false}));
    ok(&mut s, json!({"cmd": "tempo.edit", "index": 0, "bpm": 60.0}));
    assert_eq!(at(&s, ids[0]), (2.0, 1.0, 1.0));
    assert_eq!(s.project.tempo.points[1].time, 4.0);
    assert_eq!(s.project.markers[0].position, 3.0);
}

#[test]
fn stretch_markers_channel_modes_and_play_rate() {
    let mut s = session();
    add_track(&mut s, "A");
    let item = Item::new(0.0, 2.0, Take::from_file("/nonexistent/take.wav".into()));
    let id = item.id.0;
    s.edit("Add item", |p| p.tracks[0].items.push(item));

    ok(&mut s, json!({"cmd": "item.stretch_markers.add", "item": id, "position": 0.5}));
    let list = ok(&mut s, json!({"cmd": "item.stretch_markers.add", "item": id, "position": 1.5, "source": 1.3}));
    assert_eq!(list.as_array().map(Vec::len), Some(2));
    assert_eq!((list[0]["position"].as_f64(), list[0]["source"].as_f64()), (Some(0.5), Some(0.5)));
    let list = ok(&mut s, json!({"cmd": "item.stretch_markers.move", "item": id, "index": 0, "source": 0.8}));
    assert_eq!(list[0]["source"].as_f64(), Some(0.8));
    let list = ok(&mut s, json!({"cmd": "item.stretch_markers.move", "item": id, "index": 0, "position": 0.6}));
    assert_eq!((list[0]["position"].as_f64(), list[0]["source"].as_f64()), (Some(0.6), Some(0.8)));
    let crossing = json!({"cmd": "item.stretch_markers.move", "item": id, "index": 0, "position": 1.7});
    assert_eq!(execute_json(&mut s, crossing).unwrap_err().kind, ErrorKind::Invalid);
    let list = ok(&mut s, json!({"cmd": "item.stretch_markers.slope", "item": id, "index": 0, "slope": 0.5}));
    assert_eq!(list[0]["slope"].as_f64(), Some(0.5));
    let take = &s.project.tracks[0].items[0].takes[0];
    assert!((take.source_pos(1.6) - 1.4).abs() < 1e-9);
    let list = ok(&mut s, json!({"cmd": "item.stretch_markers.delete", "item": id, "index": 1}));
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    ok(&mut s, json!({"cmd": "item.stretch_markers.delete", "item": id}));
    assert!(s.project.tracks[0].items[0].takes[0].stretch_markers.is_empty());

    let mode = ok(&mut s, json!({"cmd": "take.channel_mode", "item": id, "mode": "mono", "channel": 2}));
    assert_eq!((mode["code"].as_i64(), mode["label"].as_str()), (Some(4), Some("Mono (right)")));
    let mode = ok(&mut s, json!({"cmd": "take.channel_mode", "item": id, "mode": "stereo", "channel": 3}));
    assert_eq!(mode["code"].as_i64(), Some(69));

    let rate = ok(&mut s, json!({"cmd": "project.playrate", "rate": 1.5, "preserve_pitch": true}));
    assert_eq!((rate["rate"].as_f64(), rate["preserve_pitch"].as_bool()), (Some(1.5), Some(true)));
    assert_eq!(
        execute_json(&mut s, json!({"cmd": "project.playrate", "rate": 9.0})).unwrap_err().kind,
        ErrorKind::Invalid
    );
}

#[test]
fn render_matrix_settings_and_queue() {
    let mut s = session();
    let kick = add_track(&mut s, "Kick");
    s.project.tracks[0].items.push(Item::new(0.0, 4.0, Take::from_file("kick.wav".into())));
    ok(&mut s, json!({"cmd": "marker.add", "position": 0.0, "end": 2.0, "name": "Intro"}));
    ok(&mut s, json!({"cmd": "render.matrix", "region": 1, "track": kick, "on": true}));
    ok(&mut s, json!({"cmd": "render.matrix", "region": 1, "track": "master", "on": true}));
    let dir = std::env::temp_dir().join(format!("scythe-render-api-{}", std::process::id()));
    let jobs = ok(
        &mut s,
        json!({"cmd": "render.settings", "source": "matrix", "pattern": "$region-$track", "file": dir.join("out")}),
    );
    let names: Vec<_> = jobs
        .as_array()
        .unwrap()
        .iter()
        .map(|j| std::path::Path::new(j["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["Intro-Master.wav", "Intro-Kick.wav"]);
    assert_eq!(jobs[1]["source"]["kind"], "stem");

    let queued = ok(&mut s, json!({"cmd": "render.queue", "dir": dir}));
    let path = queued["queued"].as_str().unwrap().to_owned();
    assert!(std::fs::read_to_string(&path).unwrap().contains("QUEUED_RENDER_OUTFILE"));
    let list = ok(&mut s, json!({"cmd": "render.queue_list", "dir": dir}));
    assert_eq!(list.as_array().unwrap().len(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn modulation_and_learn_are_stored_beside_the_plugin() {
    let mut s = session();
    let t = add_track(&mut s, "Synth");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor"}));
    let set = ok(
        &mut s,
        json!({"cmd": "fx.modulation.set", "track": t, "index": 0, "param": 1, "base": 0.25,
               "lfo": {"active": true, "shape": "triangle", "hz": 2.0, "strength": 0.3, "direction": 0},
               "audio": {"active": true, "channel": 2, "attack_ms": 10.0}}),
    );
    assert_eq!(set["lfo"]["shape"], "triangle");
    assert!((set["lfo"]["hz"].as_f64().unwrap() - 2.0).abs() < 1e-9);
    assert_eq!(set["audio"]["channel"], 2);
    let synced =
        ok(&mut s, json!({"cmd": "fx.modulation.set", "track": t, "index": 0, "param": 1, "lfo": {"period_qn": 2.0}}));
    assert_eq!(synced["lfo"]["tempo_sync"], true);
    assert!((synced["lfo"]["period_qn"].as_f64().unwrap() - 2.0).abs() < 1e-9);
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor"}));
    let linked = ok(
        &mut s,
        json!({"cmd": "fx.modulation.set", "track": t, "index": 1, "param": 0,
               "link": {"fx": 0, "param": 1, "scale": 0.5, "offset": -0.1}}),
    );
    assert_eq!(linked["link"]["fx"], 0);
    let learned = ok(
        &mut s,
        json!({"cmd": "fx.learn.set", "track": t, "index": 0, "param": 1,
               "midi": {"type": "cc", "number": 7, "channel": 2}, "mode": "relative2", "soft_takeover": true}),
    );
    assert_eq!(learned["describe"], "CC 7, ch 2");
    let list = ok(&mut s, json!({"cmd": "fx.modulation.list", "track": t, "index": 0}));
    assert_eq!(list[0]["param"], 1);
    assert_eq!(list[0]["learn"]["mode"], "relative2");
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("<PROGRAMENV 1 0"), "{text}");
    assert!(text.contains("PARMLEARN 1 133041 2"), "{text}");
    assert!(text.contains("PLINK 0.5 0:-1 1 -0.1"), "{text}");
    let back = scythe_core::rpp::project_from_rpp(&text).unwrap();
    assert_eq!(scythe_core::rpp::project_to_rpp(&back), text);
    ok(&mut s, json!({"cmd": "fx.learn.remove", "track": t, "index": 0, "param": 1}));
    ok(&mut s, json!({"cmd": "fx.modulation.remove", "track": t, "index": 0, "param": 1}));
    let list = ok(&mut s, json!({"cmd": "fx.modulation.list", "track": t, "index": 0}));
    assert_eq!(list, json!([]));

    let heard = execute_json(&mut s, json!({"cmd": "action.learn.add", "action": "40364", "heard": true}));
    assert_eq!(heard.unwrap_err().kind, ErrorKind::Failed);
    let bound = ok(
        &mut s,
        json!({"cmd": "action.learn.add", "action": "_SCYTHE_SETLIST_NEXT", "midi": {"type": "note", "number": 60}}),
    );
    assert_eq!(bound["describe"], "Note 60, ch 1");
    assert_eq!(ok(&mut s, json!({"cmd": "action.learn.list"})).as_array().unwrap().len(), 1);
    let removed = ok(&mut s, json!({"cmd": "action.learn.remove", "action": "_SCYTHE_SETLIST_NEXT"}));
    assert_eq!(removed["removed"], 1);
}

#[test]
fn project_tabs() {
    let mut s = session();
    add_track(&mut s, "One");
    let tabs = ok(&mut s, json!({"cmd": "project.tab_new"}));
    assert_eq!(tabs.as_array().unwrap().len(), 2);
    assert_eq!(tabs[1]["active"], true);
    assert_eq!(tabs[1]["name"], "[Unsaved]", "REAPER's tab label");
    assert!(s.project.tracks.is_empty());
    ok(&mut s, json!({"cmd": "project.tab_switch", "index": 0}));
    assert_eq!(s.project.tracks[0].name, "One");
    let err = execute_json(&mut s, json!({"cmd": "project.tab_switch", "index": 5})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    let tabs = ok(&mut s, json!({"cmd": "project.tab_close", "index": 1}));
    assert_eq!(tabs.as_array().unwrap().len(), 1);
    assert_eq!(ok(&mut s, json!({"cmd": "project.tabs"}))[0]["dirty"], true);
}

#[test]
fn record_modes_monitoring_and_lanes() {
    let mut s = session();
    let gtr = add_track(&mut s, "Gtr");
    let r = ok(&mut s, json!({"cmd": "track.record_mode", "track": gtr, "mode": "output_mono", "tap": "pre_fx"}));
    assert_eq!((r["mode"].as_str(), r["tap"].as_str()), (Some("output_mono"), Some("pre_fx")));
    let r = ok(&mut s, json!({"cmd": "track.monitor_mode", "track": gtr, "mode": "auto", "items": true}));
    assert_eq!((r["monitor"].as_str(), r["monitor_items"].as_bool()), (Some("auto"), Some(true)));
    let t = s.project.track(scythe_core::TrackId(gtr)).unwrap();
    assert!(t.monitor && t.monitor_auto && t.monitor_items);
    let o = ok(&mut s, json!({"cmd": "record.options", "mode": "time_selection_punch", "new_lanes": true}));
    assert_eq!((o["mode"].as_str(), o["new_lanes"].as_bool()), (Some("time_selection_punch"), Some(true)));
    assert!(s.project.extra.iter().any(|n| matches!(n, scythe_core::rpp::Node::Line(l) if l == "RECMODE 2")));
    assert!(execute_json(&mut s, json!({"cmd": "track.record_mode", "track": gtr, "mode": "loud"})).is_err());

    // Two lanes with an item each, a comp lane, a swipe from each.
    let it = |pos: f64, file: &str| {
        let mut i = Item::new(pos, 4.0, Take::from_file(file.into()));
        i.ypos = Some((0.0, 1.0));
        i
    };
    let (a, b) = (it(0.0, "a.wav"), it(0.0, "b.wav"));
    s.edit("items", |p| {
        let t = p.track_mut(scythe_core::TrackId(gtr)).unwrap();
        t.items.push(a);
        t.set_fixed_lanes(true);
    });
    ok(&mut s, json!({"cmd": "lanes.add", "track": gtr}));
    s.edit("lane item", |p| {
        let t = p.track_mut(scythe_core::TrackId(gtr)).unwrap();
        let mut b = b.clone();
        b.ypos = Some((0.5, 0.5));
        t.items.push(b);
    });
    let l = ok(&mut s, json!({"cmd": "lanes.comp", "track": gtr}));
    assert_eq!((l["comp_lane"].as_u64(), l["names"][0].as_str()), (Some(0), Some("C1")));
    ok(&mut s, json!({"cmd": "lanes.swipe", "track": gtr, "lane": 1, "start": 0.0, "end": 2.0}));
    let l = ok(&mut s, json!({"cmd": "lanes.swipe", "track": gtr, "lane": 2, "start": 2.0, "end": 4.0}));
    assert_eq!(l["areas"].as_array().unwrap().len(), 2);
    assert_eq!(l["items"], json!([2, 1, 1]));
    assert_eq!(l["playing"], json!([0]));
    let rpp = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(rpp.contains("LINKEDLANE 0 2 1 0 -1 0.01 0.01") && rpp.contains("LANENAME C1 1 2"), "{rpp}");
    assert!(
        execute_json(&mut s, json!({"cmd": "lanes.swipe", "track": gtr, "lane": 0, "start": 0.0, "end": 1.0})).is_err()
    );
    let l = ok(&mut s, json!({"cmd": "lanes.remove_area", "track": gtr, "at": 3.0}));
    assert_eq!(l["areas"].as_array().unwrap().len(), 1);
    let l = ok(&mut s, json!({"cmd": "lanes.play", "track": gtr, "lanes": [2]}));
    assert_eq!(l["playing"], json!([2]));
}

/// Records a track's output on the null engine: the take lands where recording started, as a
/// new take of the item it was recorded over (the track's own items fall silent meanwhile).
#[test]
fn recording_the_output_adds_a_take() {
    let pool = Arc::new(MediaPool::with_resample(ResampleMode::PLAYBACK));
    let mut s = Session::new(Engine::start_null(pool, 48_000, None));
    let dir = std::env::temp_dir().join(format!("scythe-rec-out-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    s.project.path = Some(dir.join("p.RPP"));
    let id = add_track(&mut s, "Bus");
    ok(&mut s, json!({"cmd": "track.record_mode", "track": id, "mode": "output_stereo"}));
    ok(&mut s, json!({"cmd": "track.arm", "track": id, "armed": true}));
    s.edit("item", |p| {
        let t = p.track_mut(scythe_core::TrackId(id)).unwrap();
        t.items.push(Item::new(0.0, 4.0, Take::from_file("missing.wav".into())));
    });
    s.set_cursor(1.0);
    s.toggle_record();
    assert!(s.is_recording());
    std::thread::sleep(Duration::from_millis(400));
    s.toggle_record();
    let t = s.project.track(scythe_core::TrackId(id)).unwrap();
    let pos: Vec<(f64, usize)> = t.items.iter().map(|i| ((i.position * 1e3).round() / 1e3, i.takes.len())).collect();
    assert_eq!(pos.len(), 3, "{pos:?}");
    assert_eq!((pos[0], pos[1].0, pos[1].1), ((0.0, 1), 1.0, 2));
    let take = &t.items[1].takes[1];
    assert!(take.name.starts_with("01-Bus-") && take.name.ends_with(".wav"), "{}", take.name);
    assert_eq!(t.items[1].active_take, 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn recording_the_midi_output_adds_an_item() {
    let pool = Arc::new(MediaPool::with_resample(ResampleMode::PLAYBACK));
    let mut s = Session::new(Engine::start_null(pool, 48_000, None));
    let id = add_track(&mut s, "Keys");
    ok(&mut s, json!({"cmd": "track.record_mode", "track": id, "mode": "midi_output"}));
    ok(&mut s, json!({"cmd": "track.arm", "track": id, "armed": true}));
    let tl = s.project.tempo.timeline();
    let pass = scythe_core::recording::RecordPass { start: 0.0, looped: None, punch: None };
    let notes = [(1.05, [0x90, 60, 100], 3), (1.15, [0x80, 60, 0], 3)];
    let item = scythe_core::recording::place_midi_recording(&notes, pass, 4.0, &tl).unwrap();
    s.edit("item", |p| p.track_mut(scythe_core::TrackId(id)).unwrap().items.push(item));
    s.set_cursor(1.0);
    s.toggle_record();
    std::thread::sleep(Duration::from_millis(400));
    s.toggle_record();
    let t = s.project.track(scythe_core::TrackId(id)).unwrap();
    assert_eq!(t.items.len(), 2, "the played item and the recorded one");
    let rec = t.items.iter().find(|i| (i.position - 1.0).abs() < 1e-6).expect("an item from 1 s");
    let scythe_core::Source::Raw(c) = &rec.take().unwrap().source else { panic!("a MIDI source") };
    let src = scythe_core::midi::MidiSource::parse(c).unwrap();
    let keys: Vec<u8> = src.notes().iter().map(|n| n.key).collect();
    assert_eq!(keys, [60], "the note the track put out");
}

#[test]
fn envelopes_take_points_shapes_and_automation_items() {
    let mut s = session();
    let t = add_track(&mut s, "Synth");
    let at = |extra: Value| {
        let mut v = json!({"track": t, "envelope": "volume"});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    ok(&mut s, json!({"cmd": "envelope.point_add", "track": t, "envelope": "volume", "time": 0.0, "value": 0.6}));
    let env = ok(
        &mut s,
        at(json!({"cmd": "envelope.point_add", "time": 2.0, "value": 1.0, "shape": "bezier", "tension": 0.5})),
    );
    assert_eq!(env["points"][1]["shape"], "bezier");
    ok(&mut s, at(json!({"cmd": "envelope.shape", "shape": "slow_start_end"})));
    let env = ok(
        &mut s,
        at(
            json!({"cmd": "envelope.item_add", "position": 1.0, "length": 2.0, "lfo": {"shape": "triangle", "cycles": 1}}),
        ),
    );
    let pool = env["items"][0]["pool"].as_i64().unwrap();
    ok(
        &mut s,
        json!({"cmd": "envelope.pool", "pool": pool, "points": [{"time": 0, "value": 0}, {"time": 2, "value": 1}]}),
    );
    let env = ok(&mut s, at(json!({"cmd": "envelope.item_duplicate", "index": 0, "pooled": true})));
    assert_eq!((env["items"][1]["position"].as_f64(), env["items"][1]["pooled_copies"].as_u64()), (Some(3.0), Some(1)));
    let v = ok(&mut s, at(json!({"cmd": "envelope.evaluate", "time": 2.0})));
    assert!((v["value"].as_f64().unwrap() - 2.0).abs() < 1e-9, "{v}");
    ok(&mut s, at(json!({"cmd": "envelope.item_edit", "index": 1, "baseline": 0.3, "amplitude": 0.5})));
    let env = ok(&mut s, at(json!({"cmd": "envelope.item_unpool", "index": 1})));
    assert_ne!(env["items"][1]["pool"].as_i64(), Some(pool));
    let env = ok(&mut s, at(json!({"cmd": "envelope.item_delete", "index": 0, "keep_points": true})));
    assert_eq!(env["items"].as_array().unwrap().len(), 1);
    let o = ok(&mut s, json!({"cmd": "envelope.global_override", "mode": "bypass"}));
    assert_eq!(o["mode"], "bypass");
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("GLOBAL_AUTO 6") && text.contains("<POOLEDENV") && text.contains("POOLEDENVINST"), "{text}");
    let list = ok(&mut s, json!({"cmd": "envelope.list", "track": t}));
    assert_eq!(list[0]["envelope"], "volume");
    let bad = execute_json(&mut s, at(json!({"cmd": "envelope.point_edit", "index": 9}))).unwrap_err();
    assert_eq!(bad.kind, ErrorKind::NotFound);
}

#[test]
fn fx_parameter_envelopes_are_created_and_edited() {
    let mut s = session();
    let t = add_track(&mut s, "Bus");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor"}));
    let env = ok(&mut s, json!({"cmd": "envelope.set", "track": t, "envelope": "fx:0:1", "armed": true}));
    assert_eq!(env["armed"], true);
    ok(&mut s, json!({"cmd": "envelope.point_add", "track": t, "envelope": "fx:0:1", "time": 1.0, "value": 0.25}));
    let list = ok(&mut s, json!({"cmd": "envelope.list", "track": t}));
    assert_eq!(list[0]["envelope"], "fx:0:1");
    assert_eq!(list[0]["points"][0]["value"], 0.25);
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("<PARMENV 1 "), "{text}");
    ok(&mut s, json!({"cmd": "envelope.remove", "track": t, "envelope": "fx:0:1"}));
    assert!(ok(&mut s, json!({"cmd": "envelope.list", "track": t})).as_array().unwrap().is_empty());
}

#[test]
fn automation_writes_fx_parameters_sends_and_latch_preview() {
    use scythe_session::AutoTarget;
    let mut s = session();
    let t = add_track(&mut s, "Keys");
    let bus = add_track(&mut s, "Bus");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:compressor"}));
    ok(&mut s, json!({"cmd": "send.add", "track": t, "dest": bus}));
    let id = scythe_core::TrackId(t);
    ok(&mut s, json!({"cmd": "envelope.mode", "track": t, "mode": "latch"}));
    s.start_playback(0.0, false, false);
    assert!(s.automate(id, AutoTarget::Param { fx: 0, param: 1 }, 0.7));
    assert!(s.automate(id, AutoTarget::SendVolume(0), 0.5));
    assert!(s.automate(id, AutoTarget::Mute, 0.0));
    s.tick_automation();
    s.stop();
    s.tick_automation();
    let fx = ok(&mut s, json!({"cmd": "envelope.get", "track": t, "envelope": "fx:0:1"}));
    assert_eq!(fx["points"][0]["value"], 0.7);
    let send = ok(&mut s, json!({"cmd": "envelope.get", "track": t, "envelope": "volume", "send": 0}));
    assert_eq!(send["points"][0]["value"], 0.5);
    let mute = ok(&mut s, json!({"cmd": "envelope.get", "track": t, "envelope": "mute"}));
    assert_eq!(mute["points"][0]["shape"], "square");

    ok(&mut s, json!({"cmd": "envelope.mode", "mode": "latch_preview"}));
    s.start_playback(0.0, false, false);
    assert!(s.automate(id, AutoTarget::Width, 0.5));
    s.tick_automation();
    s.stop();
    s.tick_automation();
    assert!(
        execute_json(&mut s, json!({"cmd": "envelope.get", "track": t, "envelope": "width"})).unwrap()["points"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    s.set_cursor(1.0);
    assert_eq!(ok(&mut s, json!({"cmd": "envelope.latch_preview_apply", "span": "to_end"}))["written"], 1);
    let width = ok(&mut s, json!({"cmd": "envelope.evaluate", "track": t, "envelope": "width", "time": 1.5}));
    assert_eq!(width["value"], 0.5);
    let modes = ok(&mut s, json!({"cmd": "envelope.global_override", "mode": "read"}));
    assert_eq!(modes["mode"], "read");
    assert_eq!(ok(&mut s, json!({"cmd": "envelope.mode", "track": t}))[0]["effective"], "read");
}

#[test]
fn toolbar_buttons_read_the_same_on_every_toolbar() {
    let mut s = session();
    let set = json!({"cmd": "toolbar.set", "toolbar": "3", "buttons": [
        {"action": "1157"}, {"action": "-1"}, {"action": "40044"}, {"action": "1068", "text": "Loop"}
    ]});
    ok(&mut s, set);
    let t = ok(&mut s, json!({"cmd": "toolbar.get", "toolbar": "3"}));
    let texts: Vec<&str> = t["buttons"].as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap()).collect();
    assert_eq!(
        texts,
        ["Snap", "", "Play/stop", "Loop"],
        "the main toolbar's label, else the name without its category"
    );
}

#[test]
fn folded_edits_undo_in_one_step() {
    let mut s = session();
    s.edit("Rename", |p| {
        p.add_track("A");
    });
    s.edit_folding("Try", false, |p| p.tracks[0].name = "1".into());
    s.edit_folding("Try", true, |p| p.tracks[0].name = "2".into());
    s.edit_folding("Try", true, |p| p.tracks[0].name = "3".into());
    s.undo();
    assert_eq!(s.project.tracks[0].name, "A", "the whole run is one undo step");
    s.edit_folding("Try", true, |p| p.tracks[0].name = "4".into());
    s.undo();
    assert_eq!(s.project.tracks[0].name, "A", "folding needs the last step to carry the label");
}

#[test]
fn stock_editors_change_bands_taps_and_curves_as_undo_steps() {
    let mut s = session();
    let t = add_track(&mut s, "fx");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:equalizer"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:delay"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:fft-eq"}));
    let bands = |s: &mut Session| ok(s, json!({"cmd": "fx.params", "track": t, "index": 0})).as_array().unwrap().len();
    let before = bands(&mut s);
    let added = ok(
        &mut s,
        json!({"cmd": "fx.eq_band", "track": t, "index": 0, "action": "add", "kind": "notch", "freq": 3000.0}),
    );
    let count = added["bands"].as_u64().unwrap() as usize;
    assert!(bands(&mut s) > before);
    ok(&mut s, json!({"cmd": "fx.eq_band", "track": t, "index": 0, "action": "set", "band": 0, "kind": "high_pass"}));
    let params = ok(&mut s, json!({"cmd": "fx.params", "track": t, "index": 0}));
    assert!(params[0]["name"].as_str().unwrap().contains("high pass"));
    assert_eq!(s.history.undo_label(), Some("Change EQ band type"));
    s.undo();
    s.undo();
    assert_eq!(bands(&mut s), before);
    let gone = execute_json(
        &mut s,
        json!({"cmd": "fx.eq_band", "track": t, "index": 0, "action": "remove", "band": count + 5}),
    );
    assert!(gone.is_err());
    let taps = ok(
        &mut s,
        json!({"cmd": "fx.delay_tap", "track": t, "index": 1, "action": "add", "time_ms": 375.0, "pan": -1.0}),
    );
    assert_eq!(taps["taps"], 2);
    let wrong = execute_json(&mut s, json!({"cmd": "fx.delay_tap", "track": t, "index": 0, "action": "add"}));
    assert!(wrong.is_err());
    let pts = ok(
        &mut s,
        json!({"cmd": "fx.fir_points", "track": t, "index": 2, "points": [[100, 0], [1000, -6], [8000, 3]]}),
    );
    assert_eq!(pts["points"], 3);
    let meters = ok(&mut s, json!({"cmd": "fx.meters", "track": t, "index": 0}));
    assert!(meters["input_db"].as_f64().is_some());
}

#[test]
fn folders_are_built_moved_and_collapsed() {
    let mut s = session();
    let [a, b, c, d] = ["A", "B", "C", "D"].map(|n| add_track(&mut s, n));
    let depths = |s: &Session| s.project.tracks.iter().map(|t| (t.name.clone(), t.folder_depth)).collect::<Vec<_>>();
    let named = |v: &[(&str, i32)]| v.iter().map(|(n, d)| ((*n).to_owned(), *d)).collect::<Vec<_>>();

    let folder = ok(&mut s, json!({"cmd": "track.new_folder", "tracks": [b, c], "name": "Bus"}));
    assert_eq!(folder["name"], "Bus");
    assert_eq!(depths(&s), named(&[("A", 0), ("Bus", 1), ("B", 0), ("C", -1), ("D", 0)]));
    assert_eq!(s.history.undo_label(), Some("Change track order"));

    let moved = ok(&mut s, json!({"cmd": "track.move", "track": d, "parent": folder["id"], "index": 0}));
    assert_eq!((moved["index"].as_u64(), moved["level"].as_u64()), (Some(2), Some(1)));
    ok(&mut s, json!({"cmd": "track.move", "track": a, "parent": "Bus"}));
    assert_eq!(depths(&s), named(&[("Bus", 1), ("D", 0), ("B", 0), ("C", 0), ("A", -1)]));
    ok(&mut s, json!({"cmd": "track.move", "track": a, "parent": "master", "index": 0}));
    assert_eq!(depths(&s), named(&[("A", 0), ("Bus", 1), ("D", 0), ("B", 0), ("C", -1)]));
    let err = execute_json(&mut s, json!({"cmd": "track.move", "track": "Bus", "parent": b})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    ok(&mut s, json!({"cmd": "track.move", "track": "Bus", "index": 0}));
    assert_eq!(depths(&s), named(&[("Bus", 1), ("D", 0), ("B", 0), ("C", -1), ("A", 0)]));

    let undo_before = s.history.undo_label().map(str::to_owned);
    let t = ok(&mut s, json!({"cmd": "track.collapse", "track": "Bus"}));
    assert_eq!(t["folder_compact"], 1);
    let t = ok(&mut s, json!({"cmd": "track.collapse", "track": "Bus", "compact": 2, "mixer": true}));
    assert_eq!((t["folder_compact"].as_u64(), t["mixer_collapsed"].as_bool()), (Some(2), Some(true)));
    assert_eq!(s.history.undo_label().map(str::to_owned), undo_before, "no undo step, as in REAPER");
    assert!(execute_json(&mut s, json!({"cmd": "track.collapse", "track": "Bus", "compact": 3})).is_err());
}

#[test]
fn folder_actions_work_on_the_selected_tracks() {
    let mut s = session();
    let ids: Vec<u64> = ["T1", "T2", "T3", "T4"].map(|n| add_track(&mut s, n)).to_vec();
    let track = |s: &Session, i: usize| s.project.tracks[i].clone();
    let id = |n: u64| scythe_core::TrackId(n);
    s.selected_tracks = vec![id(ids[1]), id(ids[2])];
    s.selected_track = Some(id(ids[1]));
    ok(&mut s, json!({"cmd": "action.run", "action": "42785"}));
    let d: Vec<i32> = s.project.tracks.iter().map(|t| t.folder_depth).collect();
    assert_eq!(d, [0, 1, 0, -1, 0]);
    s.selected_tracks = vec![s.project.tracks[1].id];
    ok(&mut s, json!({"cmd": "action.run", "action": "1042"}));
    assert_eq!(track(&s, 1).folder_compact, 1);
    ok(&mut s, json!({"cmd": "action.run", "action": "41665"}));
    assert!(track(&s, 1).mixer_collapsed);
    ok(&mut s, json!({"cmd": "action.run", "action": "1041"}));
    assert_eq!(track(&s, 1).folder_depth, 0);
    s.selected_tracks = vec![id(ids[0]), id(ids[3])];
    ok(&mut s, json!({"cmd": "action.run", "action": "6"}));
    assert!(s.project.tracks.iter().filter(|t| t.muted).count() == 2);
    ok(&mut s, json!({"cmd": "action.run", "action": "40296"}));
    assert_eq!(s.take_track_selection().map(|v| v.len()), Some(5));
    s.selected_tracks = vec![s.project.tracks[0].id];
    ok(&mut s, json!({"cmd": "action.run", "action": "40005"}));
    assert_eq!(s.project.tracks.len(), 4);
}

#[test]
fn scythe_eq_bands_are_set_by_name_saved_and_undone() {
    let mut s = session();
    let t = add_track(&mut s, "Vox");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:scythe-eq"}));
    let added = ok(
        &mut s,
        json!({"cmd": "eq.band", "track": t, "index": 0, "shape": "high_shelf", "freq": 8000.0, "gain_db": 3.0}),
    );
    assert_eq!(added["band"], 0);
    let dynamic = ok(
        &mut s,
        json!({"cmd": "eq.band", "track": t, "index": 0, "freq": 3500.0, "gain_db": 0.0, "q": 4.0,
               "dynamic": "dynamic", "range_db": -6.0, "threshold_db": -24.0, "stereo": "mid"}),
    );
    assert_eq!((dynamic["band"].as_u64(), dynamic["stereo"].as_str()), (Some(1), Some("mid")));
    ok(&mut s, json!({"cmd": "eq.band", "track": t, "index": 0, "band": 0, "slope": 24}));
    let got = ok(&mut s, json!({"cmd": "eq.get", "track": t, "index": 0}));
    assert_eq!(got["bands"].as_array().unwrap().len(), 2);
    assert_eq!(got["bands"][0]["shape"], "high_shelf");
    assert_eq!(got["bands"][0]["slope"], 24);
    assert_eq!(got["latency"], 0);

    let set = ok(&mut s, json!({"cmd": "eq.set", "track": t, "index": 0, "phase_mode": "linear"}));
    assert_eq!(set["phase_mode"], "linear");
    let got = ok(&mut s, json!({"cmd": "eq.get", "track": t, "index": 0}));
    assert_eq!(got["latency"], 2048, "the new phase mode reports its latency");

    // Plain parameters reach the same values.
    let params = ok(&mut s, json!({"cmd": "fx.params", "track": t, "index": 0}));
    let gain = params.as_array().unwrap().iter().find(|p| p["name"] == "Band 1 Gain").unwrap().clone();
    ok(&mut s, json!({"cmd": "fx.param", "track": t, "index": 0, "param": gain["id"], "value": -4.5}));
    let got = ok(&mut s, json!({"cmd": "eq.get", "track": t, "index": 0}));
    assert_eq!(got["bands"][0]["gain_db"], -4.5);

    let list = ok(&mut s, json!({"cmd": "eq.instances"}));
    assert_eq!(list["instances"][0]["bands"], 2);
    assert_eq!(list["instances"][0]["phase_mode"], "linear");

    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("<CLAP \"CLAP: ScyEQ-Pro (Scythe)\" scythe.eq \"\""), "{text}");
    let back = scythe_core::rpp::project_from_rpp(&text).unwrap();
    let values = scythe_engine::scythe_eq::slot_values(&back.tracks[0].fx[0]).unwrap();
    assert_eq!(values[3], -4.5);

    ok(&mut s, json!({"cmd": "project.undo"}));
    let got = ok(&mut s, json!({"cmd": "eq.get", "track": t, "index": 0}));
    assert_eq!(got["bands"][0]["gain_db"], 3.0);
    let err = execute_json(&mut s, json!({"cmd": "eq.band", "track": t, "index": 0, "slope": 7})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);

    // Nothing plays yet: comparing and matching with a track answer that, and a source
    // needs a track or a file.
    let got = ok(&mut s, json!({"cmd": "eq.compare", "track": t, "index": 0, "with": {"track": "master"}}));
    assert_eq!(got["live"], false);
    let got = ok(&mut s, json!({"cmd": "eq.match", "track": t, "index": 0, "reference": {"track": t}}));
    assert_eq!(got["live"], false);
    let err = execute_json(&mut s, json!({"cmd": "eq.match", "track": t, "index": 0, "reference": {}})).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);

    // The list reaches input chains and containers, with the fields eq.get takes.
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:scythe-eq", "chain": "input"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "container"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:scythe-eq", "inside": [1]}));
    let list = ok(&mut s, json!({"cmd": "eq.instances"}));
    let found: Vec<(String, u64, Value)> = list["instances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["chain"].as_str().unwrap().to_owned(), i["index"].as_u64().unwrap(), i["inside"].clone()))
        .collect();
    assert_eq!(
        found,
        [("track".into(), 0, json!([])), ("track".into(), 0, json!([1])), ("input".into(), 0, json!([]))]
    );
    ok(&mut s, json!({"cmd": "eq.get", "track": t, "index": 0, "inside": [1]}));
    ok(&mut s, json!({"cmd": "eq.get", "track": t, "index": 0, "chain": "input"}));
}

/// The performance meter counts each track's and effect's render time on a playing engine,
/// in project order, with the master's effects last.
#[test]
fn the_performance_meter_reads_tracks_and_effects() {
    let pool = Arc::new(MediaPool::with_resample(ResampleMode::PLAYBACK));
    let mut s = Session::new(Engine::start_null(pool, 48_000, None));
    let a = add_track(&mut s, "Bass");
    add_track(&mut s, "Keys");
    ok(&mut s, json!({"cmd": "fx.add", "track": a, "plugin": "builtin:compressor"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": "master", "plugin": "builtin:delay"}));
    ok(&mut s, json!({"cmd": "transport.play"}));
    std::thread::sleep(Duration::from_millis(1100));
    s.poll();
    let meter = ok(&mut s, json!({"cmd": "transport.performance"}));
    ok(&mut s, json!({"cmd": "transport.stop"}));
    let tracks = meter["tracks"].as_array().unwrap();
    let names: Vec<&str> = tracks.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Bass", "Keys", "MASTER"]);
    assert_eq!(tracks[0]["fx"].as_array().unwrap().len(), 1);
    assert!(tracks[0]["longest_block_ms"].as_f64().unwrap() > 0.0, "{meter}");
    assert_eq!(tracks[2]["index"], 0);
    assert!(meter["block_ms"].as_f64().unwrap() > 0.0, "{meter}");
}

/// `fx.catalog` answers from what is known while a slow plugin scan runs, and lists the
/// plugins once it is done; `fx.add` of a plugin not found yet says the scan is running.
#[cfg(unix)]
#[test]
fn the_catalog_answers_while_plugins_are_scanned() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;
    let dir = std::env::temp_dir().join(format!("scythe-api-catalog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("clap")).unwrap();
    std::fs::write(dir.join("clap/slow.clap"), "slow").unwrap();
    let helper = dir.join("helper.sh");
    let answer =
        r#"{"Ok":[{"id":"test.slow","name":"Slow Plugin","vendor":"Test","features":["audio-effect"],"path":"x"}]}"#;
    std::fs::write(&helper, format!("#!/bin/sh\necho 'scythe-plugin-scan 1'\nsleep 2\necho '{answer}'\n")).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let catalog = scythe_engine::plugin_scan::Catalog::new(scythe_engine::plugin_scan::ScanConfig {
        clap: vec![dir.join("clap")],
        lv2: Vec::new(),
        vst3: Vec::new(),
        cache_dir: None,
        helper: Some(helper),
        timeout: Duration::from_secs(20),
    });
    let mut s = session();
    s.engine.set_plugin_catalog(catalog.clone());
    let track = add_track(&mut s, "Gtr");

    let start = Instant::now();
    let pending = ok(&mut s, json!({"cmd": "fx.catalog", "query": "slow"}));
    assert!(start.elapsed() < Duration::from_secs(1), "fx.catalog waited for the scan");
    assert_eq!(pending["scanning"], true, "{pending}");
    assert_eq!(pending["plugins"], json!([]));
    assert!(pending["progress"]["total"].as_u64() <= Some(1), "{pending}");
    let err = execute_json(&mut s, json!({"cmd": "fx.add", "track": track, "plugin": "clap:test.slow"})).unwrap_err();
    assert!(err.message.contains("still being scanned"), "{}", err.message);
    assert_eq!(ok(&mut s, json!({"cmd": "track.list"})).as_array().map(Vec::len), Some(1));

    assert!(catalog.wait(Duration::from_secs(20)));
    let done = ok(&mut s, json!({"cmd": "fx.catalog", "query": "slow"}));
    assert_eq!(done["scanning"], false);
    assert_eq!(
        done["plugins"],
        json!([{"id": "clap:test.slow", "name": "Slow Plugin", "format": "CLAP", "instrument": false}])
    );
    assert_eq!(done["failed"], json!([]));
    std::fs::remove_dir_all(dir).ok();
}

/// Amplitude of the `freq` component of `x`, which holds a whole number of its cycles.
fn amplitude_at(x: &[f32], freq: f64, rate: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (n, s) in x.iter().enumerate() {
        let w = std::f64::consts::TAU * freq * n as f64 / rate;
        re += *s as f64 * w.cos();
        im -= *s as f64 * w.sin();
    }
    2.0 * re.hypot(im) / x.len() as f64
}

/// A piano sent into a guitar bus's channels 3/4 keys a ScyEQ-Pro dynamic band there: the
/// guitar dips while the piano plays and the piano itself never reaches channels 1/2.
#[test]
fn a_send_to_channels_3_4_keys_a_dynamic_eq_band() {
    let dir = std::env::temp_dir().join(format!("scythe-sidechain-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rate = 48_000u32;
    let sine = |amp: f32| -> Vec<f32> {
        (0..rate).map(|n| amp * (std::f32::consts::TAU * 1000.0 * n as f32 / rate as f32).sin()).collect()
    };
    let (guitar_wav, piano_wav) = (dir.join("guitar.wav"), dir.join("piano.wav"));
    write_wav(&guitar_wav, rate, &sine(0.05));
    write_wav(&piano_wav, rate, &sine(0.5));

    let mut s = session();
    let guitar = add_track(&mut s, "Guitar");
    let piano = add_track(&mut s, "Piano");
    s.project.tracks[0].items.push(Item::new(0.0, 1.0, Take::from_file(guitar_wav.clone())));
    s.project.tracks[1].items.push(Item::new(0.0, 1.0, Take::from_file(piano_wav.clone())));
    ok(&mut s, json!({"cmd": "track.main_send", "track": piano, "on": false}));

    let t = ok(&mut s, json!({"cmd": "track.channels", "track": guitar, "channels": 4}));
    assert_eq!(t["channels"], 4);
    for bad in [3, 0, 130] {
        let err = execute_json(&mut s, json!({"cmd": "track.channels", "track": guitar, "channels": bad}));
        assert_eq!(err.unwrap_err().kind, ErrorKind::Invalid, "{bad}");
    }
    let send = ok(&mut s, json!({"cmd": "send.add", "track": piano, "dest": guitar}));
    assert_eq!((send["src"].as_u64(), send["src_count"].as_u64(), send["dst"].as_u64()), (Some(1), Some(2), Some(1)));
    let send = ok(&mut s, json!({"cmd": "send.channels", "track": piano, "send": 0, "dst": 3}));
    assert_eq!(
        (send["src"].as_u64(), send["dst"].as_u64(), send["dst_mono"].as_bool()),
        (Some(1), Some(3), Some(false))
    );
    assert_eq!((s.project.tracks[1].sends[0].src_channels, s.project.tracks[1].sends[0].dst_channels), (0, 2));
    let listed = ok(&mut s, json!({"cmd": "track.get", "track": piano}));
    assert_eq!(listed["sends"][0]["dst"], 3);

    // The piano has two channels and the guitar bus four.
    for bad in [
        json!({"cmd": "send.channels", "track": piano, "send": 0, "src": 2}),
        json!({"cmd": "send.channels", "track": piano, "send": 0, "src_count": 4}),
        json!({"cmd": "send.channels", "track": piano, "send": 0, "src_count": 3}),
        json!({"cmd": "send.channels", "track": piano, "send": 0, "dst": 4}),
        json!({"cmd": "send.channels", "track": piano, "send": 0, "dst": 0}),
        json!({"cmd": "send.channels", "track": piano, "send": 1, "dst": 3}),
    ] {
        assert!(execute_json(&mut s, bad.clone()).is_err(), "{bad}");
    }
    let mono = ok(
        &mut s,
        json!({"cmd": "send.channels", "track": piano, "send": 0, "src_count": 1, "dst": 4, "dst_mono": true}),
    );
    assert_eq!(
        (mono["src_count"].as_u64(), mono["dst"].as_u64(), mono["dst_mono"].as_bool()),
        (Some(1), Some(4), Some(true))
    );
    assert_eq!(
        (s.project.tracks[1].sends[0].src_channels, s.project.tracks[1].sends[0].dst_channels),
        (1024, 1024 + 3)
    );
    ok(&mut s, json!({"cmd": "project.undo"}));
    assert_eq!(s.project.tracks[1].sends[0].dst_channels, 2);

    let text = scythe_core::rpp::project_to_rpp(&s.project);
    let back = scythe_core::rpp::project_from_rpp(&text).unwrap();
    assert_eq!(back.tracks[0].channels, 4);
    let saved = &back.tracks[1].sends[0];
    assert_eq!((saved.dest, saved.src_channels, saved.dst_channels), (back.tracks[0].id, 0, 2));
    assert!(text.contains("NCHAN 4"), "{text}");

    let pool = scythe_engine::MediaPool::default();
    pool.load(&guitar_wav, rate).unwrap();
    pool.load(&piano_wav, rate).unwrap();
    let guitar_level = |s: &Session| {
        let mut l = Vec::new();
        let range = scythe_core::TimeRange::new(0.0, 1.0);
        scythe_engine::bounce::render_blocks(&s.project, &pool, range, rate, |b, _| l.extend_from_slice(b), |_| {})
            .unwrap();
        amplitude_at(&l[19_200..43_200], 1000.0, rate as f64)
    };
    let db = |a: f64, b: f64| 20.0 * (a / b).log10();

    ok(&mut s, json!({"cmd": "track.mute", "track": piano, "muted": true}));
    let alone = guitar_level(&s);
    assert!(alone > 0.01, "{alone}");
    ok(&mut s, json!({"cmd": "track.mute", "track": piano, "muted": false}));
    let keyed = guitar_level(&s);
    assert!(db(keyed, alone).abs() < 0.1, "the piano on 3/4 leaks into the mix: {alone} {keyed}");
    ok(&mut s, json!({"cmd": "send.channels", "track": piano, "send": 0, "dst": 1}));
    assert!(db(guitar_level(&s), alone) > 6.0, "on 1/2 the piano plays");
    ok(&mut s, json!({"cmd": "send.channels", "track": piano, "send": 0, "dst": 3}));

    ok(&mut s, json!({"cmd": "fx.add", "track": guitar, "plugin": "builtin:scythe-eq"}));
    let band = ok(
        &mut s,
        json!({"cmd": "eq.band", "track": guitar, "index": 0, "shape": "bell", "freq": 1000.0, "gain_db": 0.0,
               "q": 1.0, "dynamic": "dynamic", "range_db": -12.0, "threshold_db": -30.0,
               "external_sidechain": true}),
    );
    assert_eq!(band["external_sidechain"], true);
    let ducked = db(guitar_level(&s), alone);
    assert!((ducked + 12.0).abs() < 1.0, "the piano dips the guitar by the band's range: {ducked}");
    ok(&mut s, json!({"cmd": "track.mute", "track": piano, "muted": true}));
    let open = db(guitar_level(&s), alone);
    assert!(open.abs() < 0.3, "without the piano the band stays put: {open}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn eq_band_with_a_free_band_number_adds_that_band() {
    let mut s = session();
    let t = add_track(&mut s, "Vox");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:scythe-eq"}));
    let band = ok(
        &mut s,
        json!({"cmd": "eq.band", "track": t, "index": 0, "band": 0, "shape": "low_shelf", "freq": 120.0,
               "gain_db": -3.0}),
    );
    assert_eq!((band["band"].as_u64(), band["shape"].as_str()), (Some(0), Some("low_shelf")));
    ok(&mut s, json!({"cmd": "eq.band", "track": t, "index": 0, "band": 5, "freq": 3000.0}));
    let eq = ok(&mut s, json!({"cmd": "eq.get", "track": t, "index": 0}));
    let bands = eq["bands"].as_array().unwrap();
    assert_eq!(bands.iter().map(|b| b["band"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 5]);
    assert_eq!((bands[0]["freq"].as_f64(), bands[0]["gain_db"].as_f64()), (Some(120.0), Some(-3.0)));
    assert_eq!((bands[1]["shape"].as_str(), bands[1]["freq"].as_f64()), (Some("bell"), Some(3000.0)));

    let changed = ok(&mut s, json!({"cmd": "eq.band", "track": t, "index": 0, "band": 0, "gain_db": -6.0}));
    assert_eq!((changed["freq"].as_f64(), changed["gain_db"].as_f64()), (Some(120.0), Some(-6.0)));
    let err = execute_json(&mut s, json!({"cmd": "eq.band", "track": t, "index": 0, "band": 3, "remove": true}));
    let err = err.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    assert!(err.to_string().contains("0, 5"), "{err}");
}

#[test]
fn track_phase_sets_with_invert_too() {
    let mut s = session();
    let t = add_track(&mut s, "Bass");
    for _ in 0..2 {
        let info = ok(&mut s, json!({"cmd": "track.phase", "track": t, "invert": false}));
        assert_eq!(info["phase"], false);
    }
    for _ in 0..2 {
        let info = ok(&mut s, json!({"cmd": "track.phase", "track": t, "invert": true}));
        assert_eq!(info["phase"], true);
    }
    let info = ok(&mut s, json!({"cmd": "track.phase", "track": t, "phase": false}));
    assert_eq!(info["phase"], false);
}

#[test]
fn deleting_a_track_keeps_the_folders_around_it() {
    let mut s = session();
    for name in ["Vox", "Lead", "Double", "Returns", "Reverb"] {
        add_track(&mut s, name);
    }
    ok(&mut s, json!({"cmd": "track.new_folder", "tracks": ["Lead", "Double"], "name": "VoxBus"}));
    ok(&mut s, json!({"cmd": "track.delete", "track": "Vox"}));
    ok(&mut s, json!({"cmd": "track.new_folder", "tracks": ["Reverb"], "name": "FX"}));
    ok(&mut s, json!({"cmd": "track.delete", "track": "Returns"}));
    let parents = |s: &Session| -> Vec<(String, Option<String>)> {
        let p = &s.project;
        p.folder_parents()
            .iter()
            .enumerate()
            .map(|(i, par)| (p.tracks[i].name.clone(), par.map(|k| p.tracks[k].name.clone())))
            .collect()
    };
    let named = |v: &[(&str, Option<&str>)]| -> Vec<(String, Option<String>)> {
        v.iter().map(|(n, p)| (n.to_string(), p.map(str::to_owned))).collect()
    };
    assert_eq!(
        parents(&s),
        named(&[
            ("VoxBus", None),
            ("Lead", Some("VoxBus")),
            ("Double", Some("VoxBus")),
            ("FX", None),
            ("Reverb", Some("FX"))
        ])
    );
    ok(&mut s, json!({"cmd": "track.delete", "track": "Double"}));
    assert_eq!(parents(&s), named(&[("VoxBus", None), ("Lead", Some("VoxBus")), ("FX", None), ("Reverb", Some("FX"))]));
    ok(&mut s, json!({"cmd": "track.delete", "track": "Reverb"}));
    assert_eq!(parents(&s), named(&[("VoxBus", None), ("Lead", Some("VoxBus")), ("FX", None)]));
    assert_eq!(s.project.tracks[2].folder_depth, 0);
    ok(&mut s, json!({"cmd": "track.delete", "track": "VoxBus"}));
    assert_eq!(parents(&s), named(&[("Lead", None), ("FX", None)]));
    assert!(s.project.tracks.iter().all(|t| t.folder_depth == 0));
}

/// Peak of the mix between `from` and `to` seconds.
fn mix_peak(s: &Session, pool: &MediaPool, from: f64, to: f64) -> f32 {
    let mut peak = 0.0f32;
    let range = scythe_core::TimeRange::new(from, to);
    scythe_engine::bounce::render_blocks(
        &s.project,
        pool,
        range,
        48_000,
        |l, _| peak = l.iter().fold(peak, |m, v| m.max(v.abs())),
        |_| {},
    )
    .unwrap();
    peak
}

#[test]
fn auto_crossfades_go_when_the_overlap_goes() {
    let dir = std::env::temp_dir().join(format!("scythe-xfade-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("dc.wav");
    write_wav(&wav, 48_000, &vec![0.5; 4 * 48_000]);
    let pool = MediaPool::default();
    pool.load(&wav, 48_000).unwrap();

    let mut s = session();
    let vox = add_track(&mut s, "Vox");
    let alt = add_track(&mut s, "Alt");
    let item = |s: &mut Session, track: usize| {
        let it = Item::new(0.0, 4.0, Take::from_file(wav.clone()));
        let id = it.id.0;
        s.project.tracks[track].items.push(it);
        id
    };
    let fades = |s: &Session, id: u64| {
        let (_, it) = s.project.find_item(scythe_core::ItemId(id)).unwrap();
        (it.fade_in.auto_length, it.fade_out.auto_length)
    };

    let keep = item(&mut s, 0);
    let muted = item(&mut s, 0);
    ok(&mut s, json!({"cmd": "item.mute", "item": muted, "muted": true}));
    ok(&mut s, json!({"cmd": "item.move", "item": muted, "position": 1.0}));
    assert_eq!(fades(&s, keep).1, 3.0);
    ok(&mut s, json!({"cmd": "item.move", "item": muted, "track": alt}));
    assert_eq!(fades(&s, keep), (0.0, 0.0), "moving the item away ends the crossfade");
    assert!(mix_peak(&s, &pool, 3.5, 3.9) > 0.49);

    ok(&mut s, json!({"cmd": "item.move", "item": muted, "track": vox}));
    assert_eq!(fades(&s, keep).1, 3.0);
    ok(&mut s, json!({"cmd": "project.editing", "auto_crossfade": false}));
    ok(&mut s, json!({"cmd": "item.delete", "item": muted}));
    assert_eq!(fades(&s, keep), (0.0, 0.0), "deleting the item ends the crossfade, auto-crossfade off too");
    assert!(mix_peak(&s, &pool, 3.5, 3.9) > 0.49);

    s.project.tracks[0].items[0].fade_out.auto_length = 2.0;
    let f = ok(&mut s, json!({"cmd": "item.fade", "item": keep, "fade": "out", "auto_length": 0.0}));
    assert_eq!(f["auto_length"], 0.0);
    assert_eq!(fades(&s, keep), (0.0, 0.0));
    let f = ok(&mut s, json!({"cmd": "item.fade", "item": keep, "fade": "in", "auto_length": 0.5}));
    assert_eq!(f["auto_length"], 0.5);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_file_overwritten_in_place_is_read_again() {
    let dir = std::env::temp_dir().join(format!("scythe-overwrite-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("take.wav");
    write_wav(&wav, 48_000, &vec![0.5; 48_000]);
    let mut s = session();
    let first = ok(&mut s, json!({"cmd": "media.import", "paths": [wav]}));
    let item = first["items"][0]["item"].as_u64().unwrap();
    let peak = |s: &mut Session| {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            s.poll();
            let p = ok(s, json!({"cmd": "item.peaks", "item": item, "width": 1}));
            if p["state"] == "ready" || std::time::Instant::now() > deadline {
                return p["max"][0].as_f64().unwrap_or(0.0);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert!((peak(&mut s) - 0.5).abs() < 0.01);

    let overwrite = |level: f32, ahead: u64| {
        write_wav(&wav, 48_000, &vec![level; 48_000]);
        let later = std::time::SystemTime::now() + Duration::from_secs(ahead);
        std::fs::File::options().write(true).open(&wav).unwrap().set_modified(later).unwrap();
    };
    overwrite(0.25, 5);
    ok(&mut s, json!({"cmd": "media.import", "paths": [wav], "track": "take"}));
    assert!((peak(&mut s) - 0.25).abs() < 0.01, "the item plays the new file");

    overwrite(0.125, 10);
    let rate = s.engine.sample_rate();
    let reloaded = s.engine.pool().load(&wav, rate).unwrap();
    assert!((reloaded.peaks().range(0.0, 1000.0).1 - 0.125).abs() < 0.01, "a load reads the new file");
    std::fs::remove_dir_all(&dir).ok();
}

/// The workspace's `clap-test-gain` plugin; `None` until `cargo build -p clap-test-gain`.
fn clap_test_gain() -> Option<Vec<scythe_engine::clap_host::ClapDescriptor>> {
    let target = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let path = ["debug", "release"]
        .iter()
        .map(|p| target.join(p).join(format!("{DLL_PREFIX}clap_test_gain{DLL_SUFFIX}")))
        .find(|p| p.exists())?;
    Some(scythe_engine::clap_host::ClapLibrary::load(&path).ok()?.descriptors())
}

#[test]
fn one_clap_parameter_write_sticks_and_reaches_offline_renders() {
    let Some(descs) = clap_test_gain() else {
        eprintln!("clap-test-gain not built; skipping");
        return;
    };
    let catalog = scythe_engine::plugin_scan::Catalog::fixed();
    catalog.set_clap(descs.clone());
    let mut s = session();
    s.engine.set_plugin_catalog(catalog);
    let t = add_track(&mut s, "Gtr");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "clap:org.scythe.test-gain"}));

    let set = ok(&mut s, json!({"cmd": "fx.param", "track": t, "index": 0, "param": 7, "value": 0.2}));
    assert!((set["value"].as_f64().unwrap() - 0.2).abs() < 1e-6, "{set}");
    let params = ok(&mut s, json!({"cmd": "fx.params", "track": t, "index": 0}));
    assert!((params[0]["value"].as_f64().unwrap() - 0.2).abs() < 1e-6, "{params}");

    // An offline render sets its effects up anew from the project as it is now.
    let project = s.project.clone();
    let mut render = scythe_engine::fx::FxRegistry::new(48_000);
    render.set_clap_plugins(descs);
    let chain = render.chain(Some(project.tracks[0].id), &project.tracks[0].fx);
    let value = chain[0].with(|e| e.param(7)).flatten().map(|(v, _)| v).unwrap();
    assert!((value - 0.2).abs() < 1e-6, "the render instance plays {value}");
}

#[test]
fn unknown_fields_are_reported_as_ignored() {
    let ignored = |command: Value| api::parse(command.clone()).unwrap_or_else(|e| panic!("{command}: {e}")).ignored;
    assert_eq!(ignored(json!({"cmd": "track.volume", "track": "Vox", "db": -6.0, "gain": 2})), ["gain"]);
    assert_eq!(ignored(json!({"cmd": "track.volume", "track": "Vox", "db": -6.0})), Vec::<String>::new());
    assert!(ignored(json!({"cmd": "track.phase", "track": "Vox", "invert": false})).is_empty(), "an alias is read");
    assert!(ignored(json!({"cmd": "track.colour", "track": "Vox", "color": null})).is_empty());
    assert!(ignored(json!({"cmd": "track.add", "name": null, "index": null})).is_empty(), "defaults are read");
    assert!(
        ignored(
            json!({"cmd": "fx.bypass", "track": "Vox", "index": 0, "bypassed": true, "chain": "input", "inside": []})
        )
        .is_empty(),
        "flattened fields are read"
    );
    assert_eq!(
        ignored(json!({"cmd": "fx.bypass", "track": "Vox", "index": 0, "bypassed": true, "slot": 2, "chain": "track"})),
        ["slot"]
    );
    let run =
        json!({"cmd": "agents.run", "call": 1, "command": {"cmd": "track.pan", "track": "Vox", "pan": 0, "width": 1}});
    assert_eq!(ignored(run), ["width"], "the command an agent's call runs");
}

#[test]
fn a_toggle_with_an_unknown_field_instead_of_its_value_is_refused() {
    let mut s = session();
    add_track(&mut s, "Vox");
    let e = execute_json(&mut s, json!({"cmd": "track.mute", "track": "Vox", "mute": true})).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert!(e.message.contains("\"mute\"") && e.message.contains("\"muted\""), "{}", e.message);
    assert!(!s.project.tracks[0].muted);
    let e = api::parse(json!({"cmd": "track.phase", "track": "Vox", "inverted": false})).unwrap_err();
    assert!(e.message.contains("\"inverted\"") && e.message.contains("\"phase\""), "{}", e.message);
    let run = json!({"cmd": "agents.run", "call": 1, "command": {"cmd": "fx.offline", "track": "Vox", "index": 0, "on": false}});
    assert!(api::parse(run).is_err(), "the command an agent's call runs");

    ok(&mut s, json!({"cmd": "track.mute", "track": "Vox"}));
    assert!(s.project.tracks[0].muted, "a plain toggle still toggles");
    let parsed = api::parse(json!({"cmd": "track.mute", "track": "Vox", "muted": false, "note": "x"})).unwrap();
    assert_eq!(parsed.ignored, ["note"]);
    api::execute(&mut s, parsed.command).unwrap();
    assert!(!s.project.tracks[0].muted);
    ok(&mut s, json!({"cmd": "track.phase", "track": "Vox", "invert": true}));
    assert!(s.project.tracks[0].phase);
}

#[test]
fn the_snapshot_tells_the_device_project_and_render_rates_apart() {
    let mut s = session();
    let rates = |s: &mut Session| {
        let snap = ok(s, json!({"cmd": "project.snapshot"}));
        (snap["sample_rate"].clone(), snap["project_sample_rate"].clone(), snap["render_sample_rate"].clone())
    };
    assert_eq!(rates(&mut s), (json!(48_000), Value::Null, json!(44_100)));
    s.project.sample_rate = Some(44_100);
    assert_eq!(rates(&mut s), (json!(48_000), json!(44_100), json!(44_100)));
    ok(&mut s, json!({"cmd": "render.settings", "sample_rate": 96_000}));
    assert_eq!(rates(&mut s), (json!(48_000), json!(44_100), json!(96_000)));
}

fn clap_gain_session() -> Option<Session> {
    let descs = clap_test_gain()?;
    let catalog = scythe_engine::plugin_scan::Catalog::fixed();
    catalog.set_clap(descs);
    let mut s = session();
    s.engine.set_plugin_catalog(catalog);
    Some(s)
}

#[test]
fn clap_parameter_envelopes_are_stored_as_reaper_stores_them() {
    let Some(mut s) = clap_gain_session() else {
        eprintln!("clap-test-gain not built; skipping");
        return;
    };
    let t = add_track(&mut s, "Gtr");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "clap:org.scythe.test-gain"}));
    ok(&mut s, json!({"cmd": "envelope.point_add", "track": t, "envelope": "fx:0:1", "time": 1.0, "value": 3.0}));
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("<PARMENV 1:9 0 4 2 "), "the boost's index and id, its range and its middle: {text}");
    assert!(text.contains("PT 1 3 "), "{text}");
}

/// An envelope made on an offline CLAP slot spans the parameter's own range too: on 0..1 it
/// would read as one an older Scythe stored and be converted again on the next load.
#[test]
fn clap_parameter_envelopes_on_offline_slots_span_the_parameters_range() {
    let Some(mut s) = clap_gain_session() else {
        eprintln!("clap-test-gain not built; skipping");
        return;
    };
    let source = add_track(&mut s, "Source");
    ok(&mut s, json!({"cmd": "fx.add", "track": source, "plugin": "clap:org.scythe.test-gain"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": source, "plugin": "builtin:scythe-eq"}));
    let mut slots = s.project.tracks[0].fx.clone();
    slots.iter_mut().for_each(|slot| slot.set_offline(true));
    let t = add_track(&mut s, "Gtr");
    s.edit("Offline effects", |p| p.tracks[1].fx = slots);
    ok(&mut s, json!({"cmd": "envelope.point_add", "track": t, "envelope": "fx:0:1", "time": 1.0, "value": 3.0}));
    ok(&mut s, json!({"cmd": "envelope.point_add", "track": t, "envelope": "fx:1:2", "time": 1.0, "value": 440.0}));
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("<PARMENV 1:9 0 4 2 "), "the boost's range: {text}");
    assert!(text.contains("<PARMENV 2:2 10 30000 15005 "), "the band's frequency range: {text}");
}

/// Modulation and learn on a CLAP plugin's parameter name it by index and id, as REAPER does,
/// so they stay on the parameter if the plugin lists its parameters in another order.
#[test]
fn clap_parameter_modulation_and_learn_are_named_by_id() {
    let Some(mut s) = clap_gain_session() else {
        eprintln!("clap-test-gain not built; skipping");
        return;
    };
    let t = add_track(&mut s, "Gtr");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "clap:org.scythe.test-gain"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:scythe-eq"}));
    ok(&mut s, json!({"cmd": "fx.modulation.set", "track": t, "index": 0, "param": 1, "base": 2.0}));
    ok(&mut s, json!({"cmd": "fx.modulation.set", "track": t, "index": 1, "param": 2, "base": 440.0}));
    ok(
        &mut s,
        json!({"cmd": "fx.learn.set", "track": t, "index": 0, "param": 0, "midi": {"type": "cc", "number": 7, "channel": 1}}),
    );
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("<PROGRAMENV 1:9 0"), "{text}");
    assert!(text.contains("<PROGRAMENV 2:2 0"), "{text}");
    assert!(text.contains("PARMLEARN 0:7 "), "{text}");
}

/// A link from a CLAP parameter names it by index and id, as REAPER 7.73 wrote one
/// (`PLINK 0.5 0:-1 3:3 0.1 ""`).
#[test]
fn a_link_from_a_clap_parameter_names_it_by_index_and_id() {
    let Some(mut s) = clap_gain_session() else {
        eprintln!("clap-test-gain not built; skipping");
        return;
    };
    let t = add_track(&mut s, "Gtr");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "clap:org.scythe.test-gain"}));
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "builtin:scythe-eq"}));
    ok(
        &mut s,
        json!({"cmd": "fx.modulation.set", "track": t, "index": 1, "param": 3, "link": {"fx": 0, "param": 1, "scale": 0.5}}),
    );
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    assert!(text.contains("PLINK 0.5 0:-1 1:9 0 \"\""), "{text}");
}

/// The workspace's `vst3-test-plugin` laid out as a `.vst3` bundle in `dir`, scanned.
fn vst3_test_plugins(dir: &std::path::Path) -> Option<Vec<scythe_engine::vst3_host::Vst3Info>> {
    let target = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let lib = ["debug", "release"]
        .iter()
        .map(|p| target.join(p).join(format!("{DLL_PREFIX}vst3_test_plugin{DLL_SUFFIX}")))
        .find(|p| p.exists())?;
    let contents = dir.join("Scythe Test.vst3/Contents");
    let (bin, file) = if cfg!(windows) {
        (contents.join(format!("{}-win", std::env::consts::ARCH)), "Scythe Test.vst3")
    } else if cfg!(target_os = "macos") {
        (contents.join("MacOS"), "Scythe Test")
    } else {
        (contents.join(format!("{}-linux", std::env::consts::ARCH)), "Scythe Test.so")
    };
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(lib, bin.join(file)).unwrap();
    Some(scythe_engine::vst3_host::scan(&[dir.to_path_buf()]))
}

/// REAPER 7.73 names a VST3 parameter's modulation, learn and envelope by index and parameter
/// id, as for CLAP (measured: `PARMLEARN 17:22`, `<PROGRAMENV 18:23`, `<PARMENV 17:22 0 1`).
#[test]
fn vst3_parameter_modulation_learn_and_envelopes_are_named_by_index_and_id() {
    let dir = std::env::temp_dir().join(format!("scythe-vst3-learn-{}", std::process::id()));
    let Some(plugins) = vst3_test_plugins(&dir) else {
        eprintln!("vst3-test-plugin not built; skipping");
        return;
    };
    let catalog = scythe_engine::plugin_scan::Catalog::fixed();
    catalog.set_vst3(plugins);
    let mut s = session();
    s.engine.set_plugin_catalog(catalog);
    let t = add_track(&mut s, "Gtr");
    ok(&mut s, json!({"cmd": "fx.add", "track": t, "plugin": "vst3:Test Gain"}));
    ok(&mut s, json!({"cmd": "fx.modulation.set", "track": t, "index": 0, "param": 0, "base": 0.5}));
    ok(
        &mut s,
        json!({"cmd": "fx.learn.set", "track": t, "index": 0, "param": 0, "midi": {"type": "cc", "number": 7, "channel": 1}}),
    );
    ok(&mut s, json!({"cmd": "envelope.point_add", "track": t, "envelope": "fx:0:0", "time": 1.0, "value": 0.25}));
    let text = scythe_core::rpp::project_to_rpp(&s.project);
    std::fs::remove_dir_all(&dir).ok();
    assert!(text.contains("<PROGRAMENV 0:3 0"), "{text}");
    assert!(text.contains("PARMLEARN 0:3 1968 0"), "{text}");
    assert!(text.contains("<PARMENV 0:3 0 1 "), "{text}");
}

/// A Scythe project from before the format revision holds the boost's envelope and modulation
/// baseline on 0..1; opening it moves them to the boost's 0..4, also in an offline slot, once
/// and before any undo step. The same file from REAPER stays as it is.
#[test]
fn an_old_project_s_clap_automation_moves_to_the_parameters_units_when_it_opens() {
    let Some(mut s) = clap_gain_session() else {
        eprintln!("clap-test-gain not built; skipping");
        return;
    };
    let slot = |bypass: &str, guid: &str| {
        format!(
            "      BYPASS {bypass}\n      <CLAP \"CLAP: Test Gain (Scythe)\" org.scythe.test-gain \"\"\n        CFG 4 0 0 \"\"\n      >\n      FXID {guid}\n      <PARMENV 1 0 1 0.25 \"Boost\"\n        ACT 1 -1\n        PT 0 0.25 0\n        PT 1 0.75 0\n      >\n      <PROGRAMENV 0 0 \"Gain\"\n        PARAMBASE 0.5\n        LFO 1\n        LFOWT 0.1 1\n      >\n      <PROGRAMENV 1 0 \"Boost\"\n        PARAMBASE 0.5\n        LFO 1\n        LFOWT 0.1 1\n      >\n      WAK 0 0\n"
        )
    };
    let text = |version: &str| {
        format!(
            "<REAPER_PROJECT 0.1 \"{version}\" 0\n  <TRACK\n    NAME Gtr\n    <FXCHAIN\n{}{}    >\n  >\n>\n",
            slot("0 0 0", "{11111111-2222-3333-4444-555555555555}"),
            slot("0 1 0", "{11111111-2222-3333-4444-666666666666}")
        )
    };
    let dir = std::env::temp_dir().join(format!("scythe-clap-upgrade-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (old, reaper) = (dir.join("old.RPP"), dir.join("reaper.RPP"));
    std::fs::write(&old, text("scythe-0.1.0")).unwrap();
    std::fs::write(&reaper, text("7.73/linux-x86_64")).unwrap();

    s.open_path(&old).unwrap();
    for slot in &s.project.tracks[0].fx {
        let env = slot.parameter_envelope("1").unwrap();
        assert_eq!((env.spec.as_str(), env.min, env.max), ("1:9", 0.0, 4.0));
        let values: Vec<f64> = env.envelope.points.iter().map(|p| p.value).collect();
        assert_eq!(values, [1.0, 3.0]);
        let bases: Vec<f64> = scythe_core::modulation::modulations(slot).iter().map(|m| m.base).collect();
        assert_eq!(bases, [0.5, 2.0], "the 0..1 gain reads the same");
    }
    assert_eq!(s.history.undo_label(), None, "the conversion is no undo step");
    let automation = |p: &scythe_core::Project| -> Vec<_> {
        let fx = &p.tracks[0].fx;
        fx.iter().map(|s| (s.parameter_envelopes(), scythe_core::modulation::modulations(s))).collect()
    };
    let converted = automation(&s.project);
    s.save_to(&old).unwrap();
    s.open_path(&old).unwrap();
    assert_eq!(automation(&s.project), converted, "a saved project is not converted again");

    s.open_path(&reaper).unwrap();
    let before = scythe_core::rpp::read_project(&reaper).unwrap();
    assert_eq!(s.project.tracks[0].fx, before.tracks[0].fx, "REAPER's own file stays as it is");
    std::fs::remove_dir_all(&dir).ok();
}

/// Opening an older Scythe's project whose CLAP plugin is missing tells which effects' modulation
/// stays as stored, as nothing marks it as old once the project is saved.
#[test]
fn an_old_project_tells_the_modulation_a_missing_plugin_leaves_as_stored() {
    let mut s = session();
    let text = "<REAPER_PROJECT 0.1 \"scythe-0.1.0\" 0\n  <TRACK\n    NAME Gtr\n    <FXCHAIN\n      BYPASS 0 0 0\n      <CLAP \"CLAP: Gone (Nobody)\" org.nobody.gone \"\"\n        CFG 4 0 0 \"\"\n      >\n      FXID {11111111-2222-3333-4444-555555555555}\n      <PROGRAMENV 1 0 \"Boost\"\n        PARAMBASE 0.5\n        LFO 1\n      >\n      WAK 0 0\n    >\n  >\n>\n";
    let dir = std::env::temp_dir().join(format!("scythe-clap-missing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("old.RPP");
    std::fs::write(&path, text).unwrap();
    s.take_notices();
    s.open_path(&path).unwrap();
    let notices = s.take_notices();
    assert!(notices.iter().any(|n| n.starts_with("Modulation of CLAP: Gone (Nobody) stays")), "{notices:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// ScyEQ-Pro's modulation baselines and pooled automation items were log-normalised in projects
/// from before the format revision, with no range to tell them by: the writer does. A baseline
/// of 0.25 on the first band's frequency is 74 Hz after opening an old Scythe file, and stays
/// 0.25 (the range's bottom, 10 Hz) in REAPER's.
#[test]
fn an_old_project_s_scyeq_baselines_move_to_the_parameters_units_when_it_opens() {
    use scythe_engine::scythe_eq::params;
    let mut project = scythe_core::Project::default();
    let mut track = scythe_core::Track::new("Vox");
    let mut slot = scythe_engine::scythe_eq::slot(None);
    let mut m = scythe_core::modulation::ParamModulation::new("2", "Freq", 0.25);
    m.lfo.active = true;
    m.lfo.strength = 0.1;
    scythe_core::modulation::set_modulation(&mut slot, &m);
    track.fx.push(slot);
    project.tracks.push(track);
    let text = scythe_core::rpp::project_to_rpp(&project);
    let header = text.lines().next().unwrap().to_owned();
    let dir = std::env::temp_dir().join(format!("scythe-scyeq-upgrade-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (old, reaper) = (dir.join("old.RPP"), dir.join("reaper.RPP"));
    std::fs::write(&old, text.replacen(&header, "<REAPER_PROJECT 0.1 \"scythe-0.1.0\" 0", 1)).unwrap();
    std::fs::write(&reaper, text.replacen(&header, "<REAPER_PROJECT 0.1 \"7.73/linux-x86_64\" 0 0", 1)).unwrap();

    let mut s = session();
    let base = |s: &Session| scythe_core::modulation::modulation(&s.project.tracks[0].fx[0], 2).unwrap().base;
    s.open_path(&old).unwrap();
    assert!((base(&s) - params::from_normalized(2, 0.25)).abs() < 1e-3, "{}", base(&s));
    s.open_path(&reaper).unwrap();
    assert_eq!(base(&s), 0.25);
    std::fs::remove_dir_all(&dir).ok();
}

mod tuners {
    use std::time::Instant;

    use scythe_core::FxSlot;
    use scythe_core::rpp::{Chunk, Node};
    use scythe_engine::stock::reatune::DEFAULTS;
    use scythe_session::access::{self, Scope};

    use super::*;

    fn reatune() -> FxSlot {
        let stock = scythe_engine::stock::by_name("ReaTune").unwrap();
        let state: Vec<u8> = DEFAULTS.iter().flat_map(|w| w.to_le_bytes()).collect();
        let id = format!("{}<{}>", stock.vst_id, stock.guid);
        let mut chunk = Chunk::new("VST", &[&stock.display(), stock.file, "0", "", &id, ""]);
        for line in scythe_engine::builtin::vst_lines(stock.vst_id, &state) {
            chunk.line([line]);
        }
        FxSlot {
            name: stock.display(),
            enabled: true,
            raw: vec![Node::Line("BYPASS 0 0 0".into()), Node::Chunk(chunk)],
        }
    }

    /// An unnamed track with a ReaTune hearing a 220 Hz tone, and a track without one.
    fn tuned(dir: &std::path::Path) -> Session {
        std::fs::create_dir_all(dir).unwrap();
        let wav = dir.join("a3.wav");
        let rate = 48_000u32;
        let tone: Vec<f32> =
            (0..rate * 4).map(|n| 0.3 * (std::f32::consts::TAU * 220.0 * n as f32 / rate as f32).sin()).collect();
        write_wav(&wav, rate, &tone);
        let pool = Arc::new(MediaPool::with_resample(ResampleMode::PLAYBACK));
        let mut s = Session::new(Engine::start_null(pool, rate, None));
        add_track(&mut s, "");
        add_track(&mut s, "Keys");
        ok(&mut s, json!({"cmd": "mix.create", "musician": "Drummer", "own": ["Keys"]}));
        s.edit("Add a tuner", |p| {
            p.tracks[0].items.push(Item::new(0.0, 4.0, Take::from_file(wav.clone())));
            p.tracks[0].fx.push(reatune());
        });
        s
    }

    fn read(s: &mut Session, scope: &Scope, watch: bool) -> Value {
        access::run(s, scope, serde_json::from_value(json!({"cmd": "tuner.read", "watch": watch})).unwrap())
            .unwrap_or_else(|e| panic!("{scope:?}: {e}"))
    }

    #[test]
    fn a_tuner_reads_the_note_it_hears() {
        let dir = std::env::temp_dir().join(format!("scythe-tuner-{}", std::process::id()));
        let mut s = tuned(&dir);
        let silent = read(&mut s, &Scope::Admin, false);
        let tuners = silent["tuners"].as_array().unwrap();
        assert_eq!(tuners.len(), 1, "{silent}");
        assert_eq!(
            (&tuners[0]["track_index"], &tuners[0]["track_name"], &tuners[0]["chain"], &tuners[0]["fx_index"]),
            (&json!(0), &json!(""), &json!("track"), &json!(0))
        );
        assert_eq!(tuners[0]["pitch"], Value::Null, "silence has no pitch");

        ok(&mut s, json!({"cmd": "transport.play"}));
        // The first window holding the tone also holds the silence before it.
        let start = Instant::now();
        let mut heard = None;
        let pitch = loop {
            s.poll();
            let pitch = read(&mut s, &Scope::Stage, false)["tuners"][0]["pitch"].clone();
            if !pitch.is_null() {
                heard.get_or_insert_with(Instant::now);
            }
            if heard.is_some_and(|at| at.elapsed() > Duration::from_millis(300))
                || start.elapsed() > Duration::from_secs(5)
            {
                break pitch;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        ok(&mut s, json!({"cmd": "transport.stop"}));
        assert_eq!(pitch["note"], "A3", "{pitch}");
        assert_eq!(pitch["midi"], 57);
        assert!(pitch["cents"].as_f64().unwrap().abs() < 3.0, "{pitch}");
        assert!((pitch["hz"].as_f64().unwrap() - 220.0).abs() < 0.5, "{pitch}");

        s.edit("Bypass the tuner", |p| p.tracks[0].fx[0].enabled = false);
        assert_eq!(read(&mut s, &Scope::Admin, false)["tuners"][0]["pitch"], Value::Null);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_stage_and_musicians_watch_the_tuners() {
        let dir = std::env::temp_dir().join(format!("scythe-tuner-watch-{}", std::process::id()));
        let mut s = tuned(&dir);
        let events: Arc<Mutex<Vec<Event>>> = Arc::default();
        let seen = events.clone();
        let (_handle, mut pump) =
            control::channel(Arc::new(|| {}), Arc::new(move |e: &Event| seen.lock().unwrap().push(e.clone())));
        pump.wait(&mut s, Duration::from_millis(120));
        let tuner = |events: &Arc<Mutex<Vec<Event>>>| {
            events.lock().unwrap().iter().find(|e| matches!(e, Event::Tuner(_))).cloned()
        };
        assert!(tuner(&events).is_none(), "nobody watches yet");

        let drummer = Scope::Musician { musician: "Drummer".into() };
        assert_eq!(read(&mut s, &drummer, true)["tuners"].as_array().map(Vec::len), Some(1));
        for _ in 0..3 {
            pump.wait(&mut s, Duration::from_millis(60));
        }
        let Some(event) = tuner(&events) else { panic!("watching sends the tuner event") };
        let Event::Tuner(t) = &event else { unreachable!() };
        assert_eq!(t.tuners.len(), 1);
        assert_eq!(t.tuners[0].track_index, 0);
        for scope in [&Scope::Admin, &Scope::Stage, &drummer] {
            assert!(scope.event(&event).is_some(), "{scope:?}");
        }
        assert_eq!(read(&mut s, &Scope::Stage, false)["tuners"].as_array().map(Vec::len), Some(1));
        std::fs::remove_dir_all(&dir).ok();
    }
}
