//! The settings panel.
//!
//! Most people need four things: what to capture, how long the buffer is, how
//! good it looks, and which keys to press. Those are all that show by default.
//! Everything else is real and worth having, but putting it all on screen at
//! once makes the tool look like it needs studying before it can be used, so it
//! sits behind one checkbox.

use std::time::{Duration, Instant};

use eframe::egui;
use unravel_audio::AudioSource;
use unravel_core::config::{
    AudioTrackConfig, CaptureMode, ColorMatrixSetting, ColorRangeSetting, Config, Quality,
};
use unravel_nvenc::{Codec, Multipass, Preset, RateControl, Tuning};

use super::keybind;
use super::theme;

/// Values that come from the system rather than the config, cached because
/// gathering them means enumerating displays or walking the process table,
/// which is far too expensive to repeat on every repaint.
pub struct SettingsCache {
    monitors: Vec<(String, String)>,
    monitors_at: Instant,
    /// Whether each configured process is running, keyed by track index.
    process_running: Vec<bool>,
    processes_at: Instant,
}

impl Default for SettingsCache {
    fn default() -> Self {
        // Far enough in the past that the first frame refreshes both.
        let stale = Instant::now() - Duration::from_secs(3600);
        Self {
            monitors: Vec::new(),
            monitors_at: stale,
            process_running: Vec::new(),
            processes_at: stale,
        }
    }
}

impl SettingsCache {
    fn monitors(&mut self) -> &[(String, String)] {
        if self.monitors_at.elapsed() > Duration::from_secs(5) {
            self.monitors = unravel_capture::targets::monitors()
                .into_iter()
                .map(|m| {
                    let label = format!(
                        "{} ({}x{}){}",
                        m.device_name,
                        m.width,
                        m.height,
                        if m.is_primary { ", primary" } else { "" }
                    );
                    (m.device_name, label)
                })
                .collect();
            self.monitors_at = Instant::now();
        }
        &self.monitors
    }

    fn refresh_processes(&mut self, config: &Config) {
        if self.processes_at.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.process_running = config
            .audio
            .tracks
            .iter()
            .map(|track| match &track.source {
                AudioSource::Process { executable, .. } => {
                    unravel_audio::find_process(executable).is_some()
                }
                _ => false,
            })
            .collect();
        self.processes_at = Instant::now();
    }

    fn is_running(&self, index: usize) -> bool {
        self.process_running.get(index).copied().unwrap_or(false)
    }
}

/// Renders the panel. Returns whether anything changed.
pub fn show(
    ui: &mut egui::Ui,
    config: &mut Config,
    advanced: &mut bool,
    cache: &mut SettingsCache,
    capture: &mut keybind::Capture,
) -> bool {
    let mut changed = false;
    cache.refresh_processes(config);

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let width = ui.available_width().min(760.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(width);
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 16.0;
                changed |= theme::card(ui, |ui| capture_section(ui, config, *advanced, cache));
                changed |= theme::card(ui, |ui| buffer_section(ui, config, *advanced));
                changed |= theme::card(ui, |ui| quality_section(ui, config, *advanced));
                if *advanced {
                    changed |= theme::card(ui, |ui| colour_section(ui, config));
                }
                changed |= theme::card(ui, |ui| audio_section(ui, config, *advanced, cache));
                changed |= theme::card(ui, |ui| hotkey_section(ui, config, capture));
                ui.horizontal(|ui| {
                    theme::toggle(ui, advanced);
                    ui.label("Show advanced settings");
                });
            });
        });
    });

    changed
}

fn capture_section(
    ui: &mut egui::Ui,
    config: &mut Config,
    advanced: bool,
    cache: &mut SettingsCache,
) -> bool {
    let mut changed = false;

    theme::section(ui, "Capture");

    ui.horizontal(|ui| {
        ui.label("Mode");
        changed |= ui
            .selectable_value(&mut config.capture.mode, CaptureMode::Screen, "Whole screen")
            .changed();
        changed |= ui
            .selectable_value(&mut config.capture.mode, CaptureMode::Game, "Game")
            .changed();
    });

    if config.capture.mode == CaptureMode::Screen {
        let current = if config.capture.monitor.is_empty() {
            "Primary display".to_string()
        } else {
            cache
                .monitors()
                .iter()
                .find(|(name, _)| *name == config.capture.monitor)
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| config.capture.monitor.clone())
        };

        ui.horizontal(|ui| {
            ui.label("Display");
            egui::ComboBox::from_id_salt("display")
                .selected_text(current)
                .width(280.0)
                .show_ui(ui, |ui| {
                    changed |= ui
                        .selectable_value(
                            &mut config.capture.monitor,
                            String::new(),
                            "Primary display",
                        )
                        .changed();
                    // Cloned so the borrow of `cache` ends before the closure needs
                    // `config` mutably.
                    let monitors: Vec<(String, String)> = cache.monitors().to_vec();
                    for (name, label) in monitors {
                        changed |= ui
                            .selectable_value(&mut config.capture.monitor, name, label)
                            .changed();
                    }
                });
        });
    }

    if !advanced {
        return changed;
    }

    changed |= ui
        .checkbox(
            &mut config.capture.capture_cursor,
            "Include the mouse cursor",
        )
        .changed();
    changed |= ui
        .checkbox(&mut config.capture.show_border, "Show the capture border")
        .changed();
    theme::hint(
        ui,
        "Windows ignores hiding the border on builds that do not support it.",
    );

    changed
}

fn buffer_section(ui: &mut egui::Ui, config: &mut Config, advanced: bool) -> bool {
    let mut changed = false;

    theme::section(ui, "Clips");

    changed |= ui
        .add(
            egui::Slider::new(&mut config.buffer.clip_secs, 1.0..=180.0)
                .text("Seconds before you press")
                .step_by(1.0),
        )
        .changed();
    changed |= ui
        .add(
            egui::Slider::new(&mut config.buffer.after_secs, 0.0..=60.0)
                .text("Seconds after you press")
                .step_by(1.0),
        )
        .changed();

    if config.buffer.after_secs > 0.0 {
        theme::hint(
            ui,
            format!(
                "A clip covers the {:.0}s leading up to the hotkey and the {:.0}s following it, \
                 so the save waits {:.0}s before writing.",
                config.buffer.clip_secs, config.buffer.after_secs, config.buffer.after_secs
            ),
        );
    } else {
        theme::hint(
            ui,
            "Raise the second slider to also capture what happens after you press, which is \
             useful when the interesting part is the reaction.",
        );
    }

    if advanced {
        ui.add_space(4.0);
        changed |= ui
            .add(
                egui::Slider::new(&mut config.buffer.length_secs, 0.0..=600.0)
                    .text("Buffer kept in memory (0 = automatic)")
                    .step_by(5.0),
            )
            .changed();
        theme::hint(
            ui,
            format!(
                "How far back footage is held. Automatic keeps just enough for the clip length \
                 above, currently {:.0}s, there is no reason to hold more in memory than a clip \
                 can reach.",
                config.buffer.effective_length_secs()
            ),
        );

        changed |= ui
            .add(
                egui::Slider::new(&mut config.buffer.memory_limit_mb, 64..=8192)
                    .text("Memory ceiling (MB)")
                    .logarithmic(true),
            )
            .changed();
        theme::hint(
            ui,
            "Only reached at very high bitrates, and the buffer then keeps less than asked.",
        );

        // Crystal-clear video at the default ceiling can genuinely run out of
        // room, and doing so silently shortens clips.
        let estimated_mb = estimated_buffer_mb(config);
        if estimated_mb > config.buffer.memory_limit_mb as f64 {
            theme::warning(
                ui,
                format!(
                    "At this quality the buffer needs roughly {estimated_mb:.0} MB, above the \
                     ceiling, so clips will be shorter than asked. Raise the ceiling."
                ),
            );
        }
    }

    changed
}

/// A rough memory figure for the configured buffer, used only to warn before
/// clips come out short.
fn estimated_buffer_mb(config: &Config) -> f64 {
    let megabits_per_second = match config.video.rate_control {
        RateControl::ConstantQuality { qp } => {
            // Bitrate under a constant quantiser depends on the content, so
            // this is a deliberately rough curve fitted to 1080p60 gameplay,
            // scaled by pixel count and frame rate.
            let base = match qp {
                0..=13 => 90.0,
                14..=17 => 45.0,
                18..=22 => 22.0,
                23..=26 => 12.0,
                _ => 7.0,
            };
            let pixels = if config.video.height > 0 {
                (config.video.height as f64 / 1080.0).powi(2)
            } else {
                1.0
            };
            // Full chroma carries four times the colour samples, which lands
            // near double the bitrate in practice rather than the four times
            // the sample count suggests, since colour compresses well.
            let chroma = if config.video.full_chroma { 2.0 } else { 1.0 };
            base * pixels * (config.video.fps as f64 / 60.0) * chroma
        }
        RateControl::Vbr {
            average_bitrate, ..
        } => average_bitrate as f64 / 1_000_000.0,
        RateControl::Cbr { bitrate } => bitrate as f64 / 1_000_000.0,
    };

    megabits_per_second * config.buffer.effective_length_secs() / 8.0
}

fn quality_section(ui: &mut egui::Ui, config: &mut Config, advanced: bool) -> bool {
    let mut changed = false;

    theme::section(ui, "Quality");

    let current = config.quality();
    ui.horizontal(|ui| {
        ui.label("Preset");
        egui::ComboBox::from_id_salt("quality")
            .selected_text(current.map(Quality::label).unwrap_or("Custom"))
            .width(200.0)
            .show_ui(ui, |ui| {
                for choice in Quality::ALL {
                    if ui
                        .selectable_label(current == Some(choice), choice.label())
                        .clicked()
                    {
                        config.apply_quality(choice);
                        changed = true;
                    }
                }
            });
    });

    match current {
        Some(quality) => theme::hint(ui, quality.description()),
        None => theme::hint(
            ui,
            "Using custom encoder settings. Turn on advanced settings below to see them.",
        ),
    }

    changed |= ui
        .add(egui::Slider::new(&mut config.video.fps, 24..=240).text("Frames per second"))
        .changed();

    if !advanced {
        return changed;
    }

    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.label("Codec");
        egui::ComboBox::from_id_salt("codec")
            .selected_text(match config.video.codec {
                Codec::H264 => "H.264",
                Codec::Hevc => "HEVC",
            })
            .width(160.0)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(&mut config.video.codec, Codec::H264, "H.264")
                    .changed();
                changed |= ui
                    .selectable_value(&mut config.video.codec, Codec::Hevc, "HEVC")
                    .changed();
            });
    });
    theme::hint(
        ui,
        "HEVC is smaller at the same quality, but some editors and upload targets reject it.",
    );

    ui.horizontal(|ui| {
        ui.label("Output height");
        changed |= ui
            .add(
                egui::DragValue::new(&mut config.video.height)
                    .range(0..=4320)
                    .speed(10),
            )
            .changed();
        ui.label("0 keeps the source resolution");
    });

    ui.horizontal(|ui| {
        ui.label("Preset");
        egui::ComboBox::from_id_salt("preset")
            .selected_text(format!("{:?}", config.video.preset))
            .width(120.0)
            .show_ui(ui, |ui| {
                for preset in [
                    Preset::P1,
                    Preset::P2,
                    Preset::P3,
                    Preset::P4,
                    Preset::P5,
                    Preset::P6,
                    Preset::P7,
                ] {
                    changed |= ui
                        .selectable_value(&mut config.video.preset, preset, format!("{preset:?}"))
                        .changed();
                }
            });

        ui.label("Tuning");
        egui::ComboBox::from_id_salt("tuning")
            .selected_text(match config.video.tuning {
                Tuning::HighQuality => "High quality",
                Tuning::LowLatency => "Low latency",
                Tuning::UltraLowLatency => "Ultra low latency",
                Tuning::Lossless => "Lossless",
            })
            .width(180.0)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(
                        &mut config.video.tuning,
                        Tuning::HighQuality,
                        "High quality",
                    )
                    .changed();
                changed |= ui
                    .selectable_value(&mut config.video.tuning, Tuning::LowLatency, "Low latency")
                    .changed();
                changed |= ui
                    .selectable_value(
                        &mut config.video.tuning,
                        Tuning::UltraLowLatency,
                        "Ultra low latency",
                    )
                    .changed();
                changed |= ui
                    .selectable_value(&mut config.video.tuning, Tuning::Lossless, "Lossless")
                    .changed();
            });
    });
    theme::hint(
        ui,
        "P1 is fastest, P7 is best; the encoder is rarely the bottleneck. Low latency suits a \
         replay buffer, because the encoder never queues frames.",
    );

    changed |= rate_control(ui, config);

    ui.horizontal(|ui| {
        ui.label("Multipass");
        egui::ComboBox::from_id_salt("multipass")
            .selected_text(match config.video.multipass {
                Multipass::Disabled => "Off",
                Multipass::QuarterResolution => "Quarter resolution",
                Multipass::FullResolution => "Full resolution",
            })
            .width(200.0)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(&mut config.video.multipass, Multipass::Disabled, "Off")
                    .changed();
                changed |= ui
                    .selectable_value(
                        &mut config.video.multipass,
                        Multipass::QuarterResolution,
                        "Quarter resolution",
                    )
                    .changed();
                changed |= ui
                    .selectable_value(
                        &mut config.video.multipass,
                        Multipass::FullResolution,
                        "Full resolution",
                    )
                    .changed();
            });
    });

    changed |= ui
        .add(
            egui::Slider::new(&mut config.video.keyframe_interval_secs, 0.25..=10.0)
                .text("Keyframe interval (seconds)"),
        )
        .changed();
    theme::hint(
        ui,
        "How precisely a clip or a trim can start. Shorter is tighter, at a small cost in bitrate.",
    );

    changed |= ui
        .add(egui::Slider::new(&mut config.video.b_frames, 0..=4).text("B-frames"))
        .changed();
    theme::hint(
        ui,
        "Better compression, but reordering adds latency and complicates cutting. Zero suits a \
         replay buffer.",
    );

    changed |= ui
        .add(egui::Slider::new(&mut config.video.lookahead, 0..=32).text("Lookahead frames"))
        .changed();

    changed |= ui
        .checkbox(
            &mut config.video.adaptive_quantization,
            "Adaptive quantisation",
        )
        .changed();
    changed |= ui
        .add(
            egui::Slider::new(&mut config.video.aq_strength, 0..=15)
                .text("Strength (0 lets the encoder choose)"),
        )
        .changed();

    changed
}

fn rate_control(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.label("Rate control");
        let label = match config.video.rate_control {
            RateControl::ConstantQuality { .. } => "Constant quality",
            RateControl::Vbr { .. } => "Variable bitrate",
            RateControl::Cbr { .. } => "Constant bitrate",
        };
        egui::ComboBox::from_id_salt("ratecontrol")
            .selected_text(label)
            .width(200.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        matches!(
                            config.video.rate_control,
                            RateControl::ConstantQuality { .. }
                        ),
                        "Constant quality",
                    )
                    .clicked()
                {
                    config.video.rate_control = RateControl::ConstantQuality { qp: 21 };
                    changed = true;
                }
                if ui
                    .selectable_label(
                        matches!(config.video.rate_control, RateControl::Vbr { .. }),
                        "Variable bitrate",
                    )
                    .clicked()
                {
                    config.video.rate_control = RateControl::Vbr {
                        average_bitrate: 20_000_000,
                        max_bitrate: 40_000_000,
                    };
                    changed = true;
                }
                if ui
                    .selectable_label(
                        matches!(config.video.rate_control, RateControl::Cbr { .. }),
                        "Constant bitrate",
                    )
                    .clicked()
                {
                    config.video.rate_control = RateControl::Cbr {
                        bitrate: 20_000_000,
                    };
                    changed = true;
                }
            });
    });

    match &mut config.video.rate_control {
        RateControl::ConstantQuality { qp } => {
            changed |= ui
                .add(egui::Slider::new(qp, 1..=51).text("Quantiser (lower is better)"))
                .changed();
            theme::hint(
                ui,
                "Quality stays constant and file size follows the scene.",
            );
        }
        RateControl::Vbr {
            average_bitrate,
            max_bitrate,
        } => {
            changed |= ui
                .add(
                    egui::Slider::new(average_bitrate, 1_000_000..=200_000_000)
                        .text("Average bitrate")
                        .logarithmic(true),
                )
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(max_bitrate, 1_000_000..=300_000_000)
                        .text("Maximum bitrate")
                        .logarithmic(true),
                )
                .changed();
        }
        RateControl::Cbr { bitrate } => {
            changed |= ui
                .add(
                    egui::Slider::new(bitrate, 1_000_000..=200_000_000)
                        .text("Bitrate")
                        .logarithmic(true),
                )
                .changed();
            theme::hint(
                ui,
                "Wastes bits on simple scenes; useful when the pipe width is fixed.",
            );
        }
    }

    changed
}

fn colour_section(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    theme::section(ui, "Colour");

    ui.horizontal(|ui| {
        ui.label("Matrix");
        egui::ComboBox::from_id_salt("matrix")
            .selected_text(match config.video.color_matrix {
                ColorMatrixSetting::Bt709 => "BT.709",
                ColorMatrixSetting::Bt601 => "BT.601",
            })
            .width(140.0)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(
                        &mut config.video.color_matrix,
                        ColorMatrixSetting::Bt709,
                        "BT.709",
                    )
                    .changed();
                changed |= ui
                    .selectable_value(
                        &mut config.video.color_matrix,
                        ColorMatrixSetting::Bt601,
                        "BT.601",
                    )
                    .changed();
            });

        ui.label("Range");
        egui::ComboBox::from_id_salt("range")
            .selected_text(match config.video.color_range {
                ColorRangeSetting::Limited => "Limited (16-235)",
                ColorRangeSetting::Full => "Full (0-255)",
            })
            .width(180.0)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(
                        &mut config.video.color_range,
                        ColorRangeSetting::Limited,
                        "Limited (16-235)",
                    )
                    .changed();
                changed |= ui
                    .selectable_value(
                        &mut config.video.color_range,
                        ColorRangeSetting::Full,
                        "Full (0-255)",
                    )
                    .changed();
            });
    });

    theme::hint(
        ui,
        "BT.709 limited is what virtually every player expects. The conversion happens here and \
         is written into the file, so colours match what was on screen.",
    );

    ui.add_space(6.0);
    changed |= ui
        .checkbox(
            &mut config.video.full_chroma,
            "Full colour resolution (4:4:4)",
        )
        .changed();
    theme::hint(
        ui,
        "Normally colour is stored at a quarter resolution, which is what makes text and hard \
         colour edges look soft however high the quality is set. This keeps all of it, at a much \
         higher bitrate.",
    );
    if config.video.full_chroma {
        theme::warning(
            ui,
            "Windows cannot decode 4:4:4 video. Clips recorded this way will not play, scrub or \
             trim inside this application, and most editors will reject them. VLC and mpv play \
             them. Leave this off unless you specifically need it.",
        );
    }

    changed
}

fn audio_section(
    ui: &mut egui::Ui,
    config: &mut Config,
    advanced: bool,
    cache: &SettingsCache,
) -> bool {
    let mut changed = false;

    theme::section(ui, "Audio");

    changed |= ui
        .checkbox(&mut config.audio.enabled, "Capture audio")
        .changed();
    theme::hint(
        ui,
        "Each source becomes its own track, so they can be muted and balanced separately in an \
         editor instead of being mixed together now.",
    );

    if !config.audio.enabled {
        return changed;
    }

    let mut remove = None;
    for (index, track) in config.audio.tracks.iter_mut().enumerate() {
        ui.group(|ui| {
            ui.horizontal(|ui| {
                changed |= ui
                    .add(
                        egui::TextEdit::singleline(&mut track.name)
                            .desired_width(120.0)
                            .hint_text("track name"),
                    )
                    .changed();

                changed |= source_picker(ui, index, &mut track.source, cache);

                if ui.button("Remove").clicked() {
                    remove = Some(index);
                }
            });

            if advanced {
                ui.horizontal(|ui| {
                    ui.label("Bitrate");
                    egui::ComboBox::from_id_salt(format!("bitrate{index}"))
                        .selected_text(format!("{} kb/s", track.bitrate / 1000))
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for rate in [96_000u32, 128_000, 160_000, 192_000] {
                                changed |= ui
                                    .selectable_value(
                                        &mut track.bitrate,
                                        rate,
                                        format!("{} kb/s", rate / 1000),
                                    )
                                    .changed();
                            }
                        });
                });
            }
        });
    }

    if let Some(index) = remove {
        config.audio.tracks.remove(index);
        changed = true;
    }

    if ui.button("Add a track").clicked() {
        config.audio.tracks.push(AudioTrackConfig {
            name: "New track".into(),
            bitrate: 128_000,
            source: AudioSource::SystemLoopback,
        });
        changed = true;
    }

    changed
}

fn source_picker(
    ui: &mut egui::Ui,
    index: usize,
    source: &mut AudioSource,
    cache: &SettingsCache,
) -> bool {
    let mut changed = false;

    let label = match source {
        AudioSource::SystemLoopback => "Everything playing".to_string(),
        AudioSource::Microphone => "Microphone".to_string(),
        AudioSource::Process {
            executable,
            exclude,
        } => {
            if *exclude {
                format!("Everything except {executable}")
            } else {
                format!("Only {executable}")
            }
        }
    };

    egui::ComboBox::from_id_salt(format!("source{index}"))
        .selected_text(label)
        .width(230.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(
                    matches!(source, AudioSource::SystemLoopback),
                    "Everything playing",
                )
                .clicked()
            {
                *source = AudioSource::SystemLoopback;
                changed = true;
            }
            if ui
                .selectable_label(matches!(source, AudioSource::Microphone), "Microphone")
                .clicked()
            {
                *source = AudioSource::Microphone;
                changed = true;
            }
            if ui
                .selectable_label(
                    matches!(source, AudioSource::Process { exclude: false, .. }),
                    "Only one application",
                )
                .clicked()
            {
                *source = AudioSource::Process {
                    executable: "game.exe".into(),
                    exclude: false,
                };
                changed = true;
            }
            if ui
                .selectable_label(
                    matches!(source, AudioSource::Process { exclude: true, .. }),
                    "Everything except one application",
                )
                .clicked()
            {
                *source = AudioSource::Process {
                    executable: "Discord.exe".into(),
                    exclude: true,
                };
                changed = true;
            }
        });

    if let AudioSource::Process { executable, .. } = source {
        changed |= ui
            .add(
                egui::TextEdit::singleline(executable)
                    .desired_width(140.0)
                    .hint_text("game.exe"),
            )
            .changed();

        // Saying whether the process is running turns a silent failure into
        // something obvious.
        if cache.is_running(index) {
            ui.colored_label(theme::INDIGO_400, "running");
        } else {
            ui.colored_label(theme::TEXT_DIM, "not running");
        }
    }

    changed
}

fn hotkey_section(ui: &mut egui::Ui, config: &mut Config, capture: &mut keybind::Capture) -> bool {
    let mut changed = false;

    theme::section(ui, "Hotkeys");

    changed |= keybind::row(ui, 0, "Save a clip", &mut config.hotkeys.save_clip, capture);
    changed |= keybind::row(
        ui,
        1,
        "Start/stop recording",
        &mut config.hotkeys.toggle_recording,
        capture,
    );
    changed |= keybind::row(
        ui,
        2,
        "Open this window",
        &mut config.hotkeys.open_window,
        capture,
    );

    theme::hint(
        ui,
        "Click a hotkey, then press the combination you want. Escape cancels. If another \
         application already owns a combination, that hotkey is skipped and reported in the log.",
    );

    changed
}
