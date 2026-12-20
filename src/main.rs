#![windows_subsystem = "windows"]
mod audio;
mod capture;
mod cloud;
mod control;
mod geometry;
mod layout;
mod reading;
mod ui;
mod vision;

use crate::layout::Window;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Copy)]
pub struct Options {
    pub text_first: bool,
    pub proactive: bool,
    pub control: bool,
    pub practice: bool,
    pub interval_ms: u64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            text_first: false,
            proactive: true,
            control: true,
            practice: false,
            interval_ms: 900,
        }
    }
}

#[derive(Default, Clone)]
pub struct Hud {
    pub message: String,
    pub user: String,
    pub assistant: String,
    pub action: String,
    pub frames: u64,
    pub pictures: u64,
    pub bytes: u64,
    pub texts: u64,
    pub filtered: u64,
    pub mic: bool,
    pub net: bool,
    pub uia: bool,
    pub ocr: bool,
    pub talking: bool,
    pub level: f32,
    pub decisions: u64,
    pub last_ms: u64,
    pub size: geometry::Area,
    pub windows: Vec<Window>,
    pub history: Vec<(u32, String, u64)>,
}

pub struct Shared {
    pub options: Options,
    pub hud: Mutex<Hud>,
    pub pinned: AtomicU32,
    pub generation: AtomicU64,
    pub damage: Mutex<std::collections::VecDeque<(std::time::Instant, geometry::Area)>>,
    pub task_window: AtomicU32,
    alive: AtomicBool,
    pub ended: AtomicBool,
}

impl Shared {
    fn start(options: Options) -> Arc<Self> {
        let live = Arc::new(Self {
            options,
            alive: AtomicBool::new(true),
            ended: AtomicBool::new(false),
            hud: Mutex::new(Hud {
                message: "正在连接…".into(),
                ..Default::default()
            }),
            pinned: AtomicU32::new(0),
            generation: AtomicU64::new(0),
            damage: Mutex::new(Default::default()),
            task_window: AtomicU32::new(0),
        });
        let s = live.clone();
        thread::spawn(move || {
            if std::panic::catch_unwind(|| run(s.clone())).is_err() {
                s.fail("后台错误，已退出控制")
            }
            s.ended.store(true, Ordering::Release);
        });
        live
    }
    pub fn running(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
    pub fn fail(&self, message: &str) {
        if self.alive.swap(false, Ordering::AcqRel) {
            let mut h = self.hud.lock().unwrap_or_else(|e| e.into_inner());
            h.message = message.to_string();
            h.mic = false;
            h.net = false;
            h.talking = false;
            h.level = 0.;
        }
    }
    pub fn worker(
        self: &Arc<Self>,
        job: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    ) -> thread::JoinHandle<()> {
        let s = self.clone();
        thread::spawn(
            move || match std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => s.fail(&e.to_string()),
                Err(_) => s.fail("后台线程异常，已停止共享"),
            },
        )
    }
}
fn run(live: Arc<Shared>) {
    let (speech_tx, speech_rx) = tokio::sync::mpsc::channel(256);
    let (cmd_tx, cmd_rx) = crossbeam_channel::bounded(16);
    let pictures = Arc::new(vision::Queue::default());
    let output = audio::Playback::default();
    let s = live.clone();
    let emergency = live.worker(move || {
        while s.running() {
            if control::emergency() {
                s.fail("已紧急停止");
                break;
            }
            thread::sleep(Duration::from_millis(12));
        }
        Ok(())
    });
    let s = live.clone();
    let p = pictures.clone();
    let camera = live.worker(move || vision::run(s, cmd_rx, p));
    let s = live.clone();
    let audio = output.clone();
    let mic = live.worker(move || audio::run(s, speech_tx, audio));
    let s = live.clone();
    let brain = live.worker(move || cloud::run(s, speech_rx, output, cmd_tx, pictures));
    for t in [emergency, mic, camera, brain] {
        let _ = t.join();
    }
}

fn main() -> eframe::Result<()> {
    ui::run()
}
