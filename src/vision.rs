//! DXGI -> independent visible window memories -> stable damage -> semantic workers.
//! Backpressure is bounded at all three stages. No capture waits for a cloud reply.
use crate::{
    Shared,
    capture::Capture,
    geometry::{Area, coalesce},
    layout::{Tracker, Window},
    reading::{Apartment, Reader},
};
use anyhow::{Result, ensure};
use crossbeam_channel::{Receiver, Sender};
use image::{
    RgbImage,
    codecs::jpeg::JpegEncoder,
    imageops::{FilterType, resize},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hasher},
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub enum Request {
    Overview(u64),
    Zoom(u64, u32, Option<(u16, u16)>),
    Feedback(u64, u32, Instant),
}

pub struct Packet {
    pub ticket: u64,
    pub window: u32,
    pub revision: u64,
    pub priority: u8,
    pub at: Instant,
    pub info: Value,
    pub jpeg: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct Queue {
    inner: Mutex<VecDeque<Packet>>,
    memory: Mutex<HashMap<u32, VecDeque<(u64, Value)>>>,
}
impl Queue {
    /// Bounded semantic history per visible window. Store neither audio nor
    /// image bytes with the record. UIA providers can finish out of order.
    fn remember(&self, w: &Work, info: &Value) {
        if w.id == 0 || info["source"] == "protected" {
            return;
        }
        let mut all = self.memory.lock().unwrap();
        let rows = all.entry(w.id).or_default();
        if rows.back().is_some_and(|(rev, _)| *rev >= w.rev) {
            return;
        }
        let mut record = info.clone();
        record["has_image"] = false.into();
        record["kind"] = "history".into();
        if rows.back().is_some_and(|(_, v)| {
            v["text"] == record["text"] && v["screen_rect"] == record["screen_rect"]
        }) {
            rows.pop_back();
        }
        rows.push_back((w.rev, record));
        if rows.len() > 10 {
            rows.pop_front();
        }
    }
    pub fn recall(&self, id: u32) -> Value {
        let all = self.memory.lock().unwrap();
        let history = all.get(&id).map(|rows| {
            rows.iter()
                .rev()
                .take(5)
                .map(|(_, v)| v)
                .collect::<Vec<_>>()
        });
        json!({"window":id,"observations_newest_first":history})
    }
    fn push(&self, p: Packet) {
        let mut q = self.inner.lock().unwrap();
        if p.ticket == 0 {
            q.retain(|v| v.ticket != 0 || v.window != p.window || v.revision > p.revision);
            if q.iter().any(|v| v.ticket == 0 && v.window == p.window) {
                return;
            }
        }
        if q.len() >= 32 {
            if let Some(i) = q.iter().position(|v| v.ticket == 0) {
                q.remove(i);
            } else {
                q.pop_front();
            }
        }
        q.push_back(p);
    }
    pub fn take(&self, ticket: u64, focus: u32, earliest: Instant, only: bool) -> Option<Packet> {
        let mut q = self.inner.lock().unwrap();
        q.retain(|v| {
            if v.ticket != 0 {
                v.ticket >= ticket && v.at.elapsed() < Duration::from_secs(5)
            } else {
                v.at.elapsed() < Duration::from_secs(8)
            }
        });
        let i = q
            .iter()
            .enumerate()
            .filter(|(_, v)| {
                v.ticket == ticket
                    && (ticket != 0 || v.at >= earliest)
                    && (!only || focus == 0 || v.window == focus)
            })
            .max_by_key(|(_, v)| {
                v.priority as u64
                    + if v.window == focus { 45 } else { 0 }
                    + (v.at.elapsed().as_millis() / 40) as u64
            })
            .map(|(i, _)| i)?;
        q.remove(i)
    }
    pub fn discard_before(&self, t: Instant) {
        self.inner
            .lock()
            .unwrap()
            .retain(|v| v.ticket != 0 || v.at >= t);
    }
}

struct Work {
    ticket: u64,
    id: u32,
    rev: u64,
    priority: u8,
    at: Instant,
    rect: Area,
    center: (i32, i32),
    pixels: Vec<u8>,
    kind: &'static str,
    full: bool,
}

fn jpeg(raw: &[u8], rect: Area) -> Result<Vec<u8>> {
    let mut rgb = Vec::with_capacity(rect.pixels() as usize * 3);
    for p in raw.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[p[2], p[1], p[0]])
    }
    let original = RgbImage::from_raw(rect.width(), rect.height(), rgb)
        .ok_or_else(|| anyhow::anyhow!("无效裁剪"))?;
    let mut side = original.width().max(original.height()).min(1728);
    loop {
        let scale = (side as f32 / original.width().max(original.height()) as f32)
            .min(1080. / original.height() as f32)
            .min(1.);
        let scaled;
        let frame = if scale < 1. {
            scaled = resize(
                &original,
                ((original.width() as f32 * scale) as u32).max(1),
                ((original.height() as f32 * scale) as u32).max(1),
                FilterType::Triangle,
            );
            &scaled
        } else {
            &original
        };
        for quality in [88, 72] {
            let mut data = Vec::new();
            JpegEncoder::new_with_quality(&mut data, quality).encode_image(frame)?;
            if data.len() <= 188_000 {
                return Ok(data);
            }
        }
        ensure!(side > 160, "图像超过传输限制");
        side = side * 3 / 4;
    }
}

fn classify(live: Arc<Shared>, incoming: Receiver<Work>, queue: Arc<Queue>) -> Result<()> {
    let _apartment = Apartment::open()?;
    let reader = Reader::new(true);
    {
        let mut h = live.hud.lock().unwrap();
        (h.uia, h.ocr) = reader.available();
    }
    while live.running() {
        let Ok(w) = incoming.recv_timeout(Duration::from_millis(60)) else {
            continue;
        };
        if w.ticket == 0 && w.at.elapsed() > Duration::from_secs(2) {
            continue;
        }
        let reading = if w.full {
            Default::default()
        } else {
            reader.read(w.rect, w.center, &w.pixels)
        };
        let protected = reading.protected || reader.focused_password();
        let use_text = live.options.text_first
            && reading.direct
            && !reading.text.is_empty()
            && !w.full
            && w.kind == "change";
        let image = if protected || use_text {
            None
        } else {
            Some(jpeg(&w.pixels, w.rect)?)
        };
        let text = if protected {
            String::new()
        } else {
            reading.text
        };
        let important = ["错误", "失败", "完成", "警告", "error", "failed", "warning"]
            .iter()
            .any(|s| text.to_lowercase().contains(s));
        let source = if protected {
            "protected"
        } else if text.is_empty() {
            "vision"
        } else {
            reading.source
        };
        let info = json!({"kind":w.kind,"window":w.id,"revision":w.rev,"screen_rect":w.rect,
            "source":source,"text":text,"has_image":image.is_some()});
        if w.id != 0 {
            let mut h = live.hud.lock().unwrap();
            if !h.windows.iter().any(|v| v.id == w.id) && w.ticket == 0 {
                continue;
            }
            h.history.retain(|(id, _, rev)| *id != w.id || *rev > w.rev);
            if !h.history.iter().any(|(id, _, _)| *id == w.id) {
                h.history.push((w.id, source.to_string(), w.rev));
            }
        }
        queue.remember(&w, &info);
        queue.push(Packet {
            ticket: w.ticket,
            window: w.id,
            revision: w.rev,
            priority: w.priority + if important { 42 } else { 0 },
            at: w.at,
            info,
            jpeg: image,
        });
    }
    Ok(())
}

struct Memory {
    pending: Vec<Area>,
    since: Instant,
    last: Instant,
    last_emit: Instant,
    wave: Instant,
    bursts: u32,
    recent: VecDeque<(Area, u64, Instant)>,
    revision: u64,
    geometry: Vec<Area>,
    title: String,
}
impl Memory {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            pending: Vec::new(),
            since: now,
            last: now,
            last_emit: now - Duration::from_secs(1),
            wave: now,
            bursts: 0,
            recent: VecDeque::new(),
            revision: 0,
            geometry: vec![],
            title: String::new(),
        }
    }
    fn mark(&mut self, area: Area) {
        let now = Instant::now();
        if self.pending.is_empty() {
            self.since = now
        }
        if now.duration_since(self.wave) > Duration::from_millis(750) {
            self.wave = now;
            self.bursts = 0;
        }
        if now.duration_since(self.last) > Duration::from_millis(5) {
            self.bursts += 1;
        }
        self.last = now;
        if self.pending.len() >= 12 {
            let all = self.pending.drain(..).fold(area, Area::union);
            self.pending.push(all)
        } else {
            coalesce(&mut self.pending, area, 32);
        }
    }
    fn score(&self, w: &Window, pin: u32, task: u32) -> u8 {
        (if w.front { 25 } else { 0 })
            + (if w.id == pin { 48 } else { 0 })
            + (if w.id == task { 55 } else { 0 })
            + (self.since.elapsed().as_millis() / 40).min(70) as u8
    }
    fn due(&self) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        let hot = self.bursts >= 7 && self.last.elapsed().as_millis() < 130;
        let limit = if hot { 1250 } else { 160 };
        self.last_emit.elapsed().as_millis() >= limit
            && (self.last.elapsed().as_millis() >= 48 || self.since.elapsed().as_millis() > 240)
    }
}

fn copy_rect(d: &Capture, a: Area) -> Vec<u8> {
    let stride = d.area.width() as usize * 4;
    let mut buf = Vec::with_capacity(a.pixels() as usize * 4);
    for y in a.y..a.b {
        let i = y as usize * stride + a.x as usize * 4;
        buf.extend_from_slice(&d.pixels[i..i + a.width() as usize * 4]);
    }
    buf
}
fn overview(d: &Capture, own: &[Area], ticket: u64) -> Work {
    // Share the full primary-display baseline while hiding omnicu's own HUD so
    // its meter and status refreshes cannot become a self-observation loop.
    let mut pixels = d.pixels.clone();
    let stride = d.area.width() as usize * 4;
    for r in own {
        for y in r.y..r.b {
            let i = y as usize * stride + r.x as usize * 4;
            let end = i + r.width() as usize * 4;
            pixels[i..end].fill(0);
        }
    }
    Work {
        ticket,
        id: 0,
        rev: 0,
        priority: 200,
        at: Instant::now(),
        rect: d.area,
        center: (0, 0),
        pixels,
        kind: "overview",
        full: true,
    }
}

fn detail(
    d: &Capture,
    w: &Window,
    m: &mut Memory,
    priority: u8,
    ticket: u64,
    zoom: bool,
    point: Option<(u16, u16)>,
) -> Option<Work> {
    let (a, hit) = if zoom {
        let a = if let Some((nx, ny)) = point {
            let (x, y) = w.bounds.normalized(nx, ny)?;
            let v = w.visible.iter().find(|r| r.contains(x, y))?;
            v.intersect(Area::new(x - 384, y - 256, x + 384, y + 256))?
        } else {
            *w.visible.iter().max_by_key(|v| v.pixels())?
        };
        (a, a)
    } else {
        let change = m.pending.first().copied()?;
        let (a, hit) = w
            .visible
            .iter()
            .filter_map(|v| v.intersect(change).map(|c| (v, c)))
            .max_by_key(|(_, c)| c.pixels())?;
        (a.intersect(hit.pad(68))?, hit)
    };
    let pixels = copy_rect(d, a);
    let mut hasher = DefaultHasher::new();
    hasher.write(&pixels);
    let digest = hasher.finish();
    // A coalesced rectangle can cross an occluder. Keep only its remaining
    // visible pieces, never the original (which would be requeued forever).
    let mut rest = Vec::new();
    for dirty in m.pending.drain(..) {
        for visible in &w.visible {
            if let Some(slice) = dirty.intersect(*visible) {
                slice.pieces(a, &mut rest)
            }
        }
    }
    rest.sort_unstable_by_key(|r| std::cmp::Reverse(r.pixels()));
    m.pending = rest.into_iter().take(20).collect();
    m.last_emit = Instant::now();
    if ticket == 0
        && m.recent
            .iter()
            .any(|(rect, h, t)| *rect == a && *h == digest && t.elapsed().as_secs() < 3)
    {
        return None;
    }
    m.recent.push_back((a, digest, Instant::now()));
    while m.recent.len() > 8 {
        m.recent.pop_front();
    }
    m.revision += 1;
    Some(Work {
        ticket,
        id: w.id,
        rev: m.revision,
        priority,
        at: Instant::now(),
        rect: a,
        center: ((hit.x + hit.r) / 2, (hit.y + hit.b) / 2),
        pixels,
        kind: if zoom { "zoom" } else { "change" },
        full: zoom,
    })
}

fn screen_detail(d: &Capture, m: &mut Memory, priority: u8, ticket: u64) -> Option<Work> {
    let hit = m.pending.first().copied()?;
    let a = hit.pad(68).intersect(d.area)?;
    let pixels = copy_rect(d, a);
    let mut hasher = DefaultHasher::new();
    hasher.write(&pixels);
    let digest = hasher.finish();
    let mut rest = Vec::new();
    for dirty in m.pending.drain(..) {
        dirty.pieces(a, &mut rest)
    }
    m.pending = rest.into_iter().take(20).collect();
    m.last_emit = Instant::now();
    if ticket == 0
        && m
            .recent
            .iter()
            .any(|(rect, h, t)| *rect == a && *h == digest && t.elapsed().as_secs() < 3)
    {
        return None;
    }
    m.recent.push_back((a, digest, Instant::now()));
    while m.recent.len() > 8 {
        m.recent.pop_front();
    }
    m.revision += 1;
    Some(Work {
        ticket,
        id: 0,
        rev: m.revision,
        priority,
        at: Instant::now(),
        rect: a,
        center: ((hit.x + hit.r) / 2, (hit.y + hit.b) / 2),
        pixels,
        kind: "screen_change",
        full: false,
    })
}

/// Compare only dirty pixels. A tiny blinking caret, color-rounding noise,
/// and unchanged regions reported by a compositor never become jobs.
fn meaningful(now: &[u8], old: &[u8], stride: usize, a: Area) -> Option<Area> {
    let (mut x, mut y, mut r, mut b) = (a.r, a.b, a.x, a.y);
    let mut count = 0;
    for j in a.y..a.b {
        let offset = j as usize * stride;
        let row = offset + a.x as usize * 4..offset + a.r as usize * 4;
        if now[row.clone()] == old[row] {
            continue;
        }
        for i in a.x..a.r {
            let k = offset + i as usize * 4;
            if (0..3).any(|c| now[k + c].abs_diff(old[k + c]) > 12) {
                x = x.min(i);
                y = y.min(j);
                r = r.max(i + 1);
                b = b.max(j + 1);
                count += 1;
            }
        }
        if x == a.x && r == a.r && count > 2048 {
            return Some(a);
        }
    }
    (count >= 8 && !(r - x <= 3 && b - y <= 48)).then(|| Area::new(x, y, r, b))
}

pub fn run(live: Arc<Shared>, commands: Receiver<Request>, queue: Arc<Queue>) -> Result<()> {
    let (jobs, rx) = crossbeam_channel::bounded(4);
    let (urgent, fast) = crossbeam_channel::bounded(3);
    for channel in [rx, fast] {
        let s = live.clone();
        let q = queue.clone();
        live.worker(move || classify(s, channel, q));
    }
    let mut d = Capture::new()?;
    live.hud.lock().unwrap().size = d.area;
    let mut tracker = Tracker::default();
    let mut windows = Vec::new();
    let mut own = Vec::<Area>::new();
    let mut memories = HashMap::<u32, Memory>::new();
    let mut screen = Memory::new();
    let mut scan = Instant::now() - Duration::from_secs(1);
    let mut old = Vec::new();
    let mut frames = 0;
    let mut filtered = 0;
    let stride = d.area.width() as usize * 4;
    while live.running() {
        let updated = d.update()?;
        if old.is_empty() && !updated {
            continue;
        }
        let command = commands.try_recv().ok();
        let rescan = scan.elapsed().as_millis() >= 120 || command.is_some();
        if rescan {
            windows = tracker.scan(d.area);
            own = tracker.own.clone();
            if live.options.practice {
                windows.retain(|w| w.pid == std::process::id() && w.title == "omnicu · 练习区");
            }
            memories.retain(|id, _| windows.iter().any(|w| w.id == *id));
            queue
                .memory
                .lock()
                .unwrap()
                .retain(|id, _| memories.contains_key(id));
            for w in &mut windows {
                let mem = memories.entry(w.id).or_insert_with(Memory::new);
                if mem.geometry != w.visible || mem.title != w.title {
                    mem.pending.clear();
                    mem.recent.clear();
                    mem.geometry = w.visible.clone();
                    mem.title = w.title.clone();
                    for a in &w.visible {
                        mem.mark(*a)
                    }
                }
                w.revision = mem.revision;
            }
            scan = Instant::now();
        }
        if updated {
            frames += 1;
            if old.is_empty() {
                old = d.pixels.clone()
            } else {
                for a in d.changes.iter().copied() {
                    if let Some(c) = meaningful(&d.pixels, &old, stride, a) {
                        let mut history = live.damage.lock().unwrap();
                        if history.len() >= 1024 {
                            history.pop_front();
                        }
                        history.push_back((Instant::now(), c));
                        drop(history);

                        // Window memories receive their own visible intersections below.
                        // Keep the uncovered pieces in a screen-level memory so desktop
                        // background and untracked-window changes are not lost.
                        let mut uncovered = vec![c];
                        for w in &windows {
                            for visible in &w.visible {
                                let mut rest = Vec::new();
                                for region in uncovered.drain(..) {
                                    region.pieces(*visible, &mut rest);
                                }
                                uncovered = rest;
                                if uncovered.is_empty() {
                                    break;
                                }
                            }
                            if uncovered.is_empty() {
                                break;
                            }
                        }
                        for visible in &own {
                            let mut rest = Vec::new();
                            for region in uncovered.drain(..) {
                                region.pieces(*visible, &mut rest);
                            }
                            uncovered = rest;
                            if uncovered.is_empty() {
                                break;
                            }
                        }
                        for region in uncovered {
                            screen.mark(region);
                        }
                    }
                    for w in &windows {
                        for v in &w.visible {
                            if let Some(hit) = a.intersect(*v) {
                                if let Some(c) = meaningful(&d.pixels, &old, stride, hit) {
                                    memories.get_mut(&w.id).unwrap().mark(c);
                                } else {
                                    filtered += 1
                                }
                            }
                        }
                    }
                    for y in a.y..a.b {
                        let i = y as usize * stride + a.x as usize * 4;
                        let end = i + a.width() as usize * 4;
                        old[i..end].copy_from_slice(&d.pixels[i..end]);
                    }
                }
            }
        }
        let pin = live.pinned.load(Ordering::Relaxed);
        let task = live.task_window.load(Ordering::Relaxed);
        if let Some(cmd) = command {
            match cmd {
                Request::Overview(ticket) => {
                    for m in memories.values_mut() {
                        m.pending.clear();
                    }
                    send_urgent(&urgent, overview(&d, &own, ticket))?;
                }
                Request::Zoom(ticket, id, _) | Request::Feedback(ticket, id, _) => {
                    let (zoom, point) = match cmd {
                        Request::Zoom(_, _, p) => (true, p),
                        _ => (false, None),
                    };
                    let w = windows.iter().find(|w| w.id == id).or_else(|| {
                        if id == 0 {
                            windows.iter().find(|w| w.front)
                        } else {
                            None
                        }
                    });
                    let job = w.and_then(|w| {
                        let m = memories.get_mut(&w.id)?;
                        if let Request::Feedback(_, _, since) = cmd {
                            // A speculative worker may have consumed the change
                            // before the action settles. Re-read its area now.
                            let mut changes = m
                                .recent
                                .iter()
                                .filter(|(_, _, at)| *at >= since)
                                .map(|(a, _, _)| *a)
                                .chain(m.pending.iter().copied());
                            if let Some(all) = changes.next().map(|a| changes.fold(a, Area::union))
                            {
                                m.pending.clear();
                                m.pending.push(all);
                            }
                        }
                        detail(&d, w, m, 200, ticket, zoom, point)
                    });
                    if let Some(job) = job {
                        send_urgent(&urgent, job)?
                    } else {
                        queue.push(Packet{ticket,window:id,revision:0,priority:200,at:Instant::now(),
                            info:json!({"kind":if w.is_some(){"unchanged"}else{"not_visible"},"window":id}),jpeg:None});
                    }
                }
            }
        }
        if !jobs.is_full() {
            let chosen = windows
                .iter()
                .filter(|w| memories[&w.id].due())
                .max_by_key(|w| memories[&w.id].score(w, pin, task));
            let screen_due = screen.due();
            let screen_score = if screen_due {
                (screen.since.elapsed().as_millis() / 40).min(70) as u16
            } else {
                0
            };
            let window_score = chosen
                .map(|w| memories[&w.id].score(w, pin, task) as u16)
                .unwrap_or(0);
            if screen_due && screen_score >= window_score {
                if let Some(job) = screen_detail(&d, &mut screen, 160, 0) {
                    let _ = jobs.try_send(job);
                }
            } else if let Some(w) = chosen {
                let mem = memories.get_mut(&w.id).unwrap();
                let priority = mem.score(w, pin, task);
                if let Some(job) = detail(&d, w, mem, priority, 0, false, None) {
                    let _ = jobs.try_send(job);
                } else {
                    filtered += 1
                }
            }
        }
        if rescan {
            let mut h = live.hud.lock().unwrap();
            h.windows = windows.clone();
            h.frames = frames;
            h.filtered = filtered;
            h.history.retain(|(id, _, _)| memories.contains_key(id));
        }
    }
    Ok(())
}
fn send_urgent(tx: &Sender<Work>, job: Work) -> Result<()> {
    tx.try_send(job)
        .map_err(|_| anyhow::anyhow!("视觉反馈通道繁忙，已暂停"))
}
