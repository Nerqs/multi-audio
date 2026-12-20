#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod dsp;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use audio::{Engine, MasterParams, OutputParams, OutputSpec, SourceDevice};
use config::{Config, MasterCfg, OutputCfg};

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MultiAudio")
            .with_inner_size([780.0, 760.0])
            .with_min_inner_size([560.0, 420.0])
            // o WASAPI (cpal) precisa de COM em modo MTA; arrastar-e-soltar forçaria STA
            .with_drag_and_drop(false),
        ..Default::default()
    };
    eframe::run_native("MultiAudio", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

struct OutputEntry {
    cfg: OutputCfg,
    device: Option<cpal::Device>,
    params: Arc<OutputParams>,
    meter: f32,
}

struct App {
    master_cfg: MasterCfg,
    master: Arc<MasterParams>,
    sources: Vec<SourceDevice>,
    source_idx: Option<usize>,
    outputs: Vec<OutputEntry>,
    engine: Option<Engine>,
    running: bool,
    status: String,
    errors: Vec<String>,
    meters: [f32; 2],
    dirty: bool,
    last_save: Instant,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let cfg = Config::load();
        let mut app = Self {
            master_cfg: cfg.master.clone(),
            master: Arc::new(MasterParams::default()),
            sources: Vec::new(),
            source_idx: None,
            outputs: cfg
                .outputs
                .iter()
                .map(|c| OutputEntry { cfg: c.clone(), device: None, params: Default::default(), meter: 0.0 })
                .collect(),
            engine: None,
            running: false,
            status: "Parado".into(),
            errors: Vec::new(),
            meters: [0.0; 2],
            dirty: false,
            last_save: Instant::now(),
        };
        app.refresh_devices(cfg.source.clone().map(|s| (s, cfg.source_loopback)));
        app.apply_params();
        if cfg.running {
            app.running = true;
            app.restart();
        }
        app
    }

    fn source(&self) -> Option<&SourceDevice> {
        self.source_idx.and_then(|i| self.sources.get(i))
    }

    /// Nome do dispositivo de saída que está sendo usado como fonte (não pode tocar nele).
    fn source_output_name(&self) -> Option<String> {
        self.source().filter(|s| s.loopback).map(|s| s.name.clone())
    }

    fn refresh_devices(&mut self, wanted_source: Option<(String, bool)>) {
        let devs = audio::enumerate();
        let wanted = wanted_source.or_else(|| self.source().map(|s| (s.name.clone(), s.loopback)));

        self.sources = devs
            .outputs
            .iter()
            .map(|(n, d)| SourceDevice { name: n.clone(), loopback: true, device: d.clone() })
            .chain(devs.inputs.iter().map(|(n, d)| SourceDevice { name: n.clone(), loopback: false, device: d.clone() }))
            .collect();

        self.source_idx = wanted
            .and_then(|(n, lb)| self.sources.iter().position(|s| s.name == n && s.loopback == lb))
            .or_else(|| {
                // padrão: um cabo virtual, se existir; senão a saída padrão do Windows
                self.sources
                    .iter()
                    .position(|s| s.loopback && s.name.to_lowercase().contains("cable"))
                    .or_else(|| {
                        devs.default_output
                            .as_ref()
                            .and_then(|d| self.sources.iter().position(|s| s.loopback && &s.name == d))
                    })
            });

        for e in &mut self.outputs {
            e.device = None;
        }
        for (name, dev) in devs.outputs {
            match self.outputs.iter_mut().find(|e| e.cfg.name == name) {
                Some(e) => e.device = Some(dev),
                None => self.outputs.push(OutputEntry {
                    cfg: OutputCfg { name, ..Default::default() },
                    device: Some(dev),
                    params: Default::default(),
                    meter: 0.0,
                }),
            }
        }
        // conectados primeiro
        self.outputs.sort_by_key(|e| e.device.is_none());
    }

    fn restart(&mut self) {
        self.engine = None;
        if !self.running {
            self.status = "Parado".into();
            return;
        }
        let Some(source) = self.source().cloned() else {
            self.status = "Escolha uma fonte de áudio".into();
            self.running = false;
            return;
        };
        let skip = self.source_output_name();
        let specs: Vec<OutputSpec> = self
            .outputs
            .iter()
            .filter(|e| e.cfg.enabled && Some(&e.cfg.name) != skip.as_ref())
            .filter_map(|e| {
                e.device.clone().map(|device| OutputSpec { name: e.cfg.name.clone(), device, params: e.params.clone() })
            })
            .collect();
        for e in &self.outputs {
            e.params.underruns.store(0, Ordering::Relaxed);
        }
        match audio::start(&source, specs, self.master.clone()) {
            Ok(engine) => {
                self.status = engine.info.clone();
                self.engine = Some(engine);
            }
            Err(e) => {
                self.status = format!("Erro: {e}");
                self.running = false;
            }
        }
    }

    fn apply_params(&self) {
        let m = &self.master;
        let c = &self.master_cfg;
        m.volume.set(c.volume);
        m.muted.store(c.muted, Ordering::Relaxed);
        m.balance.set(c.balance);
        m.bass_db.set(c.bass_db);
        m.mid_db.set(c.mid_db);
        m.treble_db.set(c.treble_db);
        m.mono.store(c.mono, Ordering::Relaxed);
        m.limiter.store(c.limiter, Ordering::Relaxed);
        m.base_buffer_ms.set(c.base_buffer_ms);
        for e in &self.outputs {
            e.params.volume.set(e.cfg.volume);
            e.params.delay_ms.set(e.cfg.delay_ms);
            e.params.muted.store(e.cfg.muted, Ordering::Relaxed);
            e.params.balance.set(e.cfg.balance);
        }
    }

    fn save(&mut self) {
        Config {
            source: self.source().map(|s| s.name.clone()),
            source_loopback: self.source().map(|s| s.loopback).unwrap_or(true),
            running: self.running,
            master: self.master_cfg.clone(),
            outputs: self.outputs.iter().map(|e| e.cfg.clone()).collect(),
        }
        .save();
        self.dirty = false;
        self.last_save = Instant::now();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.engine = None;
        self.save();
    }
}

/// Converte pico linear em fração de -60 dB..0 dB.
fn level_frac(peak: f32) -> f32 {
    let db = 20.0 * peak.max(1e-6).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn meter(ui: &mut egui::Ui, peak: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 2.0, Color32::from_gray(40));
    let f = level_frac(peak);
    let color = if peak >= 0.98 {
        Color32::from_rgb(230, 70, 60)
    } else if f > 0.85 {
        Color32::from_rgb(230, 190, 60)
    } else {
        Color32::from_rgb(80, 200, 110)
    };
    let mut fill = rect;
    fill.set_width(rect.width() * f);
    p.rect_filled(fill, 2.0, color);
}

fn pct(v: f64, _: std::ops::RangeInclusive<usize>) -> String {
    format!("{:.0}%", v * 100.0)
}

fn bal(v: f64, _: std::ops::RangeInclusive<usize>) -> String {
    if v.abs() < 0.005 {
        "Centro".into()
    } else if v < 0.0 {
        format!("E {:.0}", -v * 100.0)
    } else {
        format!("D {:.0}", v * 100.0)
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(40));

        if let Some(engine) = &self.engine {
            if let Ok(mut errs) = engine.errors.lock() {
                self.errors.append(&mut errs);
            }
            let n = self.errors.len();
            if n > 6 {
                self.errors.drain(..n - 6);
            }
        }
        self.meters[0] = self.master.peak_l.take().max(self.meters[0] * 0.85);
        self.meters[1] = self.master.peak_r.take().max(self.meters[1] * 0.85);
        for e in &mut self.outputs {
            e.meter = e.params.peak.take().max(e.meter * 0.85);
        }

        let mut changed = false;
        let mut need_restart = false;

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("MultiAudio");
                ui.add_space(12.0);
                let label = if self.running { "⏹ Parar" } else { "▶ Iniciar" };
                if ui.add(egui::Button::new(RichText::new(label).size(16.0)).min_size(egui::vec2(110.0, 28.0))).clicked() {
                    self.running = !self.running;
                    need_restart = true;
                    changed = true;
                }
                if ui.button("⟳ Atualizar dispositivos").clicked() {
                    self.refresh_devices(None);
                    need_restart = true;
                }
            });
            ui.add_space(2.0);
            let color = if self.engine.is_some() { Color32::from_rgb(110, 200, 130) } else { Color32::GRAY };
            ui.label(RichText::new(&self.status).color(color).small());
            for e in &self.errors {
                ui.label(RichText::new(format!("⚠ {e}")).color(Color32::from_rgb(230, 120, 90)).small());
            }
            if !self.errors.is_empty() && ui.small_button("limpar avisos").clicked() {
                self.errors.clear();
            }
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                // ---------------- Fonte
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Fonte do áudio").strong());
                    let current = self
                        .source()
                        .map(|s| format!("{} {}", if s.loopback { "🔊" } else { "🎤" }, s.name))
                        .unwrap_or_else(|| "(nenhuma)".into());
                    let mut idx = self.source_idx;
                    egui::ComboBox::from_id_salt("source")
                        .width(ui.available_width().min(520.0))
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for (i, s) in self.sources.iter().enumerate() {
                                let label = if s.loopback {
                                    format!("🔊 {} (captura do que toca nela)", s.name)
                                } else {
                                    format!("🎤 {} (entrada)", s.name)
                                };
                                ui.selectable_value(&mut idx, Some(i), label);
                            }
                        });
                    if idx != self.source_idx {
                        self.source_idx = idx;
                        need_restart = true;
                        changed = true;
                    }
                    ui.horizontal(|ui| {
                        ui.label("Nível");
                        ui.vertical(|ui| {
                            meter(ui, self.meters[0], 260.0);
                            meter(ui, self.meters[1], 260.0);
                        });
                    });
                    ui.label(
                        RichText::new(
                            "Dica: instale um cabo virtual (ex.: VB-Audio Virtual Cable), deixe-o como saída padrão \
                             do Windows e escolha-o aqui. Assim todas as caixas tocam pelo MultiAudio, com o \
                             mesmo controle de atraso.",
                        )
                        .small()
                        .weak(),
                    );
                });

                ui.add_space(8.0);

                // ---------------- Geral
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    let c = &mut self.master_cfg;
                    ui.label(RichText::new("Geral").strong());
                    ui.horizontal(|ui| {
                        changed |= ui
                            .add(egui::Slider::new(&mut c.volume, 0.0..=1.5).text("Volume geral").custom_formatter(pct))
                            .changed();
                        changed |= ui.toggle_value(&mut c.muted, "🔇 Mudo").changed();
                    });
                    changed |= ui
                        .add(egui::Slider::new(&mut c.balance, -1.0..=1.0).text("Balanço").custom_formatter(bal))
                        .changed();
                    ui.add_space(4.0);
                    ui.label("Equalizador");
                    for (v, name) in
                        [(&mut c.bass_db, "Graves"), (&mut c.mid_db, "Médios"), (&mut c.treble_db, "Agudos")]
                    {
                        changed |= ui
                            .add(egui::Slider::new(v, -12.0..=12.0).step_by(0.5).suffix(" dB").text(name))
                            .changed();
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Zerar EQ").clicked() {
                            c.bass_db = 0.0;
                            c.mid_db = 0.0;
                            c.treble_db = 0.0;
                            changed = true;
                        }
                        changed |= ui.checkbox(&mut c.mono, "Mono").changed();
                        changed |= ui
                            .checkbox(&mut c.limiter, "Limitador (evita distorção)")
                            .changed();
                    });
                    ui.add_space(4.0);
                    changed |= ui
                        .add(egui::Slider::new(&mut c.base_buffer_ms, 10.0..=200.0).step_by(1.0).suffix(" ms").text("Buffer base"))
                        .on_hover_text("Folga mínima em todas as saídas. Aumente se ouvir estalos/cortes.")
                        .changed();
                    let mut tone = self.master.test_tone.load(Ordering::Relaxed);
                    if ui
                        .toggle_value(&mut tone, "🔔 Bipe de teste (1 por segundo)")
                        .on_hover_text("Toca um bipe em todas as saídas ao mesmo tempo para ajustar o atraso de ouvido.")
                        .changed()
                    {
                        self.master.test_tone.store(tone, Ordering::Relaxed);
                    }
                });

                ui.add_space(8.0);

                // ---------------- Saídas
                ui.label(RichText::new("Saídas").strong());
                ui.label(
                    RichText::new(
                        "Marque as saídas que devem tocar. Ajuste o atraso da mais rápida até ela soar junto com a \
                         mais lenta (Bluetooth costuma precisar que as outras recebam 100–300 ms).",
                    )
                    .small()
                    .weak(),
                );
                let skip = self.source_output_name();
                let running = self.engine.is_some();
                for e in &mut self.outputs {
                    let is_source = Some(&e.cfg.name) == skip.as_ref();
                    let connected = e.device.is_some();
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let r = ui.add_enabled(
                                connected && !is_source,
                                egui::Checkbox::new(&mut e.cfg.enabled, RichText::new(&e.cfg.name).strong()),
                            );
                            if r.changed() {
                                need_restart = true;
                                changed = true;
                            }
                            if is_source {
                                ui.label(RichText::new("(é a fonte)").weak());
                            } else if !connected {
                                ui.label(RichText::new("(desconectado)").weak());
                            }
                        });
                        if !e.cfg.enabled || !connected || is_source {
                            return;
                        }
                        ui.horizontal(|ui| {
                            changed |= ui
                                .add(egui::Slider::new(&mut e.cfg.volume, 0.0..=1.5).text("Volume").custom_formatter(pct))
                                .changed();
                            changed |= ui.toggle_value(&mut e.cfg.muted, "🔇").on_hover_text("Mudo").changed();
                        });
                        ui.horizontal(|ui| {
                            changed |= ui
                                .add(
                                    egui::Slider::new(&mut e.cfg.delay_ms, 0.0..=1000.0)
                                        .step_by(1.0)
                                        .suffix(" ms")
                                        .text("Atraso"),
                                )
                                .changed();
                            if ui.small_button("−1").clicked() {
                                e.cfg.delay_ms = (e.cfg.delay_ms - 1.0).max(0.0);
                                changed = true;
                            }
                            if ui.small_button("+1").clicked() {
                                e.cfg.delay_ms = (e.cfg.delay_ms + 1.0).min(1000.0);
                                changed = true;
                            }
                        });
                        changed |= ui
                            .add(egui::Slider::new(&mut e.cfg.balance, -1.0..=1.0).text("Balanço").custom_formatter(bal))
                            .changed();
                        if running {
                            ui.horizontal(|ui| {
                                meter(ui, e.meter, 200.0);
                                let under = e.params.underruns.load(Ordering::Relaxed);
                                let mut txt = format!("buffer atual: {:.0} ms", e.params.measured_ms.get());
                                if under > 0 {
                                    txt += &format!("  ·  cortes: {under}");
                                }
                                ui.label(RichText::new(txt).small().weak());
                            });
                        }
                    });
                }
            });
        });

        if changed {
            self.apply_params();
            self.dirty = true;
        }
        if need_restart {
            self.restart();
        }
        if self.dirty && self.last_save.elapsed() > Duration::from_secs(1) {
            self.save();
        }
    }
}
