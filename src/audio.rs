//! Independent WASAPI streams. No network, compression or inference in callbacks.
use crate::Shared;
use anyhow::{Result, anyhow, bail};
use cpal::{
    Device, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use earshot::{VoiceActivityDetector, VoiceActivityProfile};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;

pub enum Speech {
    Begin(Vec<u8>),
    More(Vec<u8>),
    End,
}

#[derive(Default, Clone)]
pub struct Playback(Arc<Mutex<Output>>);
#[derive(Default)]
struct Output {
    pcm: VecDeque<i16>,
    // Render reference at 8 kHz for near/far-end discrimination.
    reference: VecDeque<f32>,
    phase: u64,
    count: u64,
}

impl Playback {
    pub fn push(&self, bytes: &[u8]) {
        let mut out = self.0.lock().unwrap();
        if out.pcm.len() < 24000 * 30 {
            out.pcm.extend(
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| i16::from_le_bytes([p[0], p[1]])),
            );
        }
    }
    pub fn clear(&self) {
        self.0.lock().unwrap().pcm.clear()
    }
    fn render<T: Sample + FromSample<f32>>(&self, buf: &mut [T], channels: usize, rate: u64) {
        let Ok(mut o) = self.0.try_lock() else {
            buf.fill(T::EQUILIBRIUM);
            return;
        };
        for frame in buf.chunks_exact_mut(channels) {
            let v = o.pcm.front().copied().unwrap_or_default() as f32 / 32768.;
            frame.fill(T::from_sample(v));
            o.phase += 24000;
            while o.phase >= rate {
                o.phase -= rate;
                let s = o.pcm.pop_front().unwrap_or(0);
                if o.count.is_multiple_of(3) {
                    if o.reference.len() >= 4000 {
                        o.reference.pop_front();
                    }
                    o.reference.push_back(s as f32);
                }
                o.count += 1;
            }
        }
    }
    fn echo(&self, frame: &[i16]) -> bool {
        let reference: Vec<f32> = self.0.lock().unwrap().reference.iter().copied().collect();
        if reference.len() < 160 || reference.iter().all(|v| v.abs() < 50.) {
            return false;
        }
        let mic: Vec<f32> = frame
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| (s[0] as f32 + s[1] as f32) * 0.5)
            .collect();
        let power = mic.iter().map(|v| v * v).sum::<f32>();
        if power < 1e5 {
            return false;
        }
        reference.windows(mic.len()).any(|seg| {
            let mut energy = 0.;
            let mut cross = 0.;
            for (&v, &m) in seg.iter().zip(&mic) {
                energy += v * v;
                cross += v * m
            }
            cross * cross > power * energy * 0.24 && energy > 1e5
        })
    }
}

fn record<T: SizedSample>(
    dev: &Device,
    config: &StreamConfig,
    tx: crossbeam_channel::Sender<Vec<f32>>,
    live: Arc<Shared>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let on_error = live.clone();
    Ok(dev.build_input_stream(
        config,
        move |buf: &[T], _| {
            let mono = buf
                .chunks_exact(channels)
                .map(|frame| {
                    frame.iter().map(|&x| f32::from_sample(x)).sum::<f32>() / channels as f32
                })
                .collect();
            if tx.try_send(mono).is_err() {
                live.fail("音频积压，已停止以避免处理过期指令")
            }
        },
        move |_| on_error.fail("麦克风断开"),
        None,
    )?)
}

fn speaker<T: SizedSample + FromSample<f32>>(
    dev: &Device,
    config: &StreamConfig,
    output: Playback,
    live: Arc<Shared>,
) -> Result<Stream> {
    let channels = config.channels as usize;
    let rate = config.sample_rate.0 as u64;
    Ok(dev.build_output_stream(
        config,
        move |data: &mut [T], _| output.render(data, channels, rate),
        move |_| live.fail("扬声器断开"),
        None,
    )?)
}

pub fn run(live: Arc<Shared>, voice: mpsc::Sender<Speech>, output: Playback) -> Result<()> {
    let host = cpal::default_host();
    let input = host
        .default_input_device()
        .ok_or_else(|| anyhow!("未找到默认麦克风"))?;
    let play = host
        .default_output_device()
        .ok_or_else(|| anyhow!("未找到默认扬声器"))?;
    let ic = input.default_input_config()?;
    let oc = play.default_output_config()?;
    let (tx, rx) = crossbeam_channel::bounded(64);
    let mic = match ic.sample_format() {
        SampleFormat::F32 => record::<f32>(&input, &ic.config(), tx, live.clone()),
        SampleFormat::I16 => record::<i16>(&input, &ic.config(), tx, live.clone()),
        SampleFormat::I32 => record::<i32>(&input, &ic.config(), tx, live.clone()),
        _ => bail!("不支持的录音格式"),
    }?;
    let sound = match oc.sample_format() {
        SampleFormat::F32 => speaker::<f32>(&play, &oc.config(), output.clone(), live.clone()),
        SampleFormat::I16 => speaker::<i16>(&play, &oc.config(), output.clone(), live.clone()),
        SampleFormat::I32 => speaker::<i32>(&play, &oc.config(), output.clone(), live.clone()),
        _ => bail!("不支持的播放格式"),
    }?;
    let mut vad = VoiceActivityDetector::new(VoiceActivityProfile::AGGRESSIVE);
    let rate = ic.sample_rate().0 as u64;
    let mut phase = 0u64;
    let mut frame = Vec::with_capacity(320);
    let mut pre = VecDeque::<Vec<u8>>::new();
    let (mut talking, mut speech, mut quiet, mut length) = (false, 0, 0, 0);
    let mut noise = 45f32;
    mic.play()?;
    sound.play()?;
    live.hud.lock().unwrap().mic = true;
    while live.running() {
        let Ok(samples) = rx.recv_timeout(Duration::from_millis(50)) else {
            continue;
        };
        for s in samples {
            phase += 16000;
            while phase >= rate {
                phase -= rate;
                frame.push((s.clamp(-1., 1.) * 32767.) as i16);
                if frame.len() != 320 {
                    continue;
                }
                let level = (frame.iter().map(|&v| (v as f32).powi(2)).sum::<f32>() / 320.).sqrt();
                let echo = level > 45. && output.echo(&frame);
                if echo {
                    frame.fill(0)
                }
                let spoken = vad.predict_16khz(&frame).unwrap_or(false)
                    && !echo
                    && level > (noise * 1.65).clamp(60., 700.);
                if !spoken && !talking && !echo {
                    noise = 0.985 * noise + 0.015 * level.min(850.)
                }
                let bytes = frame
                    .drain(..)
                    .flat_map(i16::to_le_bytes)
                    .collect::<Vec<u8>>();
                if talking {
                    quiet = if spoken { 0 } else { quiet + 1 };
                    length += 1;
                    voice
                        .try_send(Speech::More(bytes))
                        .map_err(|_| anyhow!("语音通道积压"))?;
                    if quiet >= 22 || length >= 2250 {
                        voice
                            .try_send(Speech::End)
                            .map_err(|_| anyhow!("语音通道积压"))?;
                        talking = false;
                        speech = 0;
                    }
                } else {
                    if pre.len() >= 17 {
                        pre.pop_front();
                    }
                    pre.push_back(bytes);
                    speech = if spoken {
                        speech + 1
                    } else {
                        (speech - 1).max(0)
                    };
                    if speech >= 5 {
                        voice
                            .try_send(Speech::Begin(pre.drain(..).flatten().collect()))
                            .map_err(|_| anyhow!("语音通道积压"))?;
                        talking = true;
                        quiet = 0;
                        length = 0;
                    }
                }
                let mut h = live.hud.lock().unwrap();
                h.level = (level / 3200.).min(1.);
                h.talking = talking;
            }
        }
    }
    Ok(())
}
