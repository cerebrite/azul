//! The settings panel.
//!
//! Every setting the config file holds is here, with the trade-off each one
//! makes stated next to it. That is the point of the tool: the defaults are
//! good, and changing them should not require guessing.

use eframe::egui;
use rewind_audio::AudioSource;
use rewind_core::config::{
    AudioTrackConfig, ColorMatrixSetting, ColorRangeSetting, Config,
};
use rewind_nvenc::{Codec, Multipass, Preset, RateControl, Tuning};

/// Renders the panel. Returns whether anything changed.
pub fn show(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.add_space(8.0);

        changed |= capture_section(ui, config);
        ui.add_space(12.0);
        changed |= buffer_section(ui, config);
        ui.add_space(12.0);
        changed |= encoder_section(ui, config);
        ui.add_space(12.0);
        changed |= colour_section(ui, config);
        ui.add_space(12.0);
        changed |= audio_section(ui, config);
        ui.add_space(12.0);
        changed |= hotkey_section(ui, config);
    });

    changed
}

fn capture_section(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    ui.heading("Capture");
    ui.add_space(4.0);

    let monitors = rewind_capture::targets::monitors();
    let current = if config.capture.monitor.is_empty() {
        "Primary display".to_string()
    } else {
        config.capture.monitor.clone()
    };

    egui::ComboBox::from_label("Display")
        .selected_text(current)
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(&mut config.capture.monitor, String::new(), "Primary display")
                .changed();
            for monitor in &monitors {
                let label = format!(
                    "{} ({}×{})",
                    monitor.device_name, monitor.width, monitor.height
                );
                changed |= ui
                    .selectable_value(
                        &mut config.capture.monitor,
                        monitor.device_name.clone(),
                        label,
                    )
                    .changed();
            }
        });

    ui.horizontal(|ui| {
        ui.label("Window title");
        changed |= ui
            .add(
                egui::TextEdit::singleline(&mut config.capture.window_title)
                    .desired_width(280.0)
                    .hint_text("leave empty to capture the display"),
            )
            .changed();
    });
    ui.small("Capturing a window follows it as it moves, but the capture ends when the window closes.");

    changed |= ui
        .checkbox(&mut config.capture.capture_cursor, "Include the mouse cursor")
        .changed();
    changed |= ui
        .checkbox(
            &mut config.capture.show_border,
            "Show the capture border",
        )
        .changed();
    ui.small("Windows ignores hiding the border on builds that do not support it.");

    changed
}

fn buffer_section(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    ui.heading("Replay buffer");
    ui.add_space(4.0);

    changed |= ui
        .add(
            egui::Slider::new(&mut config.buffer.length_secs, 5.0..=600.0)
                .text("Seconds held")
                .step_by(5.0),
        )
        .changed();
    changed |= ui
        .add(
            egui::Slider::new(&mut config.buffer.clip_secs, 5.0..=600.0)
                .text("Seconds saved by the hotkey")
                .step_by(5.0),
        )
        .changed();

    // Saving more than is held is not an error, but it silently yields less
    // than asked, so say so rather than letting it surprise anyone.
    if config.buffer.clip_secs > config.buffer.length_secs {
        ui.colored_label(
            egui::Color32::from_rgb(200, 170, 90),
            "Clips are longer than the buffer holds, so saved clips will be shorter than this.",
        );
    }

    changed |= ui
        .add(
            egui::Slider::new(&mut config.buffer.memory_limit_mb, 64..=8192)
                .text("Memory ceiling (MB)")
                .logarithmic(true),
        )
        .changed();
    ui.small("Reached before the length target only at very high bitrates; the buffer then holds less than asked.");

    changed
}

fn encoder_section(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    ui.heading("Encoder");
    ui.add_space(4.0);

    egui::ComboBox::from_label("Codec")
        .selected_text(match config.video.codec {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
        })
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(&mut config.video.codec, Codec::H264, "H.264")
                .changed();
            changed |= ui
                .selectable_value(&mut config.video.codec, Codec::Hevc, "HEVC")
                .changed();
        });
    ui.small("HEVC is smaller at the same quality, but some editors and upload targets reject it.");

    changed |= ui
        .add(egui::Slider::new(&mut config.video.fps, 24..=240).text("Frames per second"))
        .changed();

    ui.horizontal(|ui| {
        ui.label("Output height");
        changed |= ui
            .add(
                egui::DragValue::new(&mut config.video.height)
                    .range(0..=4320)
                    .speed(10),
            )
            .changed();
        ui.label("(0 keeps the source resolution)");
    });

    egui::ComboBox::from_label("Preset")
        .selected_text(format!("{:?}", config.video.preset))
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
    ui.small("P1 is fastest, P7 is best. The encoder is rarely the bottleneck, so P5 and above cost little.");

    egui::ComboBox::from_label("Tuning")
        .selected_text(match config.video.tuning {
            Tuning::HighQuality => "High quality",
            Tuning::LowLatency => "Low latency",
            Tuning::UltraLowLatency => "Ultra low latency",
            Tuning::Lossless => "Lossless",
        })
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(&mut config.video.tuning, Tuning::HighQuality, "High quality")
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
    ui.small("Low latency suits a replay buffer: the encoder does not queue frames, so the buffer can be cut at any moment.");

    changed |= rate_control(ui, config);

    egui::ComboBox::from_label("Multipass")
        .selected_text(match config.video.multipass {
            Multipass::Disabled => "Off",
            Multipass::QuarterResolution => "Quarter resolution",
            Multipass::FullResolution => "Full resolution",
        })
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

    changed |= ui
        .add(
            egui::Slider::new(&mut config.video.keyframe_interval_secs, 0.25..=10.0)
                .text("Keyframe interval (seconds)"),
        )
        .changed();
    ui.small("This is how precisely a clip or trim can start. Shorter is tighter, at a small cost in bitrate.");

    changed |= ui
        .add(egui::Slider::new(&mut config.video.b_frames, 0..=4).text("B-frames"))
        .changed();
    ui.small("Better compression, but reordering adds latency and complicates cutting. Zero suits a replay buffer.");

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
                .text("AQ strength (0 lets the encoder choose)"),
        )
        .changed();

    changed
}

fn rate_control(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    let label = match config.video.rate_control {
        RateControl::ConstantQuality { .. } => "Constant quality",
        RateControl::Vbr { .. } => "Variable bitrate",
        RateControl::Cbr { .. } => "Constant bitrate",
    };

    egui::ComboBox::from_label("Rate control")
        .selected_text(label)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(
                    matches!(config.video.rate_control, RateControl::ConstantQuality { .. }),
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

    match &mut config.video.rate_control {
        RateControl::ConstantQuality { qp } => {
            changed |= ui
                .add(egui::Slider::new(qp, 1..=51).text("Quantiser (lower is better)"))
                .changed();
            ui.small("Quality stays constant and file size follows the scene, so a static menu does not cost the same as a firefight.");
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
            ui.small("Wastes bits on simple scenes; mainly useful when the pipe width is fixed.");
        }
    }

    changed
}

fn colour_section(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    ui.heading("Colour");
    ui.add_space(4.0);

    egui::ComboBox::from_label("Matrix")
        .selected_text(match config.video.color_matrix {
            ColorMatrixSetting::Bt709 => "BT.709",
            ColorMatrixSetting::Bt601 => "BT.601",
        })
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

    egui::ComboBox::from_label("Range")
        .selected_text(match config.video.color_range {
            ColorRangeSetting::Limited => "Limited (16-235)",
            ColorRangeSetting::Full => "Full (0-255)",
        })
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

    ui.small("BT.709 limited is what virtually every player expects. The conversion is done here and written into the file, so colours match what was on screen.");

    changed
}

fn audio_section(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    ui.heading("Audio");
    ui.add_space(4.0);

    changed |= ui
        .checkbox(&mut config.audio.enabled, "Capture audio")
        .changed();
    ui.small("Each source below becomes its own track, so they can be muted and balanced separately in an editor.");

    ui.add_space(6.0);

    let mut remove = None;
    for (index, track) in config.audio.tracks.iter_mut().enumerate() {
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label("Name");
                changed |= ui
                    .add(egui::TextEdit::singleline(&mut track.name).desired_width(140.0))
                    .changed();
                if ui.small_button("remove").clicked() {
                    remove = Some(index);
                }
            });

            changed |= source_picker(ui, index, &mut track.source);

            ui.horizontal(|ui| {
                ui.label("Bitrate");
                egui::ComboBox::from_id_salt(format!("bitrate{index}"))
                    .selected_text(format!("{} kb/s", track.bitrate / 1000))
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
        });
        ui.add_space(4.0);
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

fn source_picker(ui: &mut egui::Ui, index: usize, source: &mut AudioSource) -> bool {
    let mut changed = false;

    let label = match source {
        AudioSource::SystemLoopback => "Everything playing".to_string(),
        AudioSource::Microphone => "Microphone".to_string(),
        AudioSource::Process { executable, exclude } => {
            if *exclude {
                format!("Everything except {executable}")
            } else {
                format!("Only {executable}")
            }
        }
    };

    egui::ComboBox::from_id_salt(format!("source{index}"))
        .selected_text(label)
        .width(240.0)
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
        ui.horizontal(|ui| {
            ui.label("Executable");
            changed |= ui
                .add(
                    egui::TextEdit::singleline(executable)
                        .desired_width(200.0)
                        .hint_text("game.exe"),
                )
                .changed();

            // Saying whether the process is running now turns a silent failure
            // into something obvious.
            if rewind_audio::find_process(executable).is_some() {
                ui.colored_label(egui::Color32::from_rgb(120, 190, 120), "running");
            } else {
                ui.colored_label(
                    ui.visuals().weak_text_color(),
                    "not running — the track starts when it is",
                );
            }
        });
    }

    changed
}

fn hotkey_section(ui: &mut egui::Ui, config: &mut Config) -> bool {
    let mut changed = false;

    ui.heading("Hotkeys");
    ui.add_space(4.0);

    changed |= binding_row(ui, "Save a clip", &mut config.hotkeys.save_clip);
    changed |= binding_row(ui, "Start/stop recording", &mut config.hotkeys.toggle_recording);

    ui.small("Keys are named like F9, A, 5 or Insert. Another application may already own a combination, in which case that hotkey is skipped and reported in the log.");

    changed
}

fn binding_row(
    ui: &mut egui::Ui,
    label: &str,
    binding: &mut rewind_core::config::HotkeyBinding,
) -> bool {
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.label(label);
        changed |= ui.checkbox(&mut binding.ctrl, "Ctrl").changed();
        changed |= ui.checkbox(&mut binding.alt, "Alt").changed();
        changed |= ui.checkbox(&mut binding.shift, "Shift").changed();
        changed |= ui.checkbox(&mut binding.win, "Win").changed();
        changed |= ui
            .add(egui::TextEdit::singleline(&mut binding.key).desired_width(60.0))
            .changed();

        // An unrecognised key name would otherwise only surface at startup.
        if rewind_core::hotkey::key_from_name(&binding.key).is_none() {
            ui.colored_label(
                egui::Color32::from_rgb(220, 100, 100),
                "unrecognised key",
            );
        }
    });

    changed
}
