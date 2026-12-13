use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, select, unbounded};
use serde::Serialize;

use crate::audio::AudioEvent;
use crate::audio::resampler::SilenceGate;
use crate::audio::wasapi::WasapiCaptureHandle;
use crate::config::{self, AppConfig};
use crate::hotkey::HotkeyRegistration;
use crate::input::keyboard::{KeyboardInjector, TextSink, Win32TextSink};
use crate::win_util::current_private_mb;
use crate::worker::client::{WorkerClient, WorkerEvent};
use crate::worker::{ParentToWorker, WorkerInitConfig};
use crate::{log_error, log_info, log_warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    Unloaded,
    Loading,
    ActiveListening,
    ReadyCached,
}

impl EngineState {
    pub fn as_str(self) -> &'static str {
        match self {
            EngineState::Unloaded => "unloaded",
            EngineState::Loading => "loading",
            EngineState::ActiveListening => "listening",
            EngineState::ReadyCached => "cached",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonSnapshot {
    pub version: String,
    pub state: EngineState,
    pub model_id: String,
    pub model_name: String,
    pub language: String,
    pub typing_mode: String,
    pub open_mic_mode: bool,
    pub hotkey: String,
    pub hotkey_active: Option<String>,
    pub hotkey_error: Option<String>,
    pub ram_cache_seconds: i32,
    pub standby_remaining_seconds: Option<i32>,
    pub worker_pid: Option<u32>,
    pub daemon_pid: u32,
    pub private_mb: f64,
}

#[derive(Debug, Clone)]
pub enum UiNotification {
    StateChanged {
        state: EngineState,
        snapshot: DaemonSnapshot,
    },
    Balloon {
        title: String,
        body: String,
        is_error: bool,
    },
    ReloadHotkey(String),
    QuitDaemon,
}

#[derive(Default)]
pub struct UiMailbox {
    queue: Mutex<VecDeque<UiNotification>>,
    notify_fn: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl UiMailbox {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn set_notifier<F: Fn() + Send + Sync + 'static>(&self, f: F) {
        if let Ok(mut g) = self.notify_fn.lock() {
            *g = Some(Box::new(f));
        }
    }

    pub fn push(&self, item: UiNotification) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(item);
        }
        if let Ok(g) = self.notify_fn.lock()
            && let Some(cb) = g.as_ref()
        {
            cb();
        }
    }

    pub fn drain(&self) -> Vec<UiNotification> {
        if let Ok(mut q) = self.queue.lock() {
            q.drain(..).collect()
        } else {
            Vec::new()
        }
    }
}

pub enum LifecycleCmd {
    Toggle,
    Start,
    Stop,
    Unload,
    ReloadConfig,
    UpdateConfig(Box<dyn FnOnce(&mut AppConfig) + Send>),
    SetHotkeyStatus(HotkeyRegistration),
    GetSnapshot(crossbeam_channel::Sender<DaemonSnapshot>),
    StandbyExpired(u64),
    PowerSuspend,
    Shutdown(crossbeam_channel::Sender<()>),
}

// Abstractions for worker & mic capture so the coordinator state machine is 100% unit-testable.
pub trait AsrBackend: Send {
    fn pid(&self) -> Option<u32>;
    fn send(&self, msg: &ParentToWorker) -> Result<(), String>;
    fn shutdown(self: Box<Self>);
}

pub trait MicCapture: Send {
    fn stop(self: Box<Self>);
}

pub trait BackendFactory: Send + Sync + 'static {
    fn spawn_worker(
        &self,
        init_cfg: WorkerInitConfig,
        event_tx: Sender<WorkerEvent>,
    ) -> Result<Box<dyn AsrBackend>, String>;

    fn start_mic(
        &self,
        device_id: String,
        device_index: i32,
        audio_tx: Sender<AudioEvent>,
    ) -> Result<Box<dyn MicCapture>, String>;
}

struct RealBackendFactory;

struct RealWorker(WorkerClient);
impl AsrBackend for RealWorker {
    fn pid(&self) -> Option<u32> {
        Some(self.0.pid())
    }
    fn send(&self, msg: &ParentToWorker) -> Result<(), String> {
        self.0.send(msg)
    }
    fn shutdown(self: Box<Self>) {
        self.0.shutdown();
    }
}

struct RealMic(WasapiCaptureHandle);
impl MicCapture for RealMic {
    fn stop(self: Box<Self>) {
        self.0.stop();
    }
}

impl BackendFactory for RealBackendFactory {
    fn spawn_worker(
        &self,
        init_cfg: WorkerInitConfig,
        event_tx: Sender<WorkerEvent>,
    ) -> Result<Box<dyn AsrBackend>, String> {
        let client = WorkerClient::spawn_and_init(init_cfg, event_tx)?;
        Ok(Box::new(RealWorker(client)))
    }

    fn start_mic(
        &self,
        device_id: String,
        device_index: i32,
        audio_tx: Sender<AudioEvent>,
    ) -> Result<Box<dyn MicCapture>, String> {
        let handle = WasapiCaptureHandle::start(device_id, device_index, audio_tx)?;
        Ok(Box::new(RealMic(handle)))
    }
}

#[derive(Clone)]
pub struct LifecycleHandle {
    cmd_tx: Sender<LifecycleCmd>,
    mailbox: Arc<UiMailbox>,
}

impl LifecycleHandle {
    pub fn spawn(initial_cfg: AppConfig, mailbox: Arc<UiMailbox>) -> (Self, JoinHandle<()>) {
        Self::spawn_with_factory(
            initial_cfg,
            mailbox,
            Arc::new(RealBackendFactory),
            Box::new(Win32TextSink),
        )
    }

    pub fn spawn_with_factory<S: TextSink + Send + 'static>(
        initial_cfg: AppConfig,
        mailbox: Arc<UiMailbox>,
        factory: Arc<dyn BackendFactory>,
        sink: Box<S>,
    ) -> (Self, JoinHandle<()>) {
        let (cmd_tx, cmd_rx) = unbounded::<LifecycleCmd>();
        let cmd_tx_clone = cmd_tx.clone();
        let mailbox_clone = Arc::clone(&mailbox);

        let jh = thread::Builder::new()
            .name("lifecycle-coordinator".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let coord = Coordinator::new(
                    initial_cfg,
                    mailbox_clone,
                    cmd_tx_clone,
                    cmd_rx,
                    factory,
                    sink,
                );
                coord.run();
            })
            .expect("spawn lifecycle coordinator");

        (Self { cmd_tx, mailbox }, jh)
    }

    pub fn toggle(&self) {
        let _ = self.cmd_tx.send(LifecycleCmd::Toggle);
    }

    pub fn start(&self) {
        let _ = self.cmd_tx.send(LifecycleCmd::Start);
    }

    pub fn stop(&self) {
        let _ = self.cmd_tx.send(LifecycleCmd::Stop);
    }

    pub fn unload(&self) {
        let _ = self.cmd_tx.send(LifecycleCmd::Unload);
    }

    pub fn reload_config(&self) {
        let _ = self.cmd_tx.send(LifecycleCmd::ReloadConfig);
    }

    pub fn update_config<F: FnOnce(&mut AppConfig) + Send + 'static>(&self, f: F) {
        let _ = self.cmd_tx.send(LifecycleCmd::UpdateConfig(Box::new(f)));
    }

    pub fn set_hotkey_status(&self, reg: HotkeyRegistration) {
        let _ = self.cmd_tx.send(LifecycleCmd::SetHotkeyStatus(reg));
    }

    pub fn power_suspend(&self) {
        let _ = self.cmd_tx.send(LifecycleCmd::PowerSuspend);
    }

    pub fn snapshot(&self) -> Option<DaemonSnapshot> {
        let (tx, rx) = bounded(1);
        if self.cmd_tx.send(LifecycleCmd::GetSnapshot(tx)).is_err() {
            return None;
        }
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    pub fn shutdown_and_wait(&self) {
        let (tx, rx) = bounded(1);
        if self.cmd_tx.send(LifecycleCmd::Shutdown(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(4));
        }
    }

    pub fn mailbox(&self) -> &Arc<UiMailbox> {
        &self.mailbox
    }
}

struct StandbyWaiter {
    cancel_pair: Arc<(Mutex<(bool, u64)>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl StandbyWaiter {
    fn start(seconds: u64, gen_id: u64, cmd_tx: Sender<LifecycleCmd>) -> Self {
        let pair = Arc::new((Mutex::new((false, gen_id)), Condvar::new()));
        let pair_clone = Arc::clone(&pair);

        let handle = thread::Builder::new()
            .name("standby-timer".to_string())
            .stack_size(64 * 1024)
            .spawn(move || {
                let (lock, cv) = &*pair_clone;
                let guard = lock.lock().unwrap();
                let res = cv
                    .wait_timeout_while(guard, Duration::from_secs(seconds), |s| !s.0)
                    .unwrap();
                if !res.0 .0 {
                    let _ = cmd_tx.send(LifecycleCmd::StandbyExpired(gen_id));
                }
            })
            .ok();

        Self {
            cancel_pair: pair,
            handle,
        }
    }

    fn cancel(mut self) {
        self.cancel_inner();
    }

    fn cancel_inner(&mut self) {
        let (lock, cv) = &*self.cancel_pair;
        if let Ok(mut g) = lock.lock() {
            g.0 = true;
            cv.notify_all();
        }
        if let Some(jh) = self.handle.take() {
            let _ = jh.join();
        }
    }
}

impl Drop for StandbyWaiter {
    fn drop(&mut self) {
        self.cancel_inner();
    }
}

struct DynSink(Box<dyn TextSink + Send>);
impl TextSink for DynSink {
    fn send_backspaces(&self, count: usize) -> Result<(), String> {
        self.0.send_backspaces(count)
    }
    fn send_text(
        &self,
        text: &str,
        use_clipboard: bool,
        clipboard_threshold: usize,
    ) -> Result<(), String> {
        self.0.send_text(text, use_clipboard, clipboard_threshold)
    }
}

struct Coordinator {
    cfg: AppConfig,
    state: EngineState,
    mailbox: Arc<UiMailbox>,
    cmd_tx: Sender<LifecycleCmd>,
    cmd_rx: Receiver<LifecycleCmd>,
    factory: Arc<dyn BackendFactory>,

    worker: Option<Box<dyn AsrBackend>>,
    worker_rx: Receiver<WorkerEvent>,
    worker_tx: Sender<WorkerEvent>,

    mic: Option<Box<dyn MicCapture>>,
    audio_rx: Receiver<AudioEvent>,
    audio_tx: Sender<AudioEvent>,

    keyboard: KeyboardInjector<DynSink>,
    silence_gate: SilenceGate,

    standby_gen: u64,
    standby_expires_at: Option<Instant>,
    standby_waiter: Option<StandbyWaiter>,

    hotkey_active: Option<String>,
    hotkey_error: Option<String>,
}

impl Coordinator {
    fn new<S: TextSink + Send + 'static>(
        cfg: AppConfig,
        mailbox: Arc<UiMailbox>,
        cmd_tx: Sender<LifecycleCmd>,
        cmd_rx: Receiver<LifecycleCmd>,
        factory: Arc<dyn BackendFactory>,
        sink: Box<S>,
    ) -> Self {
        let (worker_tx, worker_rx) = unbounded();
        let (audio_tx, audio_rx) = bounded(64);
        let silence_gate = SilenceGate::new(cfg.silence_gate_db, 600);

        Self {
            cfg,
            state: EngineState::Unloaded,
            mailbox,
            cmd_tx,
            cmd_rx,
            factory,
            worker: None,
            worker_rx,
            worker_tx,
            mic: None,
            audio_rx,
            audio_tx,
            keyboard: KeyboardInjector::new(DynSink(sink)),
            silence_gate,
            standby_gen: 0,
            standby_expires_at: None,
            standby_waiter: None,
            hotkey_active: None,
            hotkey_error: None,
        }
    }

    fn run(mut self) {
        loop {
            select! {
                recv(self.cmd_rx) -> msg => {
                    let Ok(cmd) = msg else { break; };
                    match cmd {
                        LifecycleCmd::Toggle => {
                            if self.state == EngineState::ActiveListening {
                                self.handle_stop();
                            } else if self.state != EngineState::Loading {
                                self.handle_start();
                            }
                        }
                        LifecycleCmd::Start => {
                            if self.state != EngineState::ActiveListening && self.state != EngineState::Loading {
                                self.handle_start();
                            }
                        }
                        LifecycleCmd::Stop => {
                            if self.state == EngineState::ActiveListening || self.state == EngineState::Loading {
                                self.handle_stop();
                            }
                        }
                        LifecycleCmd::Unload => {
                            if self.state != EngineState::ActiveListening {
                                self.unload_worker();
                            }
                        }
                        LifecycleCmd::ReloadConfig => {
                            self.handle_reload_config();
                        }
                        LifecycleCmd::UpdateConfig(updater) => {
                            self.handle_update_config(updater);
                        }
                        LifecycleCmd::SetHotkeyStatus(reg) => {
                            self.hotkey_active = reg.active;
                            self.hotkey_error = reg.error;
                            self.emit_state();
                        }
                        LifecycleCmd::GetSnapshot(reply) => {
                            let _ = reply.send(self.build_snapshot());
                        }
                        LifecycleCmd::StandbyExpired(gen_id) => {
                            if gen_id == self.standby_gen && self.state == EngineState::ReadyCached {
                                log_info!("Standby cache timer expired; unloading ASR worker");
                                self.unload_worker();
                            }
                        }
                        LifecycleCmd::PowerSuspend => {
                            if self.state == EngineState::ActiveListening || self.state == EngineState::Loading {
                                log_info!("System suspending; stopping active dictation cleanly");
                                self.handle_stop();
                            }
                        }
                        LifecycleCmd::Shutdown(ack) => {
                            self.shutdown_all();
                            let _ = ack.send(());
                            break;
                        }
                    }
                }
                recv(self.audio_rx) -> msg => {
                    if let Ok(ev) = msg {
                        self.handle_audio_event(ev);
                    }
                }
                recv(self.worker_rx) -> msg => {
                    if let Ok(ev) = msg {
                        self.handle_worker_event(ev);
                    }
                }
            }
        }
    }

    fn handle_start(&mut self) {
        self.cancel_standby();

        if self.cfg.model_path.trim().is_empty()
            || !config::is_valid_model_dir(std::path::Path::new(&self.cfg.model_path))
        {
            if let Some((p, id, name)) = config::find_best_local_model() {
                self.cfg.model_path = p;
                self.cfg.model_id = id;
                self.cfg.model_name = name;
                let _ = config::save(&self.cfg);
            } else {
                let msg = "No valid ASR model found. Run 'KerkenezSpeech --install' or check config.json ModelPath.".to_string();
                log_error!("{msg}");
                self.notify_error("Model Missing", &msg);
                self.set_state(EngineState::Unloaded);
                return;
            }
        }

        if self.worker.is_none() {
            self.set_state(EngineState::Loading);

            let (w_tx, w_rx) = unbounded();
            self.worker_tx = w_tx.clone();
            self.worker_rx = w_rx;

            let init_cfg = WorkerInitConfig {
                model_dir: self.cfg.model_path.clone(),
                model_type: config::get_model_type(&self.cfg.model_id).to_string(),
                num_threads: self.cfg.num_threads.max(1),
                provider: self.cfg.provider.clone(),
            };

            match self.factory.spawn_worker(init_cfg, w_tx) {
                Ok(w) => {
                    self.worker = Some(w);
                }
                Err(e) => {
                    log_error!("Worker spawn/init failed: {e}");
                    self.notify_error("ASR Startup Error", &e);
                    self.set_state(EngineState::Unloaded);
                    return;
                }
            }
        }

        if let Some(w) = self.worker.as_ref() {
            if let Err(e) = w.send(&ParentToWorker::StartSession {
                language: self.cfg.language_code.clone(),
            }) {
                log_error!("Failed to start ASR session: {e}");
                self.unload_worker();
                self.notify_error("ASR Session Error", &e);
                return;
            }
        }

        let (a_tx, a_rx) = bounded(64);
        self.audio_tx = a_tx.clone();
        self.audio_rx = a_rx;
        self.silence_gate = SilenceGate::new(self.cfg.silence_gate_db, 600);
        self.keyboard.reset();

        match self.factory.start_mic(
            self.cfg.input_device_id.clone(),
            self.cfg.input_device_index,
            a_tx,
        ) {
            Ok(mic) => {
                self.mic = Some(mic);
                self.set_state(EngineState::ActiveListening);
            }
            Err(e) => {
                log_error!("Microphone start failed: {e}");
                if let Some(w) = self.worker.as_ref() {
                    let _ = w.send(&ParentToWorker::EndSession);
                }
                self.notify_error("Microphone Error", &e);
                if self.cfg.ram_cache_seconds == 0 {
                    self.unload_worker();
                } else {
                    self.enter_ready_cached();
                }
            }
        }
    }

    fn handle_stop(&mut self) {
        if let Some(mic) = self.mic.take() {
            mic.stop();
        }
        // Drain stale queued audio chunks
        while self.audio_rx.try_recv().is_ok() {}

        let mut received_final_from_end = false;
        if let Some(w) = self.worker.as_ref() {
            if w.send(&ParentToWorker::EndSession).is_ok() {
                let deadline = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < deadline {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    match self.worker_rx.recv_timeout(rem) {
                        Ok(WorkerEvent::Final(text)) => {
                            received_final_from_end = true;
                            self.inject_final(&text);
                        }
                        Ok(WorkerEvent::SessionEnded) => break,
                        Ok(WorkerEvent::Error(e)) => {
                            log_warn!("Worker error during EndSession: {e}");
                            break;
                        }
                        Ok(WorkerEvent::Exited(e)) => {
                            log_warn!("Worker exited during EndSession: {e:?}");
                            self.worker = None;
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
        }

        if !received_final_from_end {
            if let Err(e) = self.keyboard.finalize_utterance(
                None,
                self.cfg.typing_mode,
                self.cfg.add_trailing_space,
                self.cfg.use_clipboard_for_long_text,
                self.cfg.clipboard_threshold_chars,
            ) {
                self.notify_error("Typing Blocked", &e);
            }
        }

        // KT-16 fix: transition out of ActiveListening BEFORE deciding cache vs unload!
        if self.worker.is_none() || self.cfg.ram_cache_seconds == 0 {
            self.unload_worker();
        } else {
            self.enter_ready_cached();
        }
    }

    fn enter_ready_cached(&mut self) {
        self.cancel_standby();
        self.set_state(EngineState::ReadyCached);

        let secs = self.cfg.ram_cache_seconds;
        if secs > 0 {
            self.standby_gen += 1;
            let gen_id = self.standby_gen;
            self.standby_expires_at = Some(Instant::now() + Duration::from_secs(secs as u64));
            self.standby_waiter = Some(StandbyWaiter::start(
                secs as u64,
                gen_id,
                self.cmd_tx.clone(),
            ));
        } else {
            self.standby_expires_at = None;
        }
        self.emit_state();
    }

    fn unload_worker(&mut self) {
        self.cancel_standby();
        if let Some(w) = self.worker.take() {
            w.shutdown();
        }
        self.set_state(EngineState::Unloaded);
    }

    fn cancel_standby(&mut self) {
        self.standby_gen += 1;
        self.standby_expires_at = None;
        if let Some(waiter) = self.standby_waiter.take() {
            waiter.cancel();
        }
    }

    fn handle_audio_event(&mut self, ev: AudioEvent) {
        match ev {
            AudioEvent::Chunk(samples) => {
                if self.state != EngineState::ActiveListening {
                    return;
                }
                if self.cfg.open_mic_mode && !self.silence_gate.should_forward(&samples) {
                    return;
                }
                if let Some(w) = self.worker.as_ref() {
                    if let Err(e) = w.send(&ParentToWorker::Audio {
                        sample_rate: 16_000,
                        samples,
                    }) {
                        log_error!("Audio send to worker failed: {e}");
                        self.handle_worker_crash(Some(e));
                    }
                }
            }
            AudioEvent::Stopped(err) => {
                if let Some(msg) = err {
                    log_error!("Audio stream stopped unexpectedly: {msg}");
                    self.mic = None;
                    if self.state == EngineState::ActiveListening {
                        self.handle_stop();
                    }
                    self.notify_error("Microphone Disconnected", &msg);
                }
            }
        }
    }

    fn handle_worker_event(&mut self, ev: WorkerEvent) {
        match ev {
            WorkerEvent::SessionStarted => {}
            WorkerEvent::Interim(text) => {
                if self.state == EngineState::ActiveListening {
                    if let Err(e) = self
                        .keyboard
                        .process_streaming_text(&text, self.cfg.typing_mode)
                    {
                        self.notify_error("Typing Blocked", &e);
                    }
                }
            }
            WorkerEvent::Final(text) => {
                self.inject_final(&text);
            }
            WorkerEvent::SessionEnded => {}
            WorkerEvent::Error(e) => {
                log_error!("ASR worker error: {e}");
                self.notify_error("ASR Error", &e);
            }
            WorkerEvent::Exited(reason) => {
                self.handle_worker_crash(reason);
            }
        }
    }

    fn handle_worker_crash(&mut self, reason: Option<String>) {
        self.worker = None;
        if let Some(mic) = self.mic.take() {
            mic.stop();
        }
        let was_active =
            self.state == EngineState::ActiveListening || self.state == EngineState::Loading;
        self.cancel_standby();
        self.set_state(EngineState::Unloaded);
        if was_active {
            let msg = reason.unwrap_or_else(|| "ASR worker process exited unexpectedly".to_string());
            log_error!("{msg}");
            self.notify_error("ASR Worker Stopped", &msg);
        }
    }

    fn inject_final(&mut self, text: &str) {
        if let Err(e) = self.keyboard.finalize_utterance(
            Some(text),
            self.cfg.typing_mode,
            self.cfg.add_trailing_space,
            self.cfg.use_clipboard_for_long_text,
            self.cfg.clipboard_threshold_chars,
        ) {
            self.notify_error("Typing Blocked", &e);
        }
    }

    fn handle_reload_config(&mut self) {
        let old_hotkey = self.cfg.global_hotkey.clone();
        let old_model = self.cfg.model_path.clone();
        let old_threads = self.cfg.num_threads;
        self.cfg = config::load_or_create();
        self.silence_gate = SilenceGate::new(self.cfg.silence_gate_db, 600);

        if old_hotkey != self.cfg.global_hotkey {
            self.mailbox
                .push(UiNotification::ReloadHotkey(self.cfg.global_hotkey.clone()));
        }
        if (old_model != self.cfg.model_path || old_threads != self.cfg.num_threads)
            && self.state == EngineState::ReadyCached
        {
            self.unload_worker();
        }
        self.emit_state();
    }

    fn handle_update_config(&mut self, updater: Box<dyn FnOnce(&mut AppConfig) + Send>) {
        let old_hotkey = self.cfg.global_hotkey.clone();
        let old_cache = self.cfg.ram_cache_seconds;
        let old_model = self.cfg.model_path.clone();

        updater(&mut self.cfg);
        let _ = config::save(&self.cfg);
        self.silence_gate = SilenceGate::new(self.cfg.silence_gate_db, 600);

        if old_hotkey != self.cfg.global_hotkey {
            self.mailbox
                .push(UiNotification::ReloadHotkey(self.cfg.global_hotkey.clone()));
        }

        if old_model != self.cfg.model_path && self.state == EngineState::ReadyCached {
            self.unload_worker();
        }

        if old_cache != self.cfg.ram_cache_seconds && self.state == EngineState::ReadyCached {
            if self.cfg.ram_cache_seconds == 0 {
                self.unload_worker();
            } else {
                self.enter_ready_cached();
            }
        } else {
            self.emit_state();
        }
    }

    fn shutdown_all(&mut self) {
        self.cancel_standby();
        if let Some(mic) = self.mic.take() {
            mic.stop();
        }
        if let Some(w) = self.worker.take() {
            w.shutdown();
        }
        self.state = EngineState::Unloaded;
    }

    fn set_state(&mut self, state: EngineState) {
        self.state = state;
        self.emit_state();
    }

    fn emit_state(&self) {
        let snap = self.build_snapshot();
        self.mailbox.push(UiNotification::StateChanged {
            state: self.state,
            snapshot: snap,
        });
    }

    fn notify_error(&self, title: &str, body: &str) {
        self.mailbox.push(UiNotification::Balloon {
            title: title.to_string(),
            body: body.to_string(),
            is_error: true,
        });
    }

    fn build_snapshot(&self) -> DaemonSnapshot {
        let standby_remaining_seconds = match (self.state, self.cfg.ram_cache_seconds) {
            (EngineState::ReadyCached, -1) => Some(-1),
            (EngineState::ReadyCached, _) => self.standby_expires_at.map(|exp| {
                exp.saturating_duration_since(Instant::now())
                    .as_secs() as i32
            }),
            _ => None,
        };

        DaemonSnapshot {
            version: config::CURRENT_VERSION.to_string(),
            state: self.state,
            model_id: self.cfg.model_id.clone(),
            model_name: self.cfg.model_name.clone(),
            language: self.cfg.language_code.clone(),
            typing_mode: self.cfg.typing_mode.as_str().to_string(),
            open_mic_mode: self.cfg.open_mic_mode,
            hotkey: self.cfg.global_hotkey.clone(),
            hotkey_active: self.hotkey_active.clone(),
            hotkey_error: self.hotkey_error.clone(),
            ram_cache_seconds: self.cfg.ram_cache_seconds,
            standby_remaining_seconds,
            worker_pid: self.worker.as_ref().and_then(|w| w.pid()),
            daemon_pid: std::process::id(),
            private_mb: (current_private_mb() * 10.0).round() / 10.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TypingMode;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockSink(Arc<Mutex<Vec<String>>>);
    impl TextSink for MockSink {
        fn send_backspaces(&self, count: usize) -> Result<(), String> {
            self.0.lock().unwrap().push(format!("BS:{count}"));
            Ok(())
        }
        fn send_text(&self, text: &str, _: bool, _: usize) -> Result<(), String> {
            self.0.lock().unwrap().push(format!("TXT:{text}"));
            Ok(())
        }
    }

    struct MockWorker {
        event_tx: Sender<WorkerEvent>,
        shutdown_count: Arc<AtomicUsize>,
    }
    impl AsrBackend for MockWorker {
        fn pid(&self) -> Option<u32> {
            Some(9999)
        }
        fn send(&self, msg: &ParentToWorker) -> Result<(), String> {
            match msg {
                ParentToWorker::StartSession { .. } => {
                    let _ = self.event_tx.send(WorkerEvent::SessionStarted);
                }
                ParentToWorker::EndSession => {
                    let _ = self
                        .event_tx
                        .send(WorkerEvent::Final("hello sentence".to_string()));
                    let _ = self.event_tx.send(WorkerEvent::SessionEnded);
                }
                _ => {}
            }
            Ok(())
        }
        fn shutdown(self: Box<Self>) {
            self.shutdown_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct MockMic;
    impl MicCapture for MockMic {
        fn stop(self: Box<Self>) {}
    }

    struct MockFactory {
        shutdown_count: Arc<AtomicUsize>,
        last_audio_tx: Mutex<Option<Sender<AudioEvent>>>,
        last_worker_tx: Mutex<Option<Sender<WorkerEvent>>>,
    }

    impl BackendFactory for MockFactory {
        fn spawn_worker(
            &self,
            _init_cfg: WorkerInitConfig,
            event_tx: Sender<WorkerEvent>,
        ) -> Result<Box<dyn AsrBackend>, String> {
            *self.last_worker_tx.lock().unwrap() = Some(event_tx.clone());
            Ok(Box::new(MockWorker {
                event_tx,
                shutdown_count: Arc::clone(&self.shutdown_count),
            }))
        }

        fn start_mic(
            &self,
            _device_id: String,
            _device_index: i32,
            audio_tx: Sender<AudioEvent>,
        ) -> Result<Box<dyn MicCapture>, String> {
            *self.last_audio_tx.lock().unwrap() = Some(audio_tx);
            Ok(Box::new(MockMic))
        }
    }

    fn temp_valid_model_dir() -> tempfile_dir::TempDir {
        let td = tempfile_dir::TempDir::new();
        std::fs::write(td.path.join("encoder.int8.onnx"), b"x").unwrap();
        std::fs::write(td.path.join("decoder.int8.onnx"), b"x").unwrap();
        std::fs::write(td.path.join("joiner.int8.onnx"), b"x").unwrap();
        std::fs::write(td.path.join("tokens.txt"), b"x").unwrap();
        td
    }

    mod tempfile_dir {
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(1);
        pub struct TempDir {
            pub path: PathBuf,
        }
        impl TempDir {
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!(
                    "kspeech_test_{}_{}",
                    std::process::id(),
                    SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Self { path: p }
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }
    }

    #[test]
    fn kt16_sentence_mode_with_zero_ram_cache_unloads_cleanly() {
        let model_dir = temp_valid_model_dir();
        let mut cfg = AppConfig::default();
        cfg.model_path = model_dir.path.to_string_lossy().into_owned();
        cfg.typing_mode = TypingMode::SentenceBySentence;
        cfg.ram_cache_seconds = 0;

        let typed = Arc::new(Mutex::new(Vec::new()));
        let shutdown_count = Arc::new(AtomicUsize::new(0));
        let factory = Arc::new(MockFactory {
            shutdown_count: Arc::clone(&shutdown_count),
            last_audio_tx: Mutex::new(None),
            last_worker_tx: Mutex::new(None),
        });

        let mailbox = UiMailbox::new();
        let (handle, jh) = LifecycleHandle::spawn_with_factory(
            cfg,
            mailbox,
            factory,
            Box::new(MockSink(Arc::clone(&typed))),
        );

        handle.start();
        let snap1 = handle.snapshot().unwrap();
        assert_eq!(snap1.state, EngineState::ActiveListening);

        handle.stop();
        let snap2 = handle.snapshot().unwrap();
        // KT-16: Must transition to Unloaded (NOT stuck at ActiveListening!)
        assert_eq!(snap2.state, EngineState::Unloaded);
        assert_eq!(snap2.worker_pid, None);
        assert_eq!(shutdown_count.load(Ordering::SeqCst), 1);
        assert_eq!(*typed.lock().unwrap(), vec!["TXT:hello sentence "]);

        handle.shutdown_and_wait();
        jh.join().unwrap();
    }

    #[test]
    fn ram_cache_transitions_active_to_cached_then_unloaded_on_expiry() {
        let model_dir = temp_valid_model_dir();
        let mut cfg = AppConfig::default();
        cfg.model_path = model_dir.path.to_string_lossy().into_owned();
        cfg.ram_cache_seconds = 30;

        let typed = Arc::new(Mutex::new(Vec::new()));
        let shutdown_count = Arc::new(AtomicUsize::new(0));
        let factory = Arc::new(MockFactory {
            shutdown_count: Arc::clone(&shutdown_count),
            last_audio_tx: Mutex::new(None),
            last_worker_tx: Mutex::new(None),
        });

        let mailbox = UiMailbox::new();
        let (handle, jh) = LifecycleHandle::spawn_with_factory(
            cfg,
            mailbox,
            factory,
            Box::new(MockSink(typed)),
        );

        handle.start();
        assert_eq!(handle.snapshot().unwrap().state, EngineState::ActiveListening);

        handle.stop();
        let cached = handle.snapshot().unwrap();
        assert_eq!(cached.state, EngineState::ReadyCached);
        assert_eq!(cached.worker_pid, Some(9999));

        handle.unload();
        let unloaded = handle.snapshot().unwrap();
        assert_eq!(unloaded.state, EngineState::Unloaded);
        assert_eq!(unloaded.worker_pid, None);
        assert_eq!(shutdown_count.load(Ordering::SeqCst), 1);

        handle.shutdown_and_wait();
        jh.join().unwrap();
    }

    #[test]
    fn unexpected_audio_disconnect_exits_active_listening() {
        let model_dir = temp_valid_model_dir();
        let mut cfg = AppConfig::default();
        cfg.model_path = model_dir.path.to_string_lossy().into_owned();
        cfg.ram_cache_seconds = 0;

        let typed = Arc::new(Mutex::new(Vec::new()));
        let shutdown_count = Arc::new(AtomicUsize::new(0));
        let factory = Arc::new(MockFactory {
            shutdown_count: Arc::clone(&shutdown_count),
            last_audio_tx: Mutex::new(None),
            last_worker_tx: Mutex::new(None),
        });

        let mailbox = UiMailbox::new();
        let (handle, jh) = LifecycleHandle::spawn_with_factory(
            cfg,
            mailbox,
            Arc::clone(&factory) as Arc<dyn BackendFactory>,
            Box::new(MockSink(typed)),
        );

        handle.start();
        assert_eq!(handle.snapshot().unwrap().state, EngineState::ActiveListening);

        let audio_tx = factory.last_audio_tx.lock().unwrap().clone().unwrap();
        audio_tx
            .send(AudioEvent::Stopped(Some("Device unplugged".to_string())))
            .unwrap();

        std::thread::sleep(Duration::from_millis(25));
        let snap = handle.snapshot().unwrap();
        assert_eq!(snap.state, EngineState::Unloaded);

        handle.shutdown_and_wait();
        jh.join().unwrap();
    }
}
