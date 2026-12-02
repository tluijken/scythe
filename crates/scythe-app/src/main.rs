// A release build opens no console window of its own; `attach_console` gives the output to the
// terminal it was started from.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod commands;
mod demo;
mod dialog;
mod editor_host;
mod file_dialog;
mod fx_preset;
mod keys;
mod live;
#[cfg(any(windows, test))]
mod main_window;
mod nam;
mod ninjam_login;
mod palette;
mod plugin_window;
mod pump;
mod remote;
mod script;
mod script_host;
mod theme;
mod ui;

#[cfg(all(test, feature = "itest"))]
mod itest;

use std::path::PathBuf;

struct Shell {
    /// Runs the control API's commands and events, the control surfaces (OSC devices, Mackie
    /// Control, HUI), marker actions and automation between frames.
    _pump: pump::Pump,
    /// The control API, when `--control` or the preferences serve it; dropped (and stopped)
    /// with the window.
    _control: Option<scythe_server::ControlServer>,
    /// The Wi-Fi hotspot the preferences start with the control API; off again with the window.
    _hotspot: Option<remote::Hotspot>,
    app: app::ScytheApp,
    /// ReaScripts from the command line, run once the window has drawn: a dialog they open
    /// blocks the window until answered.
    scripts: Vec<PathBuf>,
    profile: Option<FrameProfile>,
    /// Until the devices chosen at start are open (on the device thread, while the window comes
    /// up): whether `--play` waits to start playback then.
    starting: Option<bool>,
}

/// Frames per second and the time `ui` takes, printed every second when `SCYTHE_UI_PROFILE`
/// is set.
struct FrameProfile {
    since: std::time::Instant,
    frames: u32,
    busy: std::time::Duration,
    longest: std::time::Duration,
}

impl FrameProfile {
    fn from_env() -> Option<Self> {
        std::env::var_os("SCYTHE_UI_PROFILE").map(|_| Self::new())
    }

    fn new() -> Self {
        Self { since: std::time::Instant::now(), frames: 0, busy: Default::default(), longest: Default::default() }
    }

    fn frame(&mut self, took: std::time::Duration) {
        self.frames += 1;
        self.busy += took;
        self.longest = self.longest.max(took);
        if self.since.elapsed() >= std::time::Duration::from_secs(1) {
            let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
            eprintln!(
                "ui: {} frames/s, {:.2} ms per frame, longest {:.2} ms",
                self.frames,
                ms(self.busy) / self.frames as f64,
                ms(self.longest)
            );
            *self = Self::new();
        }
    }
}

impl eframe::App for Shell {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let started = std::time::Instant::now();
        let ctx = ui.ctx().clone();
        self.app.session.acquire();
        self.app.poll();
        if self.app.opening_devices().is_none()
            && let Some(play) = self.starting.take()
        {
            let info = self.app.engine.info();
            eprintln!(
                "audio: {} @ {} Hz{}",
                info.name,
                info.sample_rate,
                info.fallback_reason.as_ref().map(|r| format!(" (fallback: {r})")).unwrap_or_default()
            );
            if play {
                self.app.toggle_play();
            }
        }
        let active = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        self.app.idle_audio(active);
        if ctx.cumulative_frame_nr() > 0 {
            for script in std::mem::take(&mut self.scripts) {
                self.app.run_script(&script);
            }
        }
        ui::frame(&mut self.app, ui);
        let moving =
            self.app.is_playing() || self.app.is_recording() || self.app.meters_moving() || self.app.busy.is_some();
        let listening = self.app.project.tracks.iter().any(|t| t.armed)
            || self.app.opening_devices().is_some()
            || self.app.waiting_for_device()
            || self.app.media_loading();
        self.app.session.release();
        // The playhead, clock and meters move at a steady rate while anything plays or rings
        // out; otherwise a few frames a second keep the status current while input can arrive,
        // and one a second when it cannot. Input and changes from the pump or the control API
        // wake the window on their own.
        ctx.request_repaint_after(if moving {
            ui::MOVING_FRAME
        } else if listening {
            ui::IDLE_FRAME
        } else {
            ui::QUIET_FRAME
        });
        if let Some(p) = &mut self.profile {
            p.frame(started.elapsed());
        }
    }
}

/// Renders a whole project to a 24-bit WAV without opening a window.
fn render_headless(
    project: &std::path::Path,
    out: &std::path::Path,
    range: Option<scythe_core::TimeRange>,
) -> Result<(), String> {
    let project = scythe_engine::upgrade::read_project(project).map_err(|e| e.to_string())?;
    let rate = scythe_core::render_settings::RenderSettings::from_project(&project).render_rate(&project);
    let range = range.unwrap_or_else(|| scythe_core::TimeRange::new(0.0, project.length()));
    let pool = scythe_session::render::load_media(&project, rate, Default::default(), &[range]);
    let started = std::time::Instant::now();
    use scythe_engine::bounce::{BitDepth, Encoding, Finish, bounce_finished};
    let finish = Finish { network: true, ..Finish::default() };
    bounce_finished(&project, &pool, range, rate, 2, Encoding::wav(BitDepth::Int24), out, finish, |_| {})
        .map_err(|e| e.to_string())?;
    eprintln!("rendered {:.1} s in {:.1} s to {}", range.length(), started.elapsed().as_secs_f64(), out.display());
    Ok(())
}

/// Draws through Direct3D 12 instead of wgpu's first pick, Vulkan, unless `WGPU_BACKEND` names
/// another: older Intel graphics drivers (igvk64.dll) crash the moment Vulkan opens the window,
/// and Direct3D is what every Windows graphics driver is tested with.
#[cfg(windows)]
fn prefer_direct3d() {
    if std::env::var_os("WGPU_BACKEND").is_none() {
        // SAFETY: the first thing main does, before any thread is started.
        unsafe { std::env::set_var("WGPU_BACKEND", "dx12") };
    }
}

/// The control API to serve beside the window: `--control ADDR` (or `SCYTHE_CONTROL`), with
/// `--control-token` (or `SCYTHE_CONTROL_TOKEN`) for clients to present.
fn control_config(args: &[String]) -> Result<Option<scythe_server::ServerConfig>, String> {
    let value = |name: &str| {
        let prefix = format!("{name}=");
        args.iter().enumerate().find_map(|(i, a)| match a.strip_prefix(&prefix) {
            Some(v) => Some(v.to_owned()),
            None if a == name => args.get(i + 1).cloned(),
            None => None,
        })
    };
    let Some(addr) = value("--control").or_else(|| std::env::var("SCYTHE_CONTROL").ok()).filter(|a| a != "off") else {
        return Ok(None);
    };
    let addr = addr.parse().map_err(|_| format!("--control takes an address like 0.0.0.0:8770, not {addr}"))?;
    let token =
        value("--control-token").or_else(|| std::env::var("SCYTHE_CONTROL_TOKEN").ok()).filter(|t| !t.is_empty());
    let config = scythe_server::ServerConfig {
        access_file: scythe_server::access::default_file(),
        ..scythe_server::ServerConfig::new(addr, token)
    };
    if config.is_public() && config.token.is_none() {
        eprintln!("warning: the control API at {addr} takes commands from anyone on the network; set a token");
    }
    Ok(Some(config))
}

/// The devices to open: the ones saved in the preferences, with the command line's audio
/// flags over them. Naming another audio system drops the saved devices, which belong to the
/// saved one.
fn devices_for(flags: &scythe_server::config::AudioConfig, no_input: bool) -> scythe_engine::DeviceRequest {
    let saved = std::fs::read_to_string(scythe_session::preferences_path()).unwrap_or_default();
    let saved = scythe_session::audio::request_from_prefs(&scythe_core::prefs::Preferences::parse(&saved).audio);
    overlay(saved, flags, no_input)
}

fn overlay(
    mut r: scythe_engine::DeviceRequest,
    flags: &scythe_server::config::AudioConfig,
    no_input: bool,
) -> scythe_engine::DeviceRequest {
    if let Some(host) = &flags.host {
        if !r.host.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(host)) {
            (r.output, r.input) = (None, None);
        }
        r.host = Some(host.clone());
    }
    r.output = flags.output.clone().or(r.output);
    r.input = flags.input.clone().or(r.input);
    r.sample_rate = flags.sample_rate.or(r.sample_rate);
    r.buffer_size = flags.buffer_size.or(r.buffer_size);
    r.periods = flags.periods.or(r.periods);
    r.output_channels = flags.output_channels.or(r.output_channels);
    r.input_channels = flags.input_channels.or(r.input_channels);
    r.no_input = no_input;
    r
}

fn is_script(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["lua", "eel", "py"].iter().any(|s| e.eq_ignore_ascii_case(s)))
}

const USAGE: &str = "\
usage: scythe-app [project.RPP] [script.lua|.eel|.py ...] [options]
       scythe-app --headless [project.RPP] [scythe-server options]

  --demo                 open the demo song
  --play                 start playback once the project is open
  --view=START-END       open zoomed to a range in seconds
  --setlist              open on the setlist page
  --null-audio           open no audio device
  --no-input             never open an audio or MIDI input
  --audio-host NAME      audio host (ALSA, JACK, ...), and the other device options of scythe-server
  --list-devices         print the audio devices, and exit (with --all: every name the hosts know)
  --control ADDR         serve the control API at ADDR (also SCYTHE_CONTROL)
  --control-token TOKEN  the token its clients present (also SCYTHE_CONTROL_TOKEN)
  --render=OUT.wav       render the project to a 24-bit WAV without a window (--range=START-END)
  --render-project       render the project with its own render settings, and exit
  --render-queue [DIR]   render every project in REAPER's render queue, and exit
  --headless             run as scythe-server: a session without a window
  --version              print the version, and exit
  --help                 print this help, and exit
";

/// Gives a GUI-subsystem build the console of the terminal it was started from, so its output
/// and logs reach it; started from Explorer there is none and nothing changes.
#[cfg(all(windows, not(debug_assertions)))]
fn attach_console() {
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    // SAFETY: only reads and sets up this process's standard handles.
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_null() && GetStdHandle(STD_ERROR_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn app_icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("bundled icon").to_rgba8();
    egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() }
}

fn main() -> eframe::Result {
    #[cfg(windows)]
    prefer_direct3d();
    #[cfg(all(windows, not(debug_assertions)))]
    attach_console();
    if let Some(code) = scythe_engine::plugin_scan::helper_main(&std::env::args().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("scythe-app {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{USAGE}");
        return Ok(());
    }
    if args.first().is_some_and(|a| a == "--script-dialog") {
        dialog::run_child();
        return Ok(());
    }
    scythe_engine::plugin_scan::Catalog::global().snapshot();
    // `--view START-END` (seconds) opens zoomed to that range.
    let view = args.iter().find_map(|a| a.strip_prefix("--view=")).and_then(|v| {
        let (a, b) = v.split_once('-')?;
        Some(scythe_core::TimeRange::new(a.parse().ok()?, b.parse().ok()?))
    });
    if args.iter().any(|a| a == "--headless") {
        let code = scythe_server::headless::main_with_args(&args);
        scythe_engine::plugin_thread::flush();
        std::process::exit(code);
    }
    let control = match control_config(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    // `--control` (`off` too) or SCYTHE_CONTROL go before the preferences' web UI setting.
    let control_from_command_line = args.iter().any(|a| a == "--control" || a.starts_with("--control="))
        || std::env::var_os("SCYTHE_CONTROL").is_some();
    let valued = |i: usize| {
        i > 0 && {
            let flag = args[i - 1].as_str();
            matches!(flag, "--control" | "--control-token") || scythe_server::config::VALUED.contains(&flag)
        }
    };
    if args.iter().any(|a| a == "--list-devices") {
        scythe_server::config::print_devices(args.iter().any(|a| a == "--all"));
        return Ok(());
    }
    let audio = match scythe_server::config::audio_flags(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    // Like REAPER, a ReaScript on the command line runs once the project is open.
    let (scripts, positional): (Vec<PathBuf>, Vec<PathBuf>) = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && !valued(*i))
        .map(|(_, a)| PathBuf::from(a))
        .partition(|p| is_script(p));
    let open = positional.into_iter().next();
    let demo = args.iter().any(|a| a == "--demo") || open.is_none();
    let play = args.iter().any(|a| a == "--play");
    let no_input = args.iter().any(|a| a == "--no-input");
    let null_audio = args.iter().any(|a| a == "--null-audio");
    let setlist = args.iter().any(|a| a == "--setlist");

    if let Some(at) = args.iter().position(|a| a == "--render-queue") {
        let dir = args.get(at + 1).filter(|a| !a.starts_with("--")).map(std::path::PathBuf::from);
        let Some(dir) = dir.or_else(scythe_core::render_queue::default_dir) else {
            eprintln!("--render-queue needs a folder");
            std::process::exit(2);
        };
        let run = scythe_session::render::run_queue(&dir);
        for (queued, e) in &run.failed {
            eprintln!("{}: {e}", queued.display());
        }
        scythe_engine::plugin_thread::flush();
        std::process::exit(if run.failed.is_empty() { 0 } else { 1 });
    }
    if args.iter().any(|a| a == "--render-project") {
        let Some(path) = open.as_deref() else {
            eprintln!("--render-project needs a project file");
            std::process::exit(2);
        };
        let rendered = scythe_session::render::render_project_file(path);
        scythe_engine::plugin_thread::flush();
        match rendered {
            Ok(_) => std::process::exit(0),
            Err(e) => {
                eprintln!("render failed: {e}");
                std::process::exit(1);
            }
        }
    }
    if let Some(out) = args.iter().find_map(|a| a.strip_prefix("--render=")) {
        let Some(path) = open.as_deref() else {
            eprintln!("--render needs a project file");
            std::process::exit(2);
        };
        let range = args.iter().find_map(|a| a.strip_prefix("--range=")).and_then(|v| {
            let (a, b) = v.split_once('-')?;
            Some(scythe_core::TimeRange::new(a.parse().ok()?, b.parse().ok()?))
        });
        let rendered = render_headless(path, std::path::Path::new(out), range);
        scythe_engine::plugin_thread::flush();
        match rendered {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                eprintln!("render failed: {e}");
                std::process::exit(1);
            }
        }
    }

    scythe_engine::realtime::enable();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Scythe")
            .with_inner_size([1440.0, 940.0])
            .with_min_inner_size([900.0, 600.0])
            .with_drag_and_drop(true)
            .with_app_id("scythe")
            .with_icon(app_icon()),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Scythe",
        options,
        Box::new(move |cc| {
            #[cfg(windows)]
            main_window::place(cc);
            theme::install(&cc.egui_ctx);
            if let Some(scale) = std::env::var("SCYTHE_UI_SCALE").ok().and_then(|v| v.parse::<f32>().ok()) {
                cc.egui_ctx.set_zoom_factor(scale.clamp(0.5, 3.0));
            }
            let devices = devices_for(&audio, no_input);
            let mut app = app::ScytheApp::with_devices(cc.egui_ctx.clone(), &devices, null_audio);
            app.load_preferences(scythe_session::preferences_path());
            ui::window::load(&cc.egui_ctx, ui::window::placements_file());
            app.view.setlist = setlist;
            match open {
                Some(path) => app.open_path(&path),
                None if demo => app.load_demo(),
                None => {}
            }
            if view.is_some() {
                app.view.fit = view;
            }
            let starting = Some(play);
            app.session.script_runner = Some(crate::script_host::control_runner());
            let doorbell = pump::doorbell(&app.session);
            let control = if control_from_command_line {
                control
            } else {
                remote::config(&app.prefs.remote).unwrap_or_else(|e| {
                    app.notify(e);
                    None
                })
            };
            let token = control.as_ref().and_then(|c| c.token.clone());
            let (control, commands) = match control.map(|c| scythe_server::ControlServer::start(c, doorbell.clone())) {
                Some(Ok((server, commands))) => {
                    eprintln!("control API: http://{}/api", server.addr());
                    let from_command_line = control_from_command_line;
                    let addr = server.addr();
                    app.view.control_api = Some(remote::Serving { addr, token, from_command_line, hotspot: None });
                    (Some(server), Some(commands))
                }
                Some(Err(e)) => {
                    app.notify(format!("Control API unavailable: {e}"));
                    (None, None)
                }
                None => (None, None),
            };
            // The hotspot, for a tablet to reach the web UI without a router.
            let remote_prefs = app.prefs.remote.clone();
            let hotspot = if control.is_some() && remote_prefs.hotspot && remote::HOTSPOT_SUPPORTED {
                let password = remote_prefs.hotspot_password.unwrap_or_else(remote::new_password);
                let started =
                    remote::Hotspot::start(scythe_core::prefs::HOTSPOT_SSID, &password).map_err(|e| app.notify(e)).ok();
                if let (Some(_), Some(serving)) = (&started, app.view.control_api.as_mut()) {
                    serving.hotspot = Some(password);
                }
                started
            } else {
                None
            };
            let surfaces = scythe_surface::SurfaceHost::new(doorbell);
            let wake = cc.egui_ctx.clone();
            let pump = pump::Pump::start(
                &app.session,
                surfaces,
                commands,
                std::sync::Arc::new(move || wake.request_repaint()),
            );
            app.session.release();
            let profile = FrameProfile::from_env();
            Ok(Box::new(Shell { _pump: pump, _control: control, _hotspot: hotspot, app, scripts, profile, starting }))
        }),
    );
    scythe_engine::plugin_thread::flush();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn audio_flags_override_the_saved_device() {
        let saved = scythe_engine::DeviceRequest {
            host: Some("ALSA".into()),
            output: Some("hw:CARD=USB,DEV=0".into()),
            sample_rate: Some(44_100),
            output_channels: Some(20),
            ..Default::default()
        };
        let flags =
            scythe_server::config::audio_flags(&args(&["--sample-rate", "48000", "--input-channels=18"])).unwrap();
        let r = overlay(saved.clone(), &flags, false);
        assert_eq!(r.output.as_deref(), Some("hw:CARD=USB,DEV=0"));
        assert_eq!((r.sample_rate, r.output_channels, r.input_channels), (Some(48_000), Some(20), Some(18)));
        let flags = scythe_server::config::audio_flags(&args(&["--audio-host", "JACK"])).unwrap();
        let r = overlay(saved, &flags, true);
        assert_eq!((r.host.as_deref(), r.output.as_deref(), r.no_input), (Some("JACK"), None, true));
        assert!(scythe_server::config::audio_flags(&args(&["--buffer-size", "lots"])).is_err());
    }
}
