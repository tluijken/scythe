//! The audio device the session plays on: chosen in the preferences as REAPER's Preferences >
//! Audio > Device page does, switched while the project stays open, and the names of its
//! channels with the aliases REAPER lets you give them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use scythe_core::ini::Ini;
use scythe_core::prefs::{
    ALIAS_INPUTS, ALIAS_OUTPUTS, AudioDevicePrefs, AudioSystem, CLOSE_INACTIVE, CLOSE_INACTIVE_ARMED, ChannelAliases,
    JACK_NO_CONNECT, JACK_NO_START,
};
use scythe_engine::{DeviceRequest, Engine, MediaPool};

use crate::Session;

/// How long a busy device is waited for: PipeWire lets go of an interface when its node
/// suspends, five seconds after its last stream stops (`session.suspend-timeout-seconds`).
pub const BUSY_WAIT: Duration = Duration::from_secs(7);
/// How often a busy device is tried again while it is waited for.
const BUSY_RETRY: Duration = Duration::from_millis(250);
/// How often the device chosen at start is tried again once the quick retries are over.
const START_RETRY: Duration = Duration::from_secs(5);

/// Opens the devices a request names, for a session with the media pool given; the flag says
/// whether the session's previous device still played when it was asked (it should not).
pub(crate) type Opener = fn(Arc<MediaPool>, &DeviceRequest, bool) -> Result<Engine, String>;

pub(crate) fn open_engine(
    pool: Arc<MediaPool>,
    request: &DeviceRequest,
    _previous_playing: bool,
) -> Result<Engine, String> {
    Engine::open(pool, request)
}

/// Devices being opened on the device thread, so neither the window nor the session pump waits
/// for a driver. Dropping it drops the attempt: one not begun by then opens nothing.
pub(crate) struct Opening {
    answer: std::sync::mpsc::Receiver<Result<Engine, String>>,
    _wanted: Arc<()>,
}

impl std::fmt::Debug for Opening {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opening")
    }
}

impl Opening {
    /// Starts opening `request`; `first` puts it ahead of the enumerations waiting (see
    /// [`scythe_engine::devices::background_first`]), for devices someone chose.
    fn start(session: &Session, request: &DeviceRequest, first: bool) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let wanted = Arc::new(());
        let still_wanted = Arc::downgrade(&wanted);
        let (opener, pool, request) = (session.opener, session.engine.pool().clone(), request.clone());
        let (playing, wake) = (!session.engine.health().silent, session.waker.clone());
        let job = move || {
            if still_wanted.upgrade().is_none() {
                return;
            }
            if tx.send(opener(pool, &request, playing)).is_ok() {
                wake();
            }
        };
        if first {
            scythe_engine::devices::background_first(job);
        } else {
            scythe_engine::devices::background(job);
        }
        Self { answer: rx, _wanted: wanted }
    }

    /// The engine on the opened devices, or why they did not open, once the thread is done.
    fn answered(&self) -> Option<Result<Engine, String>> {
        match self.answer.try_recv() {
            Ok(opened) => Some(opened),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("the audio driver failed".into())),
        }
    }

    fn wait(self) -> Result<Engine, String> {
        self.answer.recv().unwrap_or_else(|_| Err("the audio driver failed".into()))
    }
}

/// A switch of the audio device whose devices are being opened.
#[derive(Debug)]
pub(crate) struct Change {
    opening: Opening,
    request: DeviceRequest,
    save: bool,
    /// What to go back to if the device stays busy.
    previous: DeviceRequest,
    purpose: Purpose,
}

/// Who asked for a switch, which decides where its outcome goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Apply or Retry in the window: [`Session::take_device_change`] says how it went.
    Window,
    /// `audio.set_device`, whose answer waits for it ([`Session::take_api_device_change`]).
    Api,
    /// A project asking for its own rate.
    ProjectRate(u32),
    /// Going back to the devices of a switch that failed, which nobody waits for.
    Revert,
    /// The devices chosen at start.
    Start,
}

/// How the previous devices come back when a switch fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Previous {
    /// At once, the caller waiting.
    Now,
    /// On the device thread.
    Later,
    /// Not: the switch was itself going back to them.
    Not,
}

/// A device switch waiting for its busy device.
#[derive(Debug)]
pub(crate) struct Switch {
    request: DeviceRequest,
    /// What to go back to when the wait ends without the device; none at start.
    previous: Option<DeviceRequest>,
    /// Save the choice once it opens.
    save: bool,
    until: Instant,
    next: Instant,
    /// The failure went to the error window already.
    reported: bool,
    /// The try under way.
    attempt: Option<Opening>,
}

/// The devices `prefs` choose (no choice is the system default).
pub fn request_from_prefs(prefs: &AudioDevicePrefs) -> DeviceRequest {
    let Some(system) = prefs.system else { return DeviceRequest::default() };
    let channels = |n: Option<u32>| n.map(|n| n.min(u16::MAX as u32) as u16);
    let mut request = DeviceRequest {
        host: Some(system.host().to_owned()),
        sample_rate: prefs.sample_rate,
        buffer_size: prefs.block_size,
        periods: prefs.periods,
        output_channels: channels(prefs.output_channels),
        input_channels: channels(prefs.input_channels),
        ..Default::default()
    };
    if system == AudioSystem::Alsa {
        request.output = prefs.output_device.clone();
        request.input = prefs.input_device.clone();
    }
    if system != AudioSystem::Jack {
        request.bits = prefs.bits.map(|b| b as u16);
    }
    match system {
        AudioSystem::Alsa => {}
        // REAPER opens its PulseAudio streams as 32-bit integer, its page offering no bit depth.
        AudioSystem::PulseAudio => request.bits = Some(prefs.bits.unwrap_or(32) as u16),
        AudioSystem::Jack => {
            request.sample_rate = None;
            let options = prefs.jack_options.unwrap_or(JACK_NO_START);
            request.jack_start = (options & JACK_NO_START == 0).then(|| prefs.jack_launch.clone().unwrap_or_default());
            request.jack_no_connect = options & JACK_NO_CONNECT != 0;
        }
        AudioSystem::Dummy => request.input_channels = Some(0),
    }
    request
}

/// REAPER's Preferences > Audio > Buffering as the preferences set it.
pub fn buffering(prefs: &AudioDevicePrefs) -> scythe_engine::ahead::Buffering {
    let default = scythe_engine::ahead::Buffering::default();
    scythe_engine::ahead::Buffering {
        anticipative: prefs.anticipative(),
        render_ahead_ms: prefs.render_ahead_ms.filter(|&ms| ms > 0).unwrap_or(default.render_ahead_ms),
        threads: prefs.work_threads.map_or(0, |n| n as usize),
        live_multiprocessing: prefs.live_fx_multiprocessing.unwrap_or(default.live_multiprocessing),
    }
}

/// What the preferences keep of `request`.
pub fn prefs_from_request(request: &DeviceRequest, keep: &AudioDevicePrefs) -> AudioDevicePrefs {
    let system = match request.host.as_deref() {
        Some(host) => AudioSystem::from_host(host),
        None => Some(AudioSystem::Alsa),
    };
    AudioDevicePrefs {
        system,
        input_device: request.input.clone(),
        output_device: request.output.clone(),
        input_channels: request.input_channels.map(u32::from),
        output_channels: request.output_channels.map(u32::from),
        sample_rate: request.sample_rate,
        block_size: request.buffer_size,
        bits: request.bits.map(u32::from).or(keep.bits),
        periods: request.periods.or(keep.periods),
        ..keep.clone()
    }
}

/// Opens `request`: the engine, and why the device could not be opened. As REAPER does, a
/// device that cannot be opened leaves the audio closed (Scythe's clock runs on silently) rather
/// than playing on another device; the engine looks for it again every few seconds.
pub fn start_engine(pool: Arc<MediaPool>, request: &DeviceRequest) -> (Engine, Option<String>) {
    let engine = Engine::start_with(pool, request);
    // A busy device is waited for by the session; the window shows only if the wait fails.
    let error = engine.info().fallback_reason.clone().filter(|e| !scythe_engine::devices::is_busy(e));
    (engine, error)
}

impl Session {
    /// The devices the preferences choose, as this session would open them.
    pub fn preferred_devices(&self) -> DeviceRequest {
        DeviceRequest { no_input: self.no_input, ..request_from_prefs(&self.prefs.audio) }
    }

    /// Switches to the devices `request` names without closing the project: the transport
    /// stops, effects keep their state, and the media is decoded again when the rate changes.
    /// When they cannot be opened the previous device plays on and the reason comes back.
    /// With `save` the choice goes into the preferences for the next start.
    pub fn change_audio_device(&mut self, request: DeviceRequest, save: bool) -> Result<(), String> {
        self.start_change(request, save, Purpose::Window)?;
        let Change { opening, request, save, previous, .. } = self.changing.take().expect("a switch just began");
        let opened = opening.wait();
        self.settle_change(opened, request, save, previous, Previous::Now)
    }

    /// [`Session::change_audio_device`] without waiting for the devices to open: they open on
    /// the device thread while the window draws on, and [`Session::take_device_change`] says
    /// how it went. A switch asked for meanwhile replaces this one.
    pub fn begin_audio_device_change(&mut self, request: DeviceRequest, save: bool) -> Result<(), String> {
        self.start_change(request, save, Purpose::Window)
    }

    /// `audio.set_device`: [`Session::change_audio_device`], or while the control pump holds
    /// its answer (`defer_api_switch`) a switch that [`Session::take_api_device_change`] ends.
    pub(crate) fn change_audio_device_for_api(&mut self, request: DeviceRequest, save: bool) -> Result<(), String> {
        if self.defer_api_switch {
            self.start_change(request, save, Purpose::Api)
        } else {
            self.change_audio_device(request, save)
        }
    }

    /// Whether a switch for `audio.set_device` is opening its devices.
    pub(crate) fn api_device_change_pending(&self) -> bool {
        self.changing.as_ref().is_some_and(|c| c.purpose == Purpose::Api)
    }

    /// How the last switch for `audio.set_device` went, once.
    pub(crate) fn take_api_device_change(&mut self) -> Option<Result<(), String>> {
        self.api_change_outcome.take()
    }

    /// The devices a switch someone asked for (the window, a project, the control API, the
    /// start) is opening.
    pub fn opening_devices(&self) -> Option<&DeviceRequest> {
        self.changing.as_ref().filter(|c| c.purpose != Purpose::Revert).map(|c| &c.request)
    }

    /// How the last switch begun with [`Session::begin_audio_device_change`] went, once.
    pub fn take_device_change(&mut self) -> Option<Result<(), String>> {
        self.change_outcome.take()
    }

    fn start_change(&mut self, request: DeviceRequest, save: bool, purpose: Purpose) -> Result<(), String> {
        if self.is_recording() {
            return Err("stop recording before changing the audio device".into());
        }
        let request = DeviceRequest { no_input: request.no_input || self.no_input, ..request };
        self.stop();
        self.engine.store_plugin_states(&mut self.project);
        // Many devices allow one stream at a time, so the old one closes before the new opens,
        // and so does any opening of it still under way on the device thread.
        self.engine.release_device();
        self.drop_change(purpose);
        let earlier = self.switching.take().and_then(|s| s.previous);
        let previous = earlier.unwrap_or_else(|| self.engine.devices().clone());
        let opening = Opening::start(self, &request, true);
        self.changing = Some(Change { opening, request, save, previous, purpose });
        Ok(())
    }

    /// Gives up the switch under way for one asked for `by`, telling whoever waits for its
    /// outcome: the control API, or the window unless its own newer switch will answer it.
    fn drop_change(&mut self, by: Purpose) {
        let replaced = || Some(Err("another switch of the audio device replaced this one".into()));
        match self.changing.take().map(|c| c.purpose) {
            Some(Purpose::Api) => self.api_change_outcome = replaced(),
            Some(Purpose::Window) if by != Purpose::Window => self.change_outcome = replaced(),
            _ => {}
        }
    }

    /// Opens the devices chosen at start on the device thread, so the window comes up at once;
    /// the session runs on its silent clock until they play (see [`Session::start_devices`]).
    pub fn begin_start_devices(&mut self, request: DeviceRequest) {
        self.engine.set_devices(request.clone());
        self.drop_change(Purpose::Start);
        let opening = Opening::start(self, &request, true);
        self.changing =
            Some(Change { opening, request: request.clone(), save: false, previous: request, purpose: Purpose::Start });
    }

    /// Plays on the devices a switch opened once the device thread is done (the session polls).
    pub(crate) fn finish_audio_device_change(&mut self) {
        let Some(opened) = self.changing.as_ref().and_then(|c| c.opening.answered()) else { return };
        let Change { request, save, previous, purpose, .. } = self.changing.take().expect("a switch under way");
        if purpose == Purpose::Start {
            self.settle_start(request, opened);
            // A project opened before the devices did and asking for its own rate gets it now.
            self.follow_project_rate();
            return;
        }
        let again = if purpose == Purpose::Revert { Previous::Not } else { Previous::Later };
        let outcome = self.settle_change(opened, request, save, previous, again);
        match (purpose, outcome) {
            (Purpose::Window, outcome) => self.change_outcome = Some(outcome),
            (Purpose::Api, outcome) => self.api_change_outcome = Some(outcome),
            (Purpose::ProjectRate(rate), Err(e)) => {
                self.notify(format!("The project asks for {rate} Hz, which the device does not open at: {e}"));
            }
            (Purpose::Revert, Err(e)) => self.notify(format!("The previous audio device did not come back: {e}")),
            _ => {}
        }
    }

    /// Plays on the devices a switch to `request` `opened`, waits for them when they are busy,
    /// or plays the previous ones again when they failed, as `again` says.
    fn settle_change(
        &mut self,
        opened: Result<Engine, String>,
        request: DeviceRequest,
        save: bool,
        previous: DeviceRequest,
        again: Previous,
    ) -> Result<(), String> {
        match opened {
            Ok(engine) => {
                let rate = self.engine.sample_rate();
                self.install_engine(engine, rate, &request, save);
                Ok(())
            }
            Err(e) if scythe_engine::devices::is_busy(&e) => {
                self.wait_for_device(request, Some(previous), save);
                Ok(())
            }
            Err(e) => {
                match again {
                    Previous::Now => {
                        if let Err(again) = self.engine.reopen_device() {
                            self.notify(format!("The previous audio device did not come back: {again}"));
                        }
                    }
                    Previous::Later => {
                        self.reopen_note = "The previous audio device did not come back";
                        self.engine.reopen_in_background();
                    }
                    Previous::Not => {}
                }
                Err(e)
            }
        }
    }

    /// Waits for the busy device `request` names: it is tried again every quarter second for
    /// [`BUSY_WAIT`] while the session runs silent, then the session goes back to `previous`
    /// (none at start: it stays silent) and the error window says who holds the device.
    pub(crate) fn wait_for_device(&mut self, request: DeviceRequest, previous: Option<DeviceRequest>, save: bool) {
        let message = scythe_engine::devices::waiting_message(&request);
        self.engine.close_device(&message);
        self.notify(message);
        let now = Instant::now();
        self.switching = Some(Switch {
            request,
            previous,
            save,
            until: now + BUSY_WAIT,
            next: now + BUSY_RETRY,
            reported: false,
            attempt: None,
        });
    }

    /// Opens the devices chosen at start. As REAPER does, a device that is busy or missing is
    /// never replaced by the system default: the audio stays closed, the error window says why,
    /// and the device is tried again (every quarter second for a few seconds, then every five)
    /// until it opens.
    pub fn start_devices(&mut self, request: DeviceRequest) {
        self.engine.set_devices(request.clone());
        let opened = (self.opener)(self.engine.pool().clone(), &request, !self.engine.health().silent);
        self.settle_start(request, opened);
    }

    /// Plays on the devices chosen at start that `opened`, or waits for them.
    fn settle_start(&mut self, request: DeviceRequest, opened: Result<Engine, String>) {
        let rate = self.engine.sample_rate();
        match opened {
            Ok(engine) => self.install_engine(engine, rate, &request, false),
            Err(e) if scythe_engine::devices::is_busy(&e) => self.wait_for_device(request, None, false),
            Err(e) => {
                self.engine.close_device(&e);
                self.device_error = Some(e.clone());
                self.notify(e);
                let now = Instant::now();
                self.switching = Some(Switch {
                    request,
                    previous: None,
                    save: false,
                    until: now,
                    next: now + START_RETRY,
                    reported: true,
                    attempt: None,
                });
            }
        }
    }

    /// Whether the system default device plays (through the sound server) because no device
    /// is chosen: no ALSA device, or the PulseAudio system, whose streams go to the default.
    pub fn plays_system_default(&self) -> bool {
        let r = self.engine.devices();
        let host = &self.engine.info().host;
        let alsa_default = r.host.as_deref().is_none_or(|h| h.eq_ignore_ascii_case("ALSA")) && r.output.is_none();
        !host.is_empty() && (host.eq_ignore_ascii_case("PulseAudio") || alsa_default)
    }

    /// Whether a busy device is being waited for.
    pub fn waiting_for_device(&self) -> bool {
        self.switching.is_some()
    }

    /// Why a device could not be opened since the last call, for the error window.
    pub fn take_device_error(&mut self) -> Option<String> {
        self.device_error.take()
    }

    /// Tries the busy device again when it is time (see [`Session::wait_for_device`]), on the
    /// device thread: a later call takes in how the try went.
    pub(crate) fn retry_busy_device(&mut self) {
        let Some(switch) = &self.switching else { return };
        let opened = match &switch.attempt {
            Some(attempt) => attempt.answered(),
            None if Instant::now() >= switch.next => {
                let attempt = Opening::start(self, &switch.request, false);
                if let Some(s) = self.switching.as_mut() {
                    s.attempt = Some(attempt);
                }
                return;
            }
            None => return,
        };
        let Some(opened) = opened else { return };
        let Some(switch) = self.switching.take() else { return };
        let switch = Switch { attempt: None, ..switch };
        let now = Instant::now();
        let rate = self.engine.sample_rate();
        match opened {
            Ok(engine) => {
                self.install_engine(engine, rate, &switch.request, switch.save);
                let info = self.engine.info();
                let msg = format!("Audio: {} at {} Hz", info.name, info.sample_rate);
                self.notify(msg);
            }
            Err(e) if scythe_engine::devices::is_busy(&e) && now < switch.until => {
                self.switching = Some(Switch { next: now + BUSY_RETRY, ..switch });
            }
            Err(e) => {
                let busy = scythe_engine::devices::is_busy(&e);
                let reason = if busy { scythe_engine::devices::busy_message(&switch.request) } else { e };
                match switch.previous {
                    Some(previous) => {
                        self.device_error = Some(reason.clone());
                        if let Err(again) = self.start_change(previous, false, Purpose::Revert) {
                            self.notify(format!("The previous audio device did not come back: {again}"));
                        }
                        self.notify(reason);
                    }
                    None => {
                        self.engine.close_device(&reason);
                        if !switch.reported {
                            self.device_error = Some(reason.clone());
                            self.notify(reason);
                        }
                        self.switching = Some(Switch { next: now + START_RETRY, reported: true, ..switch });
                    }
                }
            }
        }
    }

    /// Plays on `engine`, newly opened for `request`, in place of the current one (which played
    /// at `rate`), saving the choice with `save`.
    fn install_engine(&mut self, engine: Engine, rate: u32, request: &DeviceRequest, save: bool) {
        let released = (engine.sample_rate() != rate).then(|| self.engine.pool().clear());
        let mut engine = engine;
        engine.set_default_click_output(self.prefs.metronome_default_output);
        engine.set_buffering(buffering(&self.prefs.audio));
        engine.set_monitor_fx(self.engine.fx().monitor_fx.clone());
        engine.set_marker_actions(self.engine.marker_actions());
        engine.adopt_effects(&mut self.engine);
        let old = std::mem::replace(&mut self.engine, engine);
        drop(old);
        // The old graph let go of the audio; the pool's hold on it is the last.
        if let Some(released) = released {
            std::thread::spawn(move || drop(released));
        }
        self.audio_closed = false;
        self.preview = None;
        self.reset_device_errors();
        self.apply_channel_maps();
        self.engine.seek(self.project.cursor);
        self.sync();
        if save {
            let audio = prefs_from_request(request, &self.prefs.audio);
            self.change_preferences(|p| p.audio = audio);
        }
    }

    /// Applies the device page's process settings: the audio thread's real-time priority (ALSA's
    /// "RT priority"), locking memory and holding the CPU out of deep idle states.
    pub(crate) fn apply_audio_options(&mut self) {
        let a = self.prefs.audio.clone();
        let alsa = a.system == Some(AudioSystem::Alsa);
        scythe_engine::realtime::set_priority(if alsa { a.rt_priority } else { None });
        self.engine.set_buffering(buffering(&a));
        if a.lock_memory == Some(true) && !self.memory_locked {
            match scythe_engine::realtime::lock_memory() {
                Ok(()) => self.memory_locked = true,
                Err(e) => self.notify(format!("Cannot lock the memory (mlockall): {e}")),
            }
        }
        let awake = a.disable_power_management == Some(true) && !self.audio_closed;
        if awake && self.cpu_awake.is_none() {
            match scythe_engine::realtime::hold_cpu_awake() {
                Ok(file) => self.cpu_awake = Some(file),
                Err(e) => {
                    self.notify(format!("Cannot disable power management: {e}"));
                    self.change_preferences(|p| p.audio.disable_power_management = Some(false));
                }
            }
        } else if !awake {
            self.cpu_awake = None;
        }
    }

    /// REAPER's "Close audio device when stopped and application is inactive" (and "... when
    /// stopped and active"): the window calls it every frame with whether it is the active
    /// application; the device closes while stopped and opens again on play or focus.
    pub fn idle_audio(&mut self, active: bool) {
        let a = &self.prefs.audio;
        let stopped = !self.engine.transport().is_playing() && !self.is_recording();
        let armed = self.project.tracks.iter().any(|t| t.armed);
        let bits = a.close_inactive.unwrap_or(0);
        let inactive = !active && bits & CLOSE_INACTIVE != 0 && (!armed || bits & CLOSE_INACTIVE_ARMED != 0);
        let close = stopped && (inactive || a.close_stopped == Some(true)) && !self.engine.info().host.is_empty();
        if close && !self.audio_closed {
            self.engine.close_device("audio device closed while stopped");
            self.audio_closed = true;
            self.apply_audio_options();
        } else if !close && self.audio_closed {
            // Opens on the device thread (`watch_device` takes it in); closing again before it
            // has drops the attempt, and nothing asks twice while `audio_closed` is clear.
            self.audio_closed = false;
            self.reopen_note = "The audio device did not open again";
            self.engine.reopen_in_background();
            self.apply_audio_options();
            self.sync();
        }
    }

    /// REAPER's "Allow projects to override device sample rate": a project that asks for its own
    /// rate (`SAMPLERATE <rate> 1`) reopens the device at that rate. As in REAPER the device
    /// stays there when a project that asks for none is opened.
    pub(crate) fn follow_project_rate(&mut self) {
        let wanted = self.project.sample_rate.filter(|_| self.project.force_sample_rate);
        let Some(rate) = wanted.filter(|_| self.prefs.audio.project_rate_override()) else { return };
        let host = self.engine.info().host.clone();
        if rate == self.engine.sample_rate() || host.is_empty() || host.eq_ignore_ascii_case("JACK") {
            return;
        }
        let request = DeviceRequest { sample_rate: Some(rate), ..self.engine.devices().clone() };
        if let Err(e) = self.start_change(request, false, Purpose::ProjectRate(rate)) {
            self.notify(format!("The project asks for {rate} Hz, which the device does not open at: {e}"));
        }
    }

    /// The input channels tracks see, by name: the device's (`Input 3`), or while input
    /// aliasing/remapping is on the mapped slots with their aliases.
    pub fn input_names(&self) -> Vec<String> {
        self.channel_names(true)
    }

    /// The output channels' names, like [`Session::input_names`].
    pub fn output_names(&self) -> Vec<String> {
        self.channel_names(false)
    }

    /// The current device's channel map and aliases, whether aliasing is on or not, for
    /// editing them: the device's own channels when none was made.
    pub fn channel_aliases(&self, input: bool) -> ChannelAliases {
        self.aliases
            .get(&self.alias_section(input))
            .cloned()
            .unwrap_or_else(|| ChannelAliases::identity(self.hardware_channels(input).len()))
    }

    /// Whether inputs (or outputs) go by their map and aliases (REAPER's "Input channel name
    /// aliasing/remapping").
    pub fn channel_aliasing(&self, input: bool) -> bool {
        self.prefs.channel_aliasing & if input { ALIAS_INPUTS } else { ALIAS_OUTPUTS } != 0
    }

    pub fn set_channel_aliasing(&mut self, input: bool, on: bool) {
        let bit = if input { ALIAS_INPUTS } else { ALIAS_OUTPUTS };
        self.change_preferences(|p| {
            p.channel_aliasing = if on { p.channel_aliasing | bit } else { p.channel_aliasing & !bit }
        });
        self.apply_channel_maps();
    }

    /// Names channel slot `index` of the current device (empty clears the alias) and turns
    /// aliasing on for that side, saved in the preferences as REAPER keeps it.
    pub fn set_channel_alias(&mut self, input: bool, index: usize, alias: &str) {
        let hardware = self.hardware_channels(input).len();
        let mut aliases = self.channel_aliases(input);
        aliases.set_alias(index, alias, hardware);
        self.set_channel_map(input, aliases);
    }

    /// Replaces the current device's channel map and aliases (REAPER's channel alias/mapping
    /// window), saves it and turns aliasing on for that side.
    pub fn set_channel_map(&mut self, input: bool, aliases: ChannelAliases) {
        let section = self.alias_section(input);
        let mut ini = self.preferences_ini();
        aliases.write(&mut ini, &section);
        self.aliases.insert(section, aliases);
        self.write_preferences_ini(&ini);
        if !self.channel_aliasing(input) {
            self.set_channel_aliasing(input, true);
        }
        self.apply_channel_maps();
        self.sync();
    }

    /// Hands the engine the input and output maps aliasing/remapping asks for.
    pub(crate) fn apply_channel_maps(&mut self) {
        let map = |s: &Self, input: bool| {
            let hardware = s.hardware_channels(input).len();
            s.channel_aliasing(input).then(|| s.channel_aliases(input).remap(hardware)).flatten()
        };
        let (input, output) = (map(self, true), map(self, false));
        self.engine.set_input_map(input);
        self.engine.set_output_map(output);
    }

    /// Reads the channel alias sections of the preferences file.
    pub(crate) fn load_channel_aliases(&mut self) {
        let ini = self.preferences_ini();
        self.aliases = ini
            .sections
            .iter()
            .filter(|s| s.name.starts_with("alias_"))
            .filter_map(|s| Some((s.name.clone(), ChannelAliases::read(&ini, &s.name)?)))
            .collect();
        self.apply_channel_maps();
    }

    fn hardware_channels(&self, input: bool) -> &[String] {
        let info = self.engine.info();
        if input { &info.inputs } else { &info.outputs }
    }

    fn channel_names(&self, input: bool) -> Vec<String> {
        let hardware = self.hardware_channels(input);
        match self.aliases.get(&self.alias_section(input)).filter(|_| self.channel_aliasing(input)) {
            Some(aliases) => aliases.names(hardware),
            None => hardware.to_vec(),
        }
    }

    fn alias_section(&self, input: bool) -> String {
        let info = self.engine.info();
        let id = if input { info.input.as_ref().map_or("", |(_, id)| id.as_str()) } else { info.device_id.as_str() };
        ChannelAliases::section(&scythe_engine::devices::ident(&info.host, id, input), input)
    }

    fn preferences_ini(&self) -> Ini {
        let text = self.prefs_file.as_deref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        Ini::parse(&text)
    }

    fn write_preferences_ini(&mut self, ini: &Ini) {
        let Some(path) = self.prefs_file.clone() else { return };
        let written =
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, ini.write()));
        if let Err(e) = written {
            self.notify(format!("Cannot save preferences to {}: {e}", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use scythe_core::prefs::Preferences;

    use super::*;

    static SERIAL: Mutex<()> = Mutex::new(());
    /// Opens of the busy device to fail before it opens.
    static BUSY_FOR: AtomicUsize = AtomicUsize::new(0);
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    /// Opens attempted while the previous device still played.
    static WHILE_PLAYING: AtomicUsize = AtomicUsize::new(0);

    /// The Dummy system stands for a hardware device PipeWire holds: busy for the first
    /// `BUSY_FOR` opens.
    fn held_by_pipewire(pool: Arc<MediaPool>, request: &DeviceRequest, playing: bool) -> Result<Engine, String> {
        if playing {
            WHILE_PLAYING.fetch_add(1, Ordering::SeqCst);
        }
        if request.is_dummy() && CALLS.fetch_add(1, Ordering::SeqCst) < BUSY_FOR.load(Ordering::SeqCst) {
            return Err("hw:CARD=1,DEV=0: The requested device is temporarily busy.".into());
        }
        open_engine(pool, request, playing)
    }

    fn alsa_null() -> DeviceRequest {
        DeviceRequest { host: Some("ALSA".into()), output: Some("null".into()), no_input: true, ..Default::default() }
    }

    fn busy_device() -> DeviceRequest {
        DeviceRequest { host: Some("Dummy".into()), output: Some("hw:CARD=1,DEV=0".into()), ..Default::default() }
    }

    /// A session playing on ALSA's null device (which never touches hardware), when this
    /// machine has ALSA.
    fn playing_session(busy_for: usize) -> Option<Session> {
        let pool = Arc::new(MediaPool::default());
        let engine = Engine::open(pool, &alsa_null()).ok()?;
        BUSY_FOR.store(busy_for, Ordering::SeqCst);
        CALLS.store(0, Ordering::SeqCst);
        WHILE_PLAYING.store(0, Ordering::SeqCst);
        let mut session = Session::new(engine);
        session.opener = held_by_pipewire;
        Some(session)
    }

    /// Tries the busy device again now and waits until the device thread has answered, and a
    /// switch back to the previous device it began has opened.
    fn retry_now(session: &mut Session) {
        if let Some(s) = session.switching.as_mut() {
            s.next = Instant::now();
        }
        session.retry_busy_device();
        settle(session);
    }

    fn settle(session: &mut Session) {
        let started = Instant::now();
        let busy = |s: &Session| s.changing.is_some() || s.switching.as_ref().is_some_and(|w| w.attempt.is_some());
        while busy(session) && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
            session.finish_audio_device_change();
            session.retry_busy_device();
        }
        assert!(!busy(session), "the device thread answered");
    }

    #[test]
    fn a_busy_device_is_opened_once_the_old_stream_has_let_go_of_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(3) else { return };
        assert!(!session.engine.health().silent);
        assert_eq!(session.change_audio_device(busy_device(), false), Ok(()));
        assert_eq!(WHILE_PLAYING.load(Ordering::SeqCst), 0, "the old device closes before the new one opens");
        assert!(session.waiting_for_device());
        assert!(session.engine.health().reason.is_some_and(|r| r.starts_with("Waiting for")));
        for _ in 0..5 {
            retry_now(&mut session);
        }
        assert!(!session.waiting_for_device());
        assert_eq!(session.engine.info().host, scythe_engine::devices::DUMMY_HOST);
        assert_eq!(CALLS.load(Ordering::SeqCst), 4);
        assert_eq!(session.take_device_error(), None);
    }

    #[test]
    fn a_device_busy_for_the_whole_wait_gives_the_previous_one_back_and_says_why() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(usize::MAX) else { return };
        assert_eq!(session.change_audio_device(busy_device(), false), Ok(()));
        retry_now(&mut session);
        assert!(session.waiting_for_device());
        if let Some(s) = session.switching.as_mut() {
            s.until = Instant::now();
        }
        retry_now(&mut session);
        assert!(!session.waiting_for_device());
        assert_eq!(session.engine.info().host, "ALSA");
        assert!(!session.engine.health().silent);
        let error = session.take_device_error().unwrap_or_default();
        assert!(error.starts_with("hw:CARD=1,DEV=0 is busy"), "{error}");
        assert!(error.contains("Apply again"));
    }

    /// A driver that takes a while to open the Dummy system, and cannot open one named `broken`.
    fn slow_driver(pool: Arc<MediaPool>, request: &DeviceRequest, playing: bool) -> Result<Engine, String> {
        CALLS.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        if request.output.as_deref() == Some("broken") {
            return Err("no output device named broken".into());
        }
        open_engine(pool, request, playing)
    }

    fn dummy_at(rate: u32) -> DeviceRequest {
        DeviceRequest { host: Some("Dummy".into()), sample_rate: Some(rate), no_input: true, ..Default::default() }
    }

    #[test]
    fn a_switch_begun_from_the_window_does_not_wait_and_a_newer_one_replaces_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(0) else { return };
        session.opener = slow_driver;
        let started = Instant::now();
        assert_eq!(session.begin_audio_device_change(dummy_at(44_100), false), Ok(()));
        assert_eq!(session.begin_audio_device_change(dummy_at(32_000), false), Ok(()));
        assert!(started.elapsed() < Duration::from_millis(150), "the window waited for the driver");
        assert_eq!(session.opening_devices().and_then(|r| r.sample_rate), Some(32_000));
        assert_eq!(session.take_device_change(), None);
        settle(&mut session);
        assert_eq!(session.take_device_change(), Some(Ok(())));
        assert_eq!(session.engine.sample_rate(), 32_000, "the newer switch is what plays");
        assert_eq!(session.opening_devices(), None);
    }

    #[test]
    fn a_switch_that_fails_says_why_and_the_previous_device_plays_again() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(0) else { return };
        session.opener = slow_driver;
        let broken = DeviceRequest { output: Some("broken".into()), ..dummy_at(48_000) };
        assert_eq!(session.begin_audio_device_change(broken, false), Ok(()));
        settle(&mut session);
        assert_eq!(session.take_device_change(), Some(Err("no output device named broken".into())));
        let started = Instant::now();
        while session.engine.health().silent && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
            session.engine.maintain();
        }
        assert_eq!(session.engine.info().host, "ALSA");
        assert!(!session.engine.health().silent, "the previous device came back");
    }

    fn panicking_driver(pool: Arc<MediaPool>, request: &DeviceRequest, playing: bool) -> Result<Engine, String> {
        if request.output.as_deref() == Some("panics") {
            panic!("a driver bug");
        }
        open_engine(pool, request, playing)
    }

    #[test]
    fn a_driver_that_panics_fails_its_switch_and_the_next_switch_still_opens() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(0) else { return };
        session.opener = panicking_driver;
        let panics = DeviceRequest { output: Some("panics".into()), ..dummy_at(48_000) };
        assert_eq!(session.begin_audio_device_change(panics, false), Ok(()));
        settle(&mut session);
        assert!(matches!(session.take_device_change(), Some(Err(_))));
        assert_eq!(session.begin_audio_device_change(dummy_at(32_000), false), Ok(()));
        settle(&mut session);
        assert_eq!(session.take_device_change(), Some(Ok(())));
        assert_eq!(session.engine.sample_rate(), 32_000);
    }

    #[test]
    fn a_switch_from_the_window_replaced_by_a_projects_rate_says_so() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(0) else { return };
        session.opener = slow_driver;
        assert_eq!(session.begin_audio_device_change(dummy_at(44_100), false), Ok(()));
        assert_eq!(session.start_change(dummy_at(32_000), false, Purpose::ProjectRate(32_000)), Ok(()));
        assert!(matches!(session.take_device_change(), Some(Err(_))), "the Apply gets an answer");
        settle(&mut session);
        assert_eq!(session.take_device_change(), None);
        assert_eq!(session.engine.sample_rate(), 32_000);
    }

    /// Polls the engine's device watch, as the session does, until `done`.
    fn watch_until(session: &mut Session, done: impl Fn(&Session) -> bool) {
        let started = Instant::now();
        while !done(session) && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(2));
            session.watch_device();
        }
    }

    #[test]
    fn the_device_closed_while_idle_opens_again_off_the_session_and_once() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(0) else { return };
        let close = |s: &mut Session, on: bool| s.change_preferences(|p| p.audio.close_stopped = Some(on));
        close(&mut session, true);
        session.idle_audio(true);
        assert!(session.engine.health().silent, "closed while stopped");
        close(&mut session, false);
        session.idle_audio(true);
        session.idle_audio(true);
        close(&mut session, true);
        session.idle_audio(true);
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(300) {
            session.watch_device();
        }
        assert!(session.engine.health().silent, "closing again dropped the opening under way");
        close(&mut session, false);
        session.idle_audio(true);
        watch_until(&mut session, |s| !s.engine.health().silent);
        assert!(!session.engine.health().silent, "open again once there is activity");
        assert_eq!(session.engine.info().host, "ALSA");
        let notices = session.take_notices();
        assert!(!notices.iter().any(|n| n.contains("did not open")), "{notices:?}");
    }

    #[test]
    fn more_master_channels_reopen_the_output_on_the_device_thread() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut session) = playing_session(0) else { return };
        assert_eq!(session.engine.info().outputs.len(), 2);
        session.project.master.channels = 4;
        session.sync();
        watch_until(&mut session, |s| s.engine.info().outputs.len() == 4 && !s.engine.health().silent);
        assert_eq!(session.engine.info().outputs.len(), 4);
        assert!(!session.engine.health().silent);
    }

    static ASKED: Mutex<Vec<Option<String>>> = Mutex::new(Vec::new());
    static MISSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn saved_device_opener(pool: Arc<MediaPool>, request: &DeviceRequest, playing: bool) -> Result<Engine, String> {
        ASKED.lock().unwrap().push(request.output.clone());
        if MISSING.load(Ordering::SeqCst) {
            return Err(format!("no output device named {}", request.output.clone().unwrap_or_default()));
        }
        if CALLS.fetch_add(1, Ordering::SeqCst) < BUSY_FOR.load(Ordering::SeqCst) {
            return Err("hw:CARD=1,DEV=0: The requested device is temporarily busy.".into());
        }
        open_engine(pool, &DeviceRequest { host: Some("Dummy".into()), ..Default::default() }, playing)
    }

    /// A session started the way the app starts it, with the preferences of a saved ALSA choice.
    fn started_from_saved_prefs(busy_for: usize, missing: bool) -> Session {
        BUSY_FOR.store(busy_for, Ordering::SeqCst);
        CALLS.store(0, Ordering::SeqCst);
        MISSING.store(missing, Ordering::SeqCst);
        ASKED.lock().unwrap().clear();
        let dir = std::env::temp_dir().join(format!("scythe-saved-device-{}-{busy_for}-{missing}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("preferences.ini");
        std::fs::write(
            &file,
            "[REAPER]\nlinux_audio_mode=1\nalsa_indev=hw:QUADCAPTURE\nalsa_outdev=hw:QUADCAPTURE\n\
             linux_audio_nch_in=2\nlinux_audio_nch_out=2\nlinux_audio_srate=44100\nlinux_audio_bsize=128\n\
             linux_audio_bufs=3\nalsa_rtprio=40\n",
        )
        .unwrap();
        let saved = Preferences::parse(&std::fs::read_to_string(&file).unwrap());
        std::fs::remove_dir_all(&dir).ok();
        let mut session = Session::new(Engine::start_offline(Arc::new(MediaPool::default()), 44_100));
        session.opener = saved_device_opener;
        session.start_devices(request_from_prefs(&saved.audio));
        session
    }

    #[test]
    fn the_saved_device_is_what_opens_at_start() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let session = started_from_saved_prefs(0, false);
        assert!(!session.waiting_for_device());
        assert_eq!(session.engine.info().host, scythe_engine::devices::DUMMY_HOST);
        assert_eq!(*ASKED.lock().unwrap(), [Some("hw:QUADCAPTURE".to_owned())]);
    }

    #[test]
    fn a_busy_saved_device_is_waited_for_and_never_swapped_for_the_default() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut session = started_from_saved_prefs(5, false);
        assert!(session.waiting_for_device());
        assert!(session.engine.health().silent);
        let tip = session.engine.health().reason.unwrap_or_default();
        assert!(tip.starts_with("Waiting for") && tip.contains("hw:QUADCAPTURE"), "{tip}");
        for _ in 0..3 {
            retry_now(&mut session);
            assert!(session.waiting_for_device());
            assert!(session.engine.health().silent);
        }
        if let Some(s) = session.switching.as_mut() {
            s.until = Instant::now();
        }
        retry_now(&mut session);
        assert!(session.waiting_for_device(), "keeps retrying after the quick wait");
        let error = session.take_device_error().unwrap_or_default();
        assert!(error.contains("hw:QUADCAPTURE") && error.contains("busy"), "{error}");
        assert!(session.engine.health().silent);
        retry_now(&mut session);
        assert!(!session.waiting_for_device());
        assert_eq!(session.engine.info().host, scythe_engine::devices::DUMMY_HOST);
        assert!(ASKED.lock().unwrap().iter().all(|o| o.as_deref() == Some("hw:QUADCAPTURE")));
        assert_eq!(session.take_device_error(), None);
    }

    #[test]
    fn a_missing_saved_device_is_reported_once_and_looked_for_again() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut session = started_from_saved_prefs(0, true);
        assert!(session.waiting_for_device());
        assert!(session.engine.health().silent);
        let error = session.take_device_error().unwrap_or_default();
        assert!(error.contains("hw:QUADCAPTURE"), "{error}");
        assert_eq!(session.engine.health().reason.as_deref(), Some(error.as_str()));
        retry_now(&mut session);
        assert!(session.waiting_for_device());
        assert_eq!(session.take_device_error(), None, "the window is not raised again on every try");
        MISSING.store(false, Ordering::SeqCst);
        retry_now(&mut session);
        assert!(!session.waiting_for_device());
        assert_eq!(session.engine.info().host, scythe_engine::devices::DUMMY_HOST);
    }
}
