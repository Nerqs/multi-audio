//! Motor de áudio.
//!
//! Uma fonte (captura "loopback" de uma saída do Windows, ou uma entrada) é lida,
//! passa pelo processamento geral (volume, EQ, balanço) e é copiada para um buffer
//! circular por saída. Cada saída lê do seu buffer com reamostragem adaptativa:
//! - converte a taxa da fonte para a taxa do dispositivo;
//! - mantém o buffer cheio em "buffer base + atraso", o que dá o controle de latência;
//! - corrige o desvio de clock entre placas, para não dessincronizar com o tempo.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::dsp::{soft_clip, Biquad, EqKind};

/// Suavização de ganho por amostra (evita estalos ao mexer nos sliders).
const GAIN_SMOOTH: f32 = 0.002;
/// Correção máxima de velocidade para acompanhar o atraso (0,5%).
const MAX_RATE_ADJ: f64 = 0.005;
/// Se o buffer passar do alvo por mais que isso, descarta o excesso de uma vez.
const DROP_THRESHOLD_S: f64 = 0.040;
/// Capacidade de cada buffer, em segundos de áudio.
const RING_SECONDS: usize = 4;

pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
    /// Lê e zera (usado pelos medidores de nível).
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0f32.to_bits(), Ordering::Relaxed))
    }
    #[allow(deprecated)]
    pub fn max_with(&self, v: f32) {
        let _ = self.0.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
            (v > f32::from_bits(old)).then_some(v.to_bits())
        });
    }
}

/// Parâmetros gerais, lidos pelas threads de áudio.
pub struct MasterParams {
    pub volume: AtomicF32,
    pub muted: AtomicBool,
    pub balance: AtomicF32,
    pub bass_db: AtomicF32,
    pub mid_db: AtomicF32,
    pub treble_db: AtomicF32,
    pub mono: AtomicBool,
    pub limiter: AtomicBool,
    pub base_buffer_ms: AtomicF32,
    pub test_tone: AtomicBool,
    pub peak_l: AtomicF32,
    pub peak_r: AtomicF32,
}

impl Default for MasterParams {
    fn default() -> Self {
        Self {
            volume: AtomicF32::new(1.0),
            muted: AtomicBool::new(false),
            balance: AtomicF32::new(0.0),
            bass_db: AtomicF32::new(0.0),
            mid_db: AtomicF32::new(0.0),
            treble_db: AtomicF32::new(0.0),
            mono: AtomicBool::new(false),
            limiter: AtomicBool::new(true),
            base_buffer_ms: AtomicF32::new(40.0),
            test_tone: AtomicBool::new(false),
            peak_l: AtomicF32::new(0.0),
            peak_r: AtomicF32::new(0.0),
        }
    }
}

/// Parâmetros de uma saída.
pub struct OutputParams {
    pub volume: AtomicF32,
    pub delay_ms: AtomicF32,
    pub muted: AtomicBool,
    pub balance: AtomicF32,
    pub peak: AtomicF32,
    pub measured_ms: AtomicF32,
    pub underruns: AtomicU32,
}

impl Default for OutputParams {
    fn default() -> Self {
        Self {
            volume: AtomicF32::new(1.0),
            delay_ms: AtomicF32::new(0.0),
            muted: AtomicBool::new(false),
            balance: AtomicF32::new(0.0),
            peak: AtomicF32::new(0.0),
            measured_ms: AtomicF32::new(0.0),
            underruns: AtomicU32::new(0),
        }
    }
}

fn balance_gains(volume: f32, balance: f32, muted: bool) -> [f32; 2] {
    if muted {
        return [0.0, 0.0];
    }
    let b = balance.clamp(-1.0, 1.0);
    [volume * (1.0 - b.max(0.0)), volume * (1.0 + b.min(0.0))]
}

// ---------------------------------------------------------------------------
// Dispositivos

#[derive(Clone)]
pub struct SourceDevice {
    pub name: String,
    pub loopback: bool,
    pub device: cpal::Device,
}

pub struct Devices {
    pub outputs: Vec<(String, cpal::Device)>,
    pub inputs: Vec<(String, cpal::Device)>,
    pub default_output: Option<String>,
}

pub fn enumerate() -> Devices {
    let host = cpal::default_host();
    let list = |it: Option<Vec<cpal::Device>>| -> Vec<(String, cpal::Device)> {
        it.unwrap_or_default()
            .into_iter()
            .filter_map(|d| d.name().ok().map(|n| (n, d)))
            .collect()
    };
    Devices {
        outputs: list(host.output_devices().ok().map(|i| i.collect())),
        inputs: list(host.input_devices().ok().map(|i| i.collect())),
        default_output: host.default_output_device().and_then(|d| d.name().ok()),
    }
}

// ---------------------------------------------------------------------------
// Processamento geral (aplicado uma vez, na fonte)

struct MasterProcessor {
    m: Arc<MasterParams>,
    rate: f64,
    eq: [[Biquad; 3]; 2],
    eq_db: [f32; 3],
    gain: [f32; 2],
    target: [f32; 2],
    mono: bool,
    peak: [f32; 2],
}

impl MasterProcessor {
    fn new(m: Arc<MasterParams>, rate: f64) -> Self {
        let mut s = Self {
            m,
            rate,
            eq: [[Biquad::default(); 3]; 2],
            eq_db: [f32::NAN; 3],
            gain: [0.0; 2],
            target: [0.0; 2],
            mono: false,
            peak: [0.0; 2],
        };
        s.begin_block();
        s.gain = s.target;
        s
    }

    fn begin_block(&mut self) {
        let m = &self.m;
        let db = [m.bass_db.get(), m.mid_db.get(), m.treble_db.get()];
        const BANDS: [(EqKind, f64); 3] =
            [(EqKind::LowShelf, 120.0), (EqKind::Peak, 1000.0), (EqKind::HighShelf, 8000.0)];
        for (i, (kind, f0)) in BANDS.iter().enumerate() {
            if db[i] != self.eq_db[i] {
                let f0 = f0.min(self.rate * 0.45);
                for ch in 0..2 {
                    self.eq[ch][i].set(kind, self.rate, f0, db[i] as f64);
                }
                self.eq_db[i] = db[i];
            }
        }
        self.target =
            balance_gains(m.volume.get(), m.balance.get(), m.muted.load(Ordering::Relaxed));
        self.mono = m.mono.load(Ordering::Relaxed);
        self.peak = [0.0; 2];
    }

    #[inline]
    fn process(&mut self, mut l: f32, mut r: f32) -> (f32, f32) {
        for i in 0..3 {
            l = self.eq[0][i].process(l);
            r = self.eq[1][i].process(r);
        }
        if self.mono {
            let m = 0.5 * (l + r);
            l = m;
            r = m;
        }
        for ch in 0..2 {
            self.gain[ch] += (self.target[ch] - self.gain[ch]) * GAIN_SMOOTH;
        }
        let (l, r) = (l * self.gain[0], r * self.gain[1]);
        self.peak[0] = self.peak[0].max(l.abs());
        self.peak[1] = self.peak[1].max(r.abs());
        (l, r)
    }

    fn end_block(&self) {
        self.m.peak_l.max_with(self.peak[0]);
        self.m.peak_r.max_with(self.peak[1]);
    }
}

type Prods = Arc<Mutex<Vec<HeapProd<f32>>>>;

fn push_all(prods: &Prods, data: &[f32]) {
    if let Ok(mut prods) = prods.lock() {
        for p in prods.iter_mut() {
            // sempre em pares (L, R) para não desalinhar os canais
            let n = p.vacant_len().min(data.len()) & !1;
            p.push_slice(&data[..n]);
        }
    }
}

// ---------------------------------------------------------------------------
// Saída

struct OutputState {
    cons: HeapCons<f32>,
    p: Arc<OutputParams>,
    m: Arc<MasterParams>,
    src_rate: f64,
    base_ratio: f64,
    prev: [f32; 2],
    next: [f32; 2],
    frac: f64,
    fill_avg: f64,
    priming: bool,
    gain: [f32; 2],
}

impl OutputState {
    fn new(cons: HeapCons<f32>, p: Arc<OutputParams>, m: Arc<MasterParams>, src_rate: f64, dst_rate: f64) -> Self {
        Self {
            cons,
            p,
            m,
            src_rate,
            base_ratio: src_rate / dst_rate,
            prev: [0.0; 2],
            next: [0.0; 2],
            frac: 0.0,
            fill_avg: 0.0,
            priming: true,
            gain: [0.0; 2],
        }
    }

    fn fill_frames(&self) -> f64 {
        (self.cons.occupied_len() / 2) as f64
    }

    /// Decide a velocidade de leitura deste bloco; `None` = esperando encher o buffer.
    fn begin_block(&mut self) -> Option<f64> {
        let target_ms = (self.m.base_buffer_ms.get() + self.p.delay_ms.get()).max(5.0) as f64;
        let target = target_ms / 1000.0 * self.src_rate;
        let fill = self.fill_frames();

        if self.priming {
            if fill >= target {
                self.priming = false;
                self.fill_avg = fill;
            } else {
                self.p.measured_ms.set((fill / self.src_rate * 1000.0) as f32);
                return None;
            }
        }

        self.fill_avg += (fill - self.fill_avg) * 0.05;
        let err_s = (self.fill_avg - target) / self.src_rate;

        if err_s > DROP_THRESHOLD_S {
            // atraso diminuído de uma vez: pula direto para o alvo
            let excess = (fill - target).max(0.0) as usize;
            self.cons.skip(excess * 2);
            self.fill_avg = target;
        }

        let adj = (err_s * 0.5).clamp(-MAX_RATE_ADJ, MAX_RATE_ADJ);
        self.p.measured_ms.set((self.fill_avg / self.src_rate * 1000.0) as f32);
        Some(self.base_ratio * (1.0 + adj))
    }

    #[inline]
    fn next_frame(&mut self, ratio: f64) -> [f32; 2] {
        let t = self.frac as f32;
        let out = [
            self.prev[0] + (self.next[0] - self.prev[0]) * t,
            self.prev[1] + (self.next[1] - self.prev[1]) * t,
        ];
        self.frac += ratio;
        while self.frac >= 1.0 {
            self.frac -= 1.0;
            self.prev = self.next;
            if self.cons.occupied_len() >= 2 {
                let l = self.cons.try_pop().unwrap_or(0.0);
                let r = self.cons.try_pop().unwrap_or(0.0);
                self.next = [l, r];
            } else {
                // faltou áudio: volta a encher o buffer até o alvo
                self.priming = true;
                self.p.underruns.fetch_add(1, Ordering::Relaxed);
                self.prev = [0.0; 2];
                self.next = [0.0; 2];
                self.frac = 0.0;
                break;
            }
        }
        out
    }

    fn render<T: Sample + FromSample<f32>>(&mut self, data: &mut [T], ch: usize) {
        let ratio = self.begin_block();
        let target = balance_gains(
            self.p.volume.get(),
            self.p.balance.get(),
            self.p.muted.load(Ordering::Relaxed),
        );
        let limiter = self.m.limiter.load(Ordering::Relaxed);
        let mut peak = 0f32;

        for frame in data.chunks_mut(ch) {
            let [mut l, mut r] = match ratio {
                Some(rt) if !self.priming => self.next_frame(rt),
                _ => [0.0, 0.0],
            };
            for c in 0..2 {
                self.gain[c] += (target[c] - self.gain[c]) * GAIN_SMOOTH;
            }
            l *= self.gain[0];
            r *= self.gain[1];
            if limiter {
                l = soft_clip(l);
                r = soft_clip(r);
            } else {
                l = l.clamp(-1.0, 1.0);
                r = r.clamp(-1.0, 1.0);
            }
            peak = peak.max(l.abs()).max(r.abs());
            if ch == 1 {
                frame[0] = T::from_sample(0.5 * (l + r));
            } else {
                frame[0] = T::from_sample(l);
                frame[1] = T::from_sample(r);
                for s in frame.iter_mut().skip(2) {
                    *s = T::from_sample(0.0f32);
                }
            }
        }
        self.p.peak.max_with(peak);
    }
}

// ---------------------------------------------------------------------------
// Engine

pub struct OutputSpec {
    pub name: String,
    pub device: cpal::Device,
    pub params: Arc<OutputParams>,
}

pub struct Engine {
    _source: cpal::Stream,
    _outputs: Vec<cpal::Stream>,
    stop: Arc<AtomicBool>,
    pub errors: Arc<Mutex<Vec<String>>>,
    pub info: String,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type Errors = Arc<Mutex<Vec<String>>>;

fn err_fn(errors: &Errors, name: &str) -> impl FnMut(cpal::StreamError) + Send + 'static {
    let errors = errors.clone();
    let name = name.to_string();
    move |e| {
        if let Ok(mut v) = errors.lock() {
            v.push(format!("{name}: {e}"));
        }
    }
}

pub fn start(source: &SourceDevice, outputs: Vec<OutputSpec>, master: Arc<MasterParams>) -> Result<Engine, String> {
    let errors: Errors = Arc::new(Mutex::new(Vec::new()));

    let sup = if source.loopback {
        source.device.default_output_config()
    } else {
        source.device.default_input_config()
    }
    .map_err(|e| format!("Fonte \"{}\": {e}", source.name))?;
    let src_rate = sup.sample_rate().0;
    let src_fmt = sup.sample_format();
    let src_cfg: StreamConfig = sup.config();

    let mut prods = Vec::new();
    let mut streams = Vec::new();
    let mut opened = Vec::new();
    for spec in outputs {
        let (prod, cons) = HeapRb::<f32>::new(src_rate as usize * 2 * RING_SECONDS).split();
        match build_output(&spec, cons, src_rate, master.clone(), &errors) {
            Ok((stream, desc)) => match stream.play() {
                Ok(()) => {
                    streams.push(stream);
                    prods.push(prod);
                    opened.push(desc);
                }
                Err(e) => errors.lock().unwrap().push(format!("{}: {e}", spec.name)),
            },
            Err(e) => errors.lock().unwrap().push(format!("{}: {e}", spec.name)),
        }
    }
    let prods: Prods = Arc::new(Mutex::new(prods));

    let mproc = MasterProcessor::new(master.clone(), src_rate as f64);
    let ch = src_cfg.channels as usize;
    let ef = err_fn(&errors, &source.name);
    let dev = &source.device;
    let src_stream = match src_fmt {
        SampleFormat::F32 => in_stream::<f32>(dev, &src_cfg, ch, mproc, prods.clone(), ef),
        SampleFormat::I16 => in_stream::<i16>(dev, &src_cfg, ch, mproc, prods.clone(), ef),
        SampleFormat::U16 => in_stream::<u16>(dev, &src_cfg, ch, mproc, prods.clone(), ef),
        SampleFormat::I32 => in_stream::<i32>(dev, &src_cfg, ch, mproc, prods.clone(), ef),
        other => Err(format!("formato de amostra não suportado: {other:?}")),
    }
    .map_err(|e| format!("Fonte \"{}\": {e}", source.name))?;
    src_stream.play().map_err(|e| format!("Fonte \"{}\": {e}", source.name))?;

    let stop = Arc::new(AtomicBool::new(false));
    spawn_test_tone(master.clone(), prods, src_rate, stop.clone());

    let info = format!(
        "Fonte: {} Hz, {} canais, {:?} | Saídas: {}",
        src_rate,
        src_cfg.channels,
        src_fmt,
        if opened.is_empty() { "nenhuma".into() } else { opened.join(", ") }
    );

    Ok(Engine { _source: src_stream, _outputs: streams, stop, errors, info })
}

fn in_stream<T>(
    device: &cpal::Device,
    cfg: &StreamConfig,
    ch: usize,
    mut mproc: MasterProcessor,
    prods: Prods,
    ef: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut scratch: Vec<f32> = Vec::with_capacity(8192);
    device
        .build_input_stream(
            cfg,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if mproc.m.test_tone.load(Ordering::Relaxed) {
                    return;
                }
                mproc.begin_block();
                scratch.clear();
                for frame in data.chunks(ch) {
                    let l: f32 = frame[0].to_sample();
                    let r: f32 = if ch > 1 { frame[1].to_sample() } else { l };
                    let (l, r) = mproc.process(l, r);
                    scratch.push(l);
                    scratch.push(r);
                }
                mproc.end_block();
                push_all(&prods, &scratch);
            },
            ef,
            None,
        )
        .map_err(|e| e.to_string())
}

fn build_output(
    spec: &OutputSpec,
    cons: HeapCons<f32>,
    src_rate: u32,
    master: Arc<MasterParams>,
    errors: &Errors,
) -> Result<(cpal::Stream, String), String> {
    let sup = spec.device.default_output_config().map_err(|e| e.to_string())?;
    let fmt = sup.sample_format();
    let cfg: StreamConfig = sup.config();
    let ch = cfg.channels as usize;
    let state = OutputState::new(cons, spec.params.clone(), master, src_rate as f64, cfg.sample_rate.0 as f64);
    let ef = err_fn(errors, &spec.name);
    let d = &spec.device;
    let stream = match fmt {
        SampleFormat::F32 => out_stream::<f32>(d, &cfg, ch, state, ef),
        SampleFormat::I16 => out_stream::<i16>(d, &cfg, ch, state, ef),
        SampleFormat::U16 => out_stream::<u16>(d, &cfg, ch, state, ef),
        SampleFormat::I32 => out_stream::<i32>(d, &cfg, ch, state, ef),
        other => Err(format!("formato de amostra não suportado: {other:?}")),
    }?;
    Ok((stream, format!("{} ({} Hz)", spec.name, cfg.sample_rate.0)))
}

fn out_stream<T>(
    device: &cpal::Device,
    cfg: &StreamConfig,
    ch: usize,
    mut state: OutputState,
    ef: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    device
        .build_output_stream(
            cfg,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| state.render(data, ch),
            ef,
            None,
        )
        .map_err(|e| e.to_string())
}

/// Gera um bipe por segundo em todas as saídas, para ajustar a sincronia de ouvido.
/// Enquanto ligado, substitui o áudio da fonte.
fn spawn_test_tone(m: Arc<MasterParams>, prods: Prods, rate: u32, stop: Arc<AtomicBool>) {
    thread::spawn(move || {
        let rate_f = rate as f64;
        let mut mproc = MasterProcessor::new(m.clone(), rate_f);
        let mut start: Option<Instant> = None;
        let mut produced: u64 = 0;
        let mut buf: Vec<f32> = Vec::new();
        let beep_len = (rate_f * 0.03) as u64;
        while !stop.load(Ordering::Relaxed) {
            if !m.test_tone.load(Ordering::Relaxed) {
                start = None;
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            let t0 = *start.get_or_insert_with(|| {
                produced = 0;
                Instant::now()
            });
            let due = (t0.elapsed().as_secs_f64() * rate_f) as u64;
            buf.clear();
            mproc.begin_block();
            for i in produced..due {
                let pos = i % rate as u64;
                let s = if pos < beep_len {
                    let env = 1.0 - pos as f64 / beep_len as f64;
                    ((2.0 * std::f64::consts::PI * 1000.0 * pos as f64 / rate_f).sin() * 0.5 * env) as f32
                } else {
                    0.0
                };
                let (l, r) = mproc.process(s, s);
                buf.push(l);
                buf.push(r);
            }
            mproc.end_block();
            produced = due;
            push_all(&prods, &buf);
            thread::sleep(Duration::from_millis(5));
        }
    });
}
