// ============================================================================
// audio.rs — GStreamer 32-Bit Float (`F32LE`) 10-Band DSP, Spatial & Dynamics
// Audiophile V11 Engine:
//   • Native-Rate F32LE DSP + Hi-Res Resampling (Sinc Q10 AFTER DSP, BEFORE TPDF)
//   • Neighbor-Overlap Weighted EQ Auto-Headroom + Post-Compressor Punch Makeup
//   • Peak-Safe Normalized Mid/Side Stereo Matrix (0 dBFS ceiling guaranteed)
//   • Gapless Playback (`playbin3` audio-only wrapping modular `studio_dsp_bin`)
//   • Dynamic Transparent Peak Limiter (bypassed <= 100% w/ Auto-Headroom)
//   • 1024-Bin / -75 dB Studio-Grade RTA Spectrum Analyzer
// ============================================================================

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context, Result};
use gstreamer as gst;
use gstreamer::prelude::*;

/// Official center frequencies (in Hz) of GStreamer's `equalizer-10bands` plugin.
pub const EQ_FREQUENCIES: [u32; 10] = [29, 59, 119, 237, 474, 947, 1889, 3770, 7523, 15011];

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Preset {
    Flat,
    WarmVintage,
    ModernClean,
    BassBoosted,
    VocalEnhance,
    ClubMaster,
}

pub const ALL_PRESETS: [Preset; 6] = [
    Preset::Flat,
    Preset::WarmVintage,
    Preset::ModernClean,
    Preset::BassBoosted,
    Preset::VocalEnhance,
    Preset::ClubMaster,
];

impl std::fmt::Display for Preset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Preset::Flat => write!(f, "Flat (Normal)"),
            Preset::WarmVintage => write!(f, "Warm Vintage"),
            Preset::ModernClean => write!(f, "Modern Clean"),
            Preset::BassBoosted => write!(f, "Bass Boosted"),
            Preset::VocalEnhance => write!(f, "Vocal Enhancer"),
            Preset::ClubMaster => write!(f, "Club Master"),
        }
    }
}

impl Preset {
    /// Returns the exact 10-band EQ curve (in dB) for each studio preset.
    pub fn gains(&self) -> [f64; 10] {
        match self {
            Preset::Flat => [0.0; 10],
            Preset::WarmVintage => [2.0, 2.5, 1.5, 0.5, 0.0, 0.0, 0.0, -0.5, -1.0, -1.5],
            Preset::ModernClean => [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.5, 1.0],
            Preset::BassBoosted => [6.8, 5.2, 2.8, 1.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
            Preset::VocalEnhance => [0.0, 0.0, 0.0, -1.0, 1.0, 2.5, 2.0, 1.5, 0.0, 0.0],
            Preset::ClubMaster => [7.65, 5.85, 3.15, 2.0, 1.0, 0.0, 0.0, 2.0, 2.5, 0.0],
        }
    }
}

/// Metadata automatically extracted from the currently playing audio stream.
#[derive(Debug, Clone, Default)]
pub struct TrackMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// Technical Hi-Fi stream diagnostics detected live from `decodebin` caps and tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamInfo {
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub bitrate_kbps: Option<u32>,
}

impl StreamInfo {
    /// Formats a compact studio badge such as `"FLAC 96kHz"` or `"MP3 320k • 44.1kHz"`.
    pub fn format_badge(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(ref c) = self.codec {
            if !c.is_empty() {
                if let Some(kbps) = self.bitrate_kbps {
                    if kbps > 0 && c != "FLAC" && c != "WAV" && c != "ALAC" && c != "PCM" {
                        parts.push(format!("{c} {kbps}k"));
                    } else {
                        parts.push(c.clone());
                    }
                } else {
                    parts.push(c.clone());
                }
            }
        }
        if let Some(sr) = self.sample_rate {
            if sr > 0 {
                if sr % 1000 == 0 {
                    parts.push(format!("{}kHz", sr / 1000));
                } else {
                    parts.push(format!("{:.1}kHz", sr as f64 / 1000.0));
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }
}

/// Condenses verbose GStreamer `audio-codec` descriptions into crisp studio labels.
fn normalize_codec_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("flac") {
        "FLAC".to_string()
    } else if lower.contains("mp3") || lower.contains("layer 3") {
        "MP3".to_string()
    } else if lower.contains("opus") {
        "Opus".to_string()
    } else if lower.contains("vorbis") {
        "Vorbis".to_string()
    } else if lower.contains("alac") || lower.contains("apple lossless") {
        "ALAC".to_string()
    } else if lower.contains("aac") || lower.contains("mpeg-4 audio") {
        "AAC".to_string()
    } else if lower.contains("wav") || lower.contains("pcm") {
        "PCM".to_string()
    } else if lower.contains("wma") || lower.contains("windows media") {
        "WMA".to_string()
    } else {
        raw.split_whitespace().next().unwrap_or(raw).to_string()
    }
}

/// Real-time events emitted by the DSP engine to the GUI loop.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// Normalized FFT magnitude bins in `0.0..=1.0`.
    Spectrum(Vec<f32>),
    /// Playbin3 seamlessly advanced to the queued track index without a gap.
    GaplessAdvanced(usize),
    /// Current track reached end-of-stream so the player can advance.
    EndOfStream,
    /// Decoded ID3 / Vorbis / FLAC tags from the active stream.
    MetadataUpdated(TrackMetadata),
    /// Decoding or playback error details.
    Error(String),
}

fn path_to_uri(path_or_uri: &str) -> Result<String> {
    if path_or_uri.contains("://") {
        return Ok(path_or_uri.to_string());
    }
    let abs = if Path::new(path_or_uri).is_absolute() {
        Path::new(path_or_uri).to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| Path::new("/").to_path_buf())
            .join(path_or_uri)
    };
    gst::glib::filename_to_uri(&abs, None)
        .map(|u| u.to_string())
        .map_err(|e| anyhow!("Invalid audio path '{}': {e}", abs.display()))
}

/// Builds a peak-safe 32-bit float Mid/Side widening matrix for `audiomixmatrix`.
///
/// All coefficients remain strictly within `[-1.0, 1.0]` and `|a| + |b| == 1.0`
/// so even worst-case anti-phase signals (`L = -R`) never exceed 0 dBFS:
/// - `amount = 0.0`: exact bit-perfect identity `<<1.0, 0.0>, <0.0, 1.0>>`
/// - `amount = 1.0`: `side_ratio = 1.45` (`mid_gain = 0.690`, `side_gain = 1.0`)
fn build_stereo_matrix(amount: f32) -> gst::Array {
    let clamped = amount.clamp(0.0, 1.0) as f64;
    let side_ratio = 1.0 + 0.45 * clamped;
    let mid_gain = 1.0 / side_ratio;
    let side_gain = 1.0_f64;
    let a = 0.5 * (mid_gain + side_gain);
    let b = 0.5 * (mid_gain - side_gain);
    let row0 = gst::Array::new([a, b]);
    let row1 = gst::Array::new([b, a]);
    gst::Array::new([row0, row1])
}

pub struct AudioEngine {
    pipeline: gst::Element,
    pre_gain: gst::Element,
    eq: gst::Element,
    compressor: Option<gst::Element>,
    punch_makeup: gst::Element,
    stereo_widener: Option<gst::Element>,
    room_reverb: Option<gst::Element>,
    balance: gst::Element,
    volume: gst::Element,
    limiter: Option<gst::Element>,
    eq_bands: [f64; 10],
    auto_headroom: bool,
    punch_enabled: bool,
    stereo_width: f32,
    room_reverb_amount: f32,
    has_limiter: bool,
    spectrum_threshold_db: f32,
    current_metadata: Arc<Mutex<TrackMetadata>>,
    stream_info: Arc<Mutex<StreamInfo>>,
    stream_info_dirty: Arc<AtomicBool>,
    next_track: Arc<Mutex<Option<(usize, String)>>>,
    gapless_queue: Arc<Mutex<VecDeque<usize>>>,
    initial_stream_started: Arc<AtomicBool>,
}

impl AudioEngine {
    pub fn new() -> Result<Self> {
        gst::init().context("Failed to initialize GStreamer")?;

        // 1. Gapless `playbin3` configured for audio-only playback (no video/cover/soft-volume)
        let pipeline = gst::ElementFactory::make("playbin3")
            .name("audio_engine_playbin3")
            .build()
            .context("Missing 'playbin3' plugin (gst-plugins-base)")?;
        pipeline.set_property_from_str("flags", "audio");

        // 1b. Thread-decoupling audio queue (isolates disk I/O & decode from DSP/DAC)
        let audio_queue = gst::ElementFactory::make("queue")
            .name("audio_queue")
            .property("max-size-buffers", 0u32)
            .property("max-size-bytes", 0u32)
            .property("max-size-time", 1_000_000_000u64) // 1.0s low-RAM smooth buffer
            .build()
            .context("Missing 'queue' plugin")?;

        // 2. Pure 32-bit float (`F32LE`) DSP entry stage (NO rate restriction -> native 96/192kHz!)
        let convert = gst::ElementFactory::make("audioconvert")
            .name("convert")
            .build()
            .context("Missing 'audioconvert' plugin")?;

        // Optional pure-F32LE Mid/Side Stereo Stage (`audiomixmatrix`, bypass by default)
        let stereo_widener = gst::ElementFactory::make("audiomixmatrix")
            .name("stereo_widener")
            .property("in-channels", 2u32)
            .property("out-channels", 2u32)
            .property("channel-mask", u64::MAX)
            .build()
            .ok();
        if let Some(ref sw) = stereo_widener {
            if sw.has_property("mode") {
                sw.set_property_from_str("mode", "manual");
            }
            sw.set_property("matrix", build_stereo_matrix(0.0));
        }

        // Enforce 2-channel `F32LE` when `audiomixmatrix` is present so mono tracks
        // are cleanly upmixed before the 2x2 matrix without ever leaving 32-bit float.
        let mut caps_builder = gst::Caps::builder("audio/x-raw").field("format", "F32LE");
        if stereo_widener.is_some() {
            caps_builder = caps_builder.field("channels", 2i32);
        }
        let f32_caps = caps_builder.build();

        let dsp_caps = gst::ElementFactory::make("capsfilter")
            .name("dsp_f32_caps")
            .property("caps", &f32_caps)
            .build()
            .context("Missing 'capsfilter' plugin")?;

        // 3. Smart Pre-Gain (weighted EQ anti-clipping headroom)
        let pre_gain = gst::ElementFactory::make("volume")
            .name("pre_gain")
            .property("volume", 1.0f64)
            .build()
            .context("Missing 'volume' plugin")?;

        // 4. 10-Band Graphic Studio Equalizer (native F32LE at native stream sample rate)
        let eq = gst::ElementFactory::make("equalizer-10bands")
            .name("eq")
            .build()
            .context("Missing 'equalizer-10bands' plugin (gst-plugins-good)")?;

        // 5. Optional Soft-Knee Studio Punch Compressor + Post-Compressor Makeup (1.08 -> peak <= 0.971)
        let compressor = gst::ElementFactory::make("audiodynamic")
            .name("studio_punch")
            .property("threshold", 0.42f32)
            .property("ratio", 1.0f32)
            .build()
            .ok();
        if let Some(ref comp) = compressor {
            if comp.has_property("characteristics") {
                comp.set_property_from_str("characteristics", "soft-knee");
            }
            if comp.has_property("mode") {
                comp.set_property_from_str("mode", "compressor");
            }
        }
        let punch_makeup = gst::ElementFactory::make("volume")
            .name("punch_makeup")
            .property("volume", 1.0f64)
            .build()
            .context("Missing 'volume' plugin")?;

        // 6. Optional Acoustic Room Ambience Reverb (native F32LE; level=0.0 = exact dry bypass)
        let room_reverb = gst::ElementFactory::make("freeverb")
            .name("room_reverb")
            .property("level", 0.0f32)
            .property("room-size", 0.35f32)
            .property("damping", 0.55f32)
            .property("width", 1.0f32)
            .build()
            .ok();

        // 7. Stereo Panorama / Balance control
        let balance = gst::ElementFactory::make("audiopanorama")
            .name("balance")
            .property("panorama", 0.0f32)
            .build()
            .context("Missing 'audiopanorama' plugin")?;

        // 8. Studio-Grade High-Resolution RTA Spectrum Analyzer (1024 bins, -75 dB floor)
        let spectrum_threshold_db = -75.0f32;
        let spectrum = gst::ElementFactory::make("spectrum")
            .name("spectrum")
            .property("bands", 1024u32)
            .property("threshold", spectrum_threshold_db as i32)
            .property("interval", 33_333_333u64) // ~30 FPS updates
            .property("post-messages", true)
            .property("message-magnitude", true)
            .property("message-phase", false)
            .build()
            .context("Missing 'spectrum' plugin")?;

        // 9. Master Volume & Mute
        let volume = gst::ElementFactory::make("volume")
            .name("master_volume")
            .property("volume", 0.8f64)
            .property("mute", false)
            .build()
            .context("Missing 'volume' plugin")?;

        // 10. Smart Dynamic Peak Limiter (bypassed by default at <=100% w/ Auto-Headroom)
        let limiter = gst::ElementFactory::make("rglimiter")
            .name("limiter")
            .property("enabled", false)
            .build()
            .ok();
        let has_limiter = limiter.is_some();

        // 11. High-precision Sinc Q10 resampler AFTER DSP (so EQ/Punch/RTA run at native Hi-Res!)
        let resample = gst::ElementFactory::make("audioresample")
            .name("resample")
            .property("quality", 10i32)
            .build()
            .context("Missing 'audioresample' plugin")?;

        // 12. Output conversion with TPDF dithering + noise shaping, then hardware sink
        let convert_out = gst::ElementFactory::make("audioconvert")
            .name("convert_out")
            .build()
            .context("Missing 'audioconvert' plugin")?;
        if convert_out.has_property("dithering") {
            convert_out.set_property_from_str("dithering", "tpdf");
        }
        if convert_out.has_property("noise-shaping") {
            convert_out.set_property_from_str("noise-shaping", "medium");
        }

        let sink = gst::ElementFactory::make("autoaudiosink")
            .name("audio_sink")
            .build()
            .context("Missing 'autoaudiosink' plugin")?;

        // Build custom `studio_dsp_bin` as the `audio-sink` for `playbin3`
        let dsp_bin = gst::Bin::with_name("studio_dsp_bin");
        let mut chain: Vec<&gst::Element> = vec![&audio_queue, &convert, &dsp_caps, &pre_gain, &eq];
        if let Some(ref comp) = compressor {
            chain.push(comp);
            chain.push(&punch_makeup);
        }
        if let Some(ref sw) = stereo_widener {
            chain.push(sw);
        }
        if let Some(ref rev) = room_reverb {
            chain.push(rev);
        }
        chain.push(&balance);
        chain.push(&spectrum);
        chain.push(&volume);
        if let Some(ref lim) = limiter {
            chain.push(lim);
        }
        chain.push(&resample);
        chain.push(&convert_out);
        chain.push(&sink);

        dsp_bin.add_many(&chain)?;
        gst::Element::link_many(&chain)?;

        let queue_sink_pad = audio_queue
            .static_pad("sink")
            .context("Missing 'audio_queue' sink pad")?;
        let ghost_pad = gst::GhostPad::with_target(&queue_sink_pad)
            .context("Failed to create ghost sink pad for DSP bin")?;
        dsp_bin
            .add_pad(&ghost_pad)
            .context("Failed to add ghost pad to DSP bin")?;

        let stream_info: Arc<Mutex<StreamInfo>> = Arc::new(Mutex::new(StreamInfo::default()));
        let stream_info_dirty: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
        let current_metadata: Arc<Mutex<TrackMetadata>> =
            Arc::new(Mutex::new(TrackMetadata::default()));

        // Observe caps changes on `audio_queue.sink` (works across initial & gapless transitions)
        let stream_info_cb = Arc::clone(&stream_info);
        let stream_dirty_cb = Arc::clone(&stream_info_dirty);
        queue_sink_pad.connect_caps_notify(move |pad| {
            let Some(caps) = pad.current_caps() else {
                return;
            };
            let Some(structure) = caps.structure(0) else {
                return;
            };
            let rate = structure.get::<i32>("rate").ok().map(|r| r.max(0) as u32);
            let channels = structure.get::<i32>("channels").ok().map(|c| c.max(0) as u32);
            if let Ok(mut info) = stream_info_cb.lock() {
                if rate.is_some() {
                    info.sample_rate = rate;
                }
                if channels.is_some() {
                    info.channels = channels;
                }
                stream_dirty_cb.store(true, Ordering::Release);
            }
        });

        pipeline.set_property("audio-sink", &dsp_bin);

        // Gapless playback coordination (`about-to-finish` -> `playbin3` uri queue)
        let next_track: Arc<Mutex<Option<(usize, String)>>> = Arc::new(Mutex::new(None));
        let gapless_queue: Arc<Mutex<VecDeque<usize>>> = Arc::new(Mutex::new(VecDeque::new()));
        let initial_stream_started = Arc::new(AtomicBool::new(false));

        {
            let next_cb = Arc::clone(&next_track);
            let queue_cb = Arc::clone(&gapless_queue);
            pipeline.connect("about-to-finish", false, move |values| {
                let Ok(pb) = values[0].get::<gst::Element>() else {
                    return None;
                };
                if let Ok(mut guard) = next_cb.lock() {
                    if let Some((next_idx, next_uri)) = guard.take() {
                        pb.set_property("uri", &next_uri);
                        if let Ok(mut q) = queue_cb.lock() {
                            q.push_back(next_idx);
                        }
                    }
                }
                None
            });
        }

        let engine = Self {
            pipeline,
            pre_gain,
            eq,
            compressor,
            punch_makeup,
            stereo_widener,
            room_reverb,
            balance,
            volume,
            limiter,
            eq_bands: [0.0; 10],
            auto_headroom: true,
            punch_enabled: false,
            stereo_width: 0.0,
            room_reverb_amount: 0.0,
            has_limiter,
            spectrum_threshold_db,
            current_metadata,
            stream_info,
            stream_info_dirty,
            next_track,
            gapless_queue,
            initial_stream_started,
        };
        engine.update_limiter_state();
        Ok(engine)
    }

    // ================================================================
    // Equalizer, Smart Headroom & Dynamic Transparent Peak Limiter
    // ================================================================

    fn update_limiter_state(&self) {
        let Some(ref lim) = self.limiter else {
            return;
        };
        let vol = self.get_volume();
        let max_eq_boost = self.eq_bands.iter().copied().fold(0.0_f64, f64::max);
        let unprotected_boost = !self.auto_headroom && (max_eq_boost > 0.05 || self.punch_enabled);
        let should_limit = vol > 1.001 || unprotected_boost;
        lim.set_property("enabled", should_limit);
    }

    /// Returns `true` when `rglimiter` is actively protecting against >0 dBFS peaks.
    pub fn is_limiter_active(&self) -> bool {
        self.limiter
            .as_ref()
            .map(|lim| lim.property::<bool>("enabled"))
            .unwrap_or(false)
    }

    /// Enables or disables automatic pre-gain attenuation to prevent digital clipping.
    pub fn set_auto_headroom(&mut self, enabled: bool) {
        self.auto_headroom = enabled;
        self.update_headroom();
    }

    pub fn is_auto_headroom(&self) -> bool {
        self.auto_headroom
    }

    /// Weighted neighbor-overlap headroom across all 10 Biquad bands:
    ///   `b[i] + 0.22*(b[i-1] + b[i+1]) + 0.04*(b[i-2] + b[i+2])`
    /// plus safe post-compressor `punch_makeup` (`1.08`) so peaks remain <= 0 dBFS.
    fn update_headroom(&self) {
        let eq_gain = if !self.auto_headroom {
            1.0
        } else {
            let b = |idx: isize| -> f64 {
                if (0..10).contains(&idx) {
                    self.eq_bands[idx as usize].max(0.0)
                } else {
                    0.0
                }
            };
            let eff_boost_db = (0..10isize)
                .map(|i| b(i) + 0.22 * (b(i - 1) + b(i + 1)) + 0.04 * (b(i - 2) + b(i + 2)))
                .fold(0.0_f64, f64::max);
            if eff_boost_db > 0.0 {
                10_f64.powf(-eff_boost_db / 20.0)
            } else {
                1.0
            }
        };

        self.pre_gain.set_property("volume", eq_gain);

        let makeup = if self.punch_enabled && self.compressor.is_some() {
            1.08
        } else {
            1.0
        };
        self.punch_makeup.set_property("volume", makeup);
        self.update_limiter_state();
    }

    pub fn set_eq_band(&mut self, band_index: usize, gain_db: f64) {
        if band_index < 10 {
            let clamped = gain_db.clamp(-12.0, 12.0);
            self.eq_bands[band_index] = clamped;
            let prop_name = format!("band{band_index}");
            self.eq.set_property(&prop_name, clamped);
            self.update_headroom();
        }
    }

    pub fn set_all_eq_bands(&mut self, gains: [f64; 10]) {
        for (i, &gain) in gains.iter().enumerate() {
            let clamped = gain.clamp(-12.0, 12.0);
            self.eq_bands[i] = clamped;
            let prop_name = format!("band{i}");
            self.eq.set_property(&prop_name, clamped);
        }
        self.update_headroom();
    }

    pub fn get_eq_bands(&self) -> &[f64; 10] {
        &self.eq_bands
    }

    #[allow(dead_code)]
    pub fn reset_eq(&mut self) {
        self.set_all_eq_bands([0.0; 10]);
    }

    #[allow(dead_code)]
    pub fn set_bass_boost(&mut self, amount_db: f64) {
        let amount = amount_db.clamp(0.0, 12.0);
        self.set_eq_band(0, amount * 0.85);
        self.set_eq_band(1, amount * 0.65);
        self.set_eq_band(2, amount * 0.35);
    }

    pub fn set_preset(&mut self, preset: Preset) {
        self.set_all_eq_bands(preset.gains());
    }

    // ================================================================
    // Optional Pure 32-Bit Float Spatial & Dynamics Enhancements
    // ================================================================

    /// Sets pure 32-bit float Mid/Side stereo stage expansion (`0.0` = bit-perfect off, `1.0` = max wide).
    pub fn set_stereo_widening(&mut self, amount: f32) {
        let clamped = amount.clamp(0.0, 1.0);
        self.stereo_width = clamped;
        if let Some(ref sw) = self.stereo_widener {
            sw.set_property("matrix", build_stereo_matrix(clamped));
        }
        self.update_headroom();
    }

    pub fn get_stereo_widening(&self) -> f32 {
        self.stereo_width
    }

    pub fn has_stereo_widener(&self) -> bool {
        self.stereo_widener.is_some()
    }

    /// Toggles gentle soft-knee Studio Punch compression (`false` = bit-perfect 1:1 bypass).
    pub fn set_punch_enabled(&mut self, enabled: bool) {
        self.punch_enabled = enabled;
        if let Some(ref comp) = self.compressor {
            comp.set_property("ratio", if enabled { 0.65f32 } else { 1.0f32 });
        }
        self.update_headroom();
    }

    pub fn is_punch_enabled(&self) -> bool {
        self.punch_enabled
    }

    pub fn has_compressor(&self) -> bool {
        self.compressor.is_some()
    }

    /// Sets subtle 32-bit float acoustic room ambience (`0.0` = exact dry bypass, `1.0` = concert hall).
    pub fn set_room_reverb(&mut self, amount: f32) {
        let clamped = amount.clamp(0.0, 1.0);
        self.room_reverb_amount = clamped;
        if let Some(ref rev) = self.room_reverb {
            rev.set_property("level", clamped * 0.28);
            rev.set_property("room-size", 0.25 + clamped * 0.45);
        }
    }

    pub fn get_room_reverb(&self) -> f32 {
        self.room_reverb_amount
    }

    pub fn has_room_reverb(&self) -> bool {
        self.room_reverb.is_some()
    }

    /// Disables all optional DSP enhancements and restores the clean pure 32-bit float baseline.
    pub fn reset_dsp_effects(&mut self) {
        self.set_stereo_widening(0.0);
        self.set_punch_enabled(false);
        self.set_room_reverb(0.0);
        self.set_balance(0.0);
        self.set_auto_headroom(true);
    }

    /// Returns `true` when any optional spatial/dynamics enhancement is actively engaged.
    pub fn has_active_enhancements(&self) -> bool {
        self.punch_enabled
            || self.stereo_width > 0.005
            || self.room_reverb_amount > 0.005
            || self.get_balance().abs() > 0.01
    }

    // ================================================================
    // Live Stream Diagnostics (Codec, Sample Rate, Bitrate)
    // ================================================================

    pub fn get_stream_info(&self) -> StreamInfo {
        self.stream_info
            .lock()
            .map(|i| i.clone())
            .unwrap_or_default()
    }

    /// Returns `true` once whenever `StreamInfo` has been updated by the decoder or tags.
    pub fn take_stream_info_dirty(&self) -> bool {
        self.stream_info_dirty.swap(false, Ordering::AcqRel)
    }

    // ================================================================
    // Master Controls (Volume, Mute, Balance)
    // ================================================================

    pub fn set_volume(&self, volume: f64) {
        let max_vol = if self.has_limiter { 1.5 } else { 1.0 };
        self.volume.set_property("volume", volume.clamp(0.0, max_vol));
        self.update_limiter_state();
    }

    pub fn get_volume(&self) -> f64 {
        self.volume.property::<f64>("volume")
    }

    pub fn set_mute(&self, muted: bool) {
        self.volume.set_property("mute", muted);
    }

    pub fn is_muted(&self) -> bool {
        self.volume.property::<bool>("mute")
    }

    /// Sets stereo balance (`-1.0` = full left, `0.0` = center, `1.0` = full right).
    pub fn set_balance(&self, pan: f32) {
        self.balance.set_property("panorama", pan.clamp(-1.0, 1.0));
    }

    pub fn get_balance(&self) -> f32 {
        self.balance.property::<f32>("panorama")
    }

    // ================================================================
    // Transport, Gapless Queue & Playback Control
    // ================================================================

    /// Queues (or clears) the next track for gapless `playbin3` transition (`about-to-finish`).
    pub fn set_next_track(&self, next: Option<(usize, &str)>) {
        let converted = next.and_then(|(idx, path)| path_to_uri(path).ok().map(|u| (idx, u)));
        if let Ok(mut guard) = self.next_track.lock() {
            *guard = converted;
        }
    }

    pub fn load_file(&self, filepath: &str) -> Result<()> {
        let uri = path_to_uri(filepath)?;
        self.pipeline
            .set_state(gst::State::Null)
            .context("Failed to reset playbin3 state to Null")?;

        if let Ok(mut meta) = self.current_metadata.lock() {
            *meta = TrackMetadata::default();
        }
        if let Ok(mut info) = self.stream_info.lock() {
            *info = StreamInfo::default();
            self.stream_info_dirty.store(true, Ordering::Release);
        }
        if let Ok(mut q) = self.gapless_queue.lock() {
            q.clear();
        }
        if let Ok(mut next) = self.next_track.lock() {
            *next = None;
        }
        self.initial_stream_started.store(false, Ordering::Release);

        self.pipeline.set_property("uri", &uri);
        self.play()
    }

    pub fn play(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map(|_| ())
            .map_err(|err| anyhow!("Failed to start playback: {err:?}"))
    }

    pub fn pause(&self) -> Result<()> {
        self.pipeline
            .set_state(gst::State::Paused)
            .map(|_| ())
            .map_err(|err| anyhow!("Failed to pause playback: {err:?}"))
    }

    pub fn stop(&self) -> Result<()> {
        if let Ok(mut meta) = self.current_metadata.lock() {
            *meta = TrackMetadata::default();
        }
        if let Ok(mut info) = self.stream_info.lock() {
            *info = StreamInfo::default();
            self.stream_info_dirty.store(true, Ordering::Release);
        }
        if let Ok(mut q) = self.gapless_queue.lock() {
            q.clear();
        }
        if let Ok(mut next) = self.next_track.lock() {
            *next = None;
        }
        self.initial_stream_started.store(false, Ordering::Release);

        self.pipeline
            .set_state(gst::State::Null)
            .map(|_| ())
            .map_err(|err| anyhow!("Failed to stop playback: {err:?}"))
    }

    #[allow(dead_code)]
    pub fn is_playing(&self) -> bool {
        let (_, current, _) = self.pipeline.state(gst::ClockTime::ZERO);
        current == gst::State::Playing
    }

    /// Returns current playback position in fractional seconds.
    pub fn get_position(&self) -> Option<f64> {
        self.pipeline
            .query_position::<gst::ClockTime>()
            .map(|t| t.nseconds() as f64 / 1_000_000_000.0)
    }

    /// Returns total stream duration in fractional seconds.
    pub fn get_duration(&self) -> Option<f64> {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .map(|t| t.nseconds() as f64 / 1_000_000_000.0)
    }

    /// Performs an accurate flush seek to `position_sec` seconds.
    pub fn seek_position(&self, position_sec: f64) -> Result<()> {
        if !position_sec.is_finite() || position_sec < 0.0 {
            return Err(anyhow!("Invalid seek position: {position_sec}"));
        }
        let position = gst::ClockTime::from_nseconds((position_sec * 1_000_000_000.0) as u64);
        self.pipeline
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, position)
            .map_err(|err| anyhow!("Seek failed: {err:?}"))
    }

    // ================================================================
    // Event Polling for GUI Integration
    // ================================================================

    /// Drains pending messages from the GStreamer bus (~30 FPS from GUI timer).
    pub fn poll_events(&self) -> Vec<EngineEvent> {
        let mut events = Vec::new();
        let Some(bus) = self.pipeline.bus() else {
            return events;
        };

        let mut latest_spectrum: Option<Vec<f32>> = None;
        let mut metadata_changed = false;

        while let Some(msg) = bus.pop() {
            match msg.view() {
                gst::MessageView::StreamStart(..) => {
                    if self.initial_stream_started.swap(true, Ordering::AcqRel) {
                        if let Ok(mut q) = self.gapless_queue.lock() {
                            if let Some(next_idx) = q.pop_front() {
                                if let Ok(mut meta) = self.current_metadata.lock() {
                                    *meta = TrackMetadata::default();
                                }
                                metadata_changed = false;
                                events.push(EngineEvent::GaplessAdvanced(next_idx));
                            }
                        }
                    }
                }
                gst::MessageView::Eos(..) => {
                    events.push(EngineEvent::EndOfStream);
                }
                gst::MessageView::Error(err) => {
                    let debug_info = err.debug().unwrap_or_default();
                    events.push(EngineEvent::Error(format!(
                        "{} ({})",
                        err.error(),
                        debug_info
                    )));
                }
                gst::MessageView::Tag(tag_msg) => {
                    let tags = tag_msg.tags();
                    if let Ok(mut meta) = self.current_metadata.lock() {
                        if let Some(title) = tags.get::<gst::tags::Title>() {
                            let val = Some(title.get().to_string());
                            if meta.title != val {
                                meta.title = val;
                                metadata_changed = true;
                            }
                        }
                        if let Some(artist) = tags.get::<gst::tags::Artist>() {
                            let val = Some(artist.get().to_string());
                            if meta.artist != val {
                                meta.artist = val;
                                metadata_changed = true;
                            }
                        }
                        if let Some(album) = tags.get::<gst::tags::Album>() {
                            let val = Some(album.get().to_string());
                            if meta.album != val {
                                meta.album = val;
                                metadata_changed = true;
                            }
                        }
                    }

                    // Extract technical Hi-Fi codec & bitrate tags
                    if let Ok(mut info) = self.stream_info.lock() {
                        let mut changed = false;
                        if let Some(codec_tag) = tags.get::<gst::tags::AudioCodec>() {
                            let norm = normalize_codec_name(codec_tag.get());
                            if info.codec.as_deref() != Some(norm.as_str()) {
                                info.codec = Some(norm);
                                changed = true;
                            }
                        }
                        if let Some(br_tag) = tags.get::<gst::tags::Bitrate>() {
                            let kbps = br_tag.get() / 1000;
                            if kbps > 0 && info.bitrate_kbps != Some(kbps) {
                                info.bitrate_kbps = Some(kbps);
                                changed = true;
                            }
                        }
                        if changed {
                            self.stream_info_dirty.store(true, Ordering::Release);
                        }
                    }
                }
                gst::MessageView::Element(elem) => {
                    if let Some(structure) = elem.structure() {
                        if structure.name() == "spectrum" {
                            if let Ok(mags) = structure.get::<gst::List>("magnitude") {
                                let threshold = self.spectrum_threshold_db;
                                let freqs: Vec<f32> = mags
                                    .as_slice()
                                    .iter()
                                    .filter_map(|val| val.get::<f32>().ok())
                                    .map(|db| ((db - threshold) / -threshold).clamp(0.0, 1.0))
                                    .collect();
                                latest_spectrum = Some(freqs);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if metadata_changed {
            if let Ok(meta) = self.current_metadata.lock() {
                events.push(EngineEvent::MetadataUpdated(meta.clone()));
            }
        }

        if let Some(spec) = latest_spectrum {
            events.push(EngineEvent::Spectrum(spec));
        }

        events
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure_chain_peak(chain: &[&gst::Element], pipe: &gst::Pipeline, sink: &gst::Element) -> f32 {
        let peak = Arc::new(Mutex::new(0.0_f32));
        let peak_cb = Arc::clone(&peak);
        sink.set_property("signal-handoffs", true);
        sink.connect("handoff", false, move |vals| {
            if let Ok(buf) = vals[1].get::<gst::Buffer>() {
                if let Ok(map) = buf.map_readable() {
                    let mut m = 0.0_f32;
                    for b in map.as_slice().chunks_exact(4) {
                        let s = f32::from_ne_bytes([b[0], b[1], b[2], b[3]]).abs();
                        if s.is_finite() {
                            m = m.max(s);
                        }
                    }
                    if let Ok(mut guard) = peak_cb.lock() {
                        *guard = guard.max(m);
                    }
                }
            }
            None
        });

        pipe.add_many(chain).unwrap();
        gst::Element::link_many(chain).unwrap();
        pipe.set_state(gst::State::Playing).unwrap();
        let bus = pipe.bus().unwrap();
        let _ = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(5),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        );
        pipe.set_state(gst::State::Null).unwrap();
        let pk = *peak.lock().unwrap();
        pk
    }

    #[test]
    fn engine_pure_32bit_dsp_controls_and_dynamic_limiter() {
        gst::init().expect("gst::init");
        if gst::ElementFactory::find("equalizer-10bands").is_none()
            || gst::ElementFactory::find("playbin3").is_none()
        {
            return;
        }

        let mut engine = AudioEngine::new().expect("AudioEngine::new should succeed");
        assert!(!engine.has_active_enhancements());
        assert_eq!(engine.get_stereo_widening(), 0.0);
        assert!(!engine.is_punch_enabled());
        assert_eq!(engine.get_room_reverb(), 0.0);
        assert_eq!(engine.get_balance(), 0.0);
        assert!(engine.is_auto_headroom());

        // Dynamic transparent limiter: OFF by default at 80% / 100% Flat!
        assert!(!engine.is_limiter_active());
        engine.set_volume(1.0);
        assert!(!engine.is_limiter_active());

        // Above 100% -> limiter automatically engages to protect against clipping!
        if engine.has_limiter {
            engine.set_volume(1.25);
            assert!(engine.is_limiter_active());
            engine.set_volume(0.85);
            assert!(!engine.is_limiter_active());

            // Auto-headroom OFF + EQ boost -> limiter automatically engages!
            engine.set_eq_band(0, 6.0);
            assert!(!engine.is_limiter_active()); // protected by auto-headroom
            engine.set_auto_headroom(false);
            assert!(engine.is_limiter_active());
            engine.set_auto_headroom(true);
            assert!(!engine.is_limiter_active());
            engine.reset_eq();
        }

        engine.set_stereo_widening(0.6);
        assert!((engine.get_stereo_widening() - 0.6).abs() < 1e-6);
        assert!(engine.has_active_enhancements());

        engine.set_punch_enabled(true);
        assert!(engine.is_punch_enabled());

        engine.set_room_reverb(0.4);
        assert!((engine.get_room_reverb() - 0.4).abs() < 1e-6);

        engine.set_balance(-0.35);
        assert!((engine.get_balance() + 0.35).abs() < 1e-5);

        engine.reset_dsp_effects();
        assert!(!engine.has_active_enhancements());
        assert_eq!(engine.get_stereo_widening(), 0.0);
        assert!(!engine.is_punch_enabled());
        assert_eq!(engine.get_room_reverb(), 0.0);
        assert_eq!(engine.get_balance(), 0.0);
        assert!(engine.is_auto_headroom());
        assert!(!engine.is_limiter_active());
    }

    #[test]
    fn anti_clipping_punch_and_adjacent_eq_never_exceed_unity() {
        gst::init().expect("gst::init");
        if gst::ElementFactory::find("equalizer-10bands").is_none()
            || gst::ElementFactory::find("audiodynamic").is_none()
        {
            return;
        }

        // 1. Test Post-Compressor Studio Punch Makeup (1.08) on 0 dBFS sine
        {
            let pipe = gst::Pipeline::new();
            let src = gst::ElementFactory::make("audiotestsrc")
                .property("num-buffers", 25i32)
                .property("volume", 1.0f64)
                .property("freq", 1000.0f64)
                .build()
                .unwrap();
            let conv = gst::ElementFactory::make("audioconvert").build().unwrap();
            let caps = gst::Caps::builder("audio/x-raw")
                .field("format", "F32LE")
                .field("channels", 2i32)
                .field("rate", 48000i32)
                .build();
            let cf = gst::ElementFactory::make("capsfilter")
                .property("caps", &caps)
                .build()
                .unwrap();
            let comp = gst::ElementFactory::make("audiodynamic")
                .property("threshold", 0.42f32)
                .property("ratio", 0.65f32)
                .build()
                .unwrap();
            comp.set_property_from_str("characteristics", "soft-knee");
            comp.set_property_from_str("mode", "compressor");
            let makeup = gst::ElementFactory::make("volume")
                .property("volume", 1.08f64)
                .build()
                .unwrap();
            let sink = gst::ElementFactory::make("fakesink").build().unwrap();
            let peak = measure_chain_peak(&[&src, &conv, &cf, &comp, &makeup, &sink], &pipe, &sink);
            assert!(
                peak <= 1.0 && peak > 0.85,
                "Post-compressor punch peak out of safe range: {peak}"
            );
        }

        // 2. Test Neighbor-Weighted EQ Headroom with 5 adjacent +12 dB bands
        {
            let pipe = gst::Pipeline::new();
            let src = gst::ElementFactory::make("audiotestsrc")
                .property("num-buffers", 30i32)
                .property("volume", 1.0f64)
                .property("freq", 947.0f64)
                .build()
                .unwrap();
            let conv = gst::ElementFactory::make("audioconvert").build().unwrap();
            let caps = gst::Caps::builder("audio/x-raw")
                .field("format", "F32LE")
                .field("channels", 2i32)
                .field("rate", 48000i32)
                .build();
            let cf = gst::ElementFactory::make("capsfilter")
                .property("caps", &caps)
                .build()
                .unwrap();
            let eff_db = 12.0 + 0.22 * 24.0 + 0.04 * 24.0;
            let pre_gain = gst::ElementFactory::make("volume")
                .property("volume", 10_f64.powf(-eff_db / 20.0))
                .build()
                .unwrap();
            let eq = gst::ElementFactory::make("equalizer-10bands").build().unwrap();
            for b in ["band3", "band4", "band5", "band6", "band7"] {
                eq.set_property(b, 12.0f64);
            }
            let sink = gst::ElementFactory::make("fakesink").build().unwrap();
            let peak = measure_chain_peak(&[&src, &conv, &cf, &pre_gain, &eq, &sink], &pipe, &sink);
            assert!(
                peak <= 1.0 && peak > 0.80,
                "Weighted EQ headroom peak out of safe range: {peak}"
            );
        }
    }

    #[test]
    fn mid_side_stereo_matrix_bit_exact_and_clip_free() {
        gst::init().expect("gst::init");
        for w in [0.0f32, 0.3, 0.6, 1.0] {
            let mat = build_stereo_matrix(w);
            let rows: Vec<gst::Array> = mat
                .as_slice()
                .iter()
                .map(|v| v.get::<gst::Array>().unwrap())
                .collect();
            let a = rows[0].as_slice()[0].get::<f64>().unwrap();
            let b = rows[0].as_slice()[1].get::<f64>().unwrap();
            assert!((-1.0..=1.0).contains(&a) && (-1.0..=1.0).contains(&b));
            assert!((a.abs() + b.abs() - 1.0).abs() < 1e-6);
            assert!(a + b >= 0.68, "Center mid gain dropped too low: {}", a + b);
            if w == 0.0 {
                assert!((a - 1.0).abs() < 1e-12 && b.abs() < 1e-12);
            }
        }
    }

    #[test]
    fn hires_96khz_dsp_preserves_native_rate_before_resampler() {
        gst::init().expect("gst::init");
        if gst::ElementFactory::find("equalizer-10bands").is_none()
            || gst::ElementFactory::find("spectrum").is_none()
        {
            return;
        }
        let pipe = gst::Pipeline::new();
        let src = gst::ElementFactory::make("audiotestsrc")
            .property("num-buffers", 10i32)
            .build()
            .unwrap();
        let hi_caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("channels", 2i32)
            .field("rate", 96000i32)
            .build();
        let cf_in = gst::ElementFactory::make("capsfilter")
            .property("caps", &hi_caps)
            .build()
            .unwrap();
        let eq = gst::ElementFactory::make("equalizer-10bands").build().unwrap();
        let spec = gst::ElementFactory::make("spectrum")
            .property("bands", 1024u32)
            .property("post-messages", false)
            .build()
            .unwrap();
        let resamp = gst::ElementFactory::make("audioresample")
            .property("quality", 10i32)
            .build()
            .unwrap();
        let conv_out = gst::ElementFactory::make("audioconvert").build().unwrap();
        let out_caps = gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("channels", 2i32)
            .field("rate", 48000i32)
            .build();
        let cf_out = gst::ElementFactory::make("capsfilter")
            .property("caps", &out_caps)
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();

        pipe.add_many([&src, &cf_in, &eq, &spec, &resamp, &conv_out, &cf_out, &sink])
            .unwrap();
        gst::Element::link_many([&src, &cf_in, &eq, &spec, &resamp, &conv_out, &cf_out, &sink])
            .unwrap();

        pipe.set_state(gst::State::Playing).unwrap();
        let _ = pipe.bus().unwrap().timed_pop_filtered(
            gst::ClockTime::from_seconds(3),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        );

        let eq_rate = eq
            .static_pad("src")
            .unwrap()
            .current_caps()
            .and_then(|c| c.structure(0).and_then(|s| s.get::<i32>("rate").ok()));
        let spec_rate = spec
            .static_pad("src")
            .unwrap()
            .current_caps()
            .and_then(|c| c.structure(0).and_then(|s| s.get::<i32>("rate").ok()));
        pipe.set_state(gst::State::Null).unwrap();

        assert_eq!(eq_rate, Some(96000));
        assert_eq!(spec_rate, Some(96000));
    }

    #[test]
    fn stream_info_badge_formatting() {
        let flac = StreamInfo {
            codec: Some(normalize_codec_name("Free Lossless Audio Codec (FLAC)")),
            sample_rate: Some(96000),
            channels: Some(2),
            bitrate_kbps: Some(2800),
        };
        assert_eq!(flac.format_badge().as_deref(), Some("FLAC 96kHz"));

        let mp3 = StreamInfo {
            codec: Some(normalize_codec_name("MPEG-1 Layer 3 (MP3)")),
            sample_rate: Some(44100),
            channels: Some(2),
            bitrate_kbps: Some(320),
        };
        assert_eq!(mp3.format_badge().as_deref(), Some("MP3 320k 44.1kHz"));
    }

    #[test]
    fn live_f32_dsp_pipeline_modulation_while_playing() {
        gst::init().expect("gst::init");
        let Some(sw) = gst::ElementFactory::make("audiomixmatrix")
            .property("in-channels", 2u32)
            .property("out-channels", 2u32)
            .property("channel-mask", u64::MAX)
            .build()
            .ok()
        else {
            return;
        };
        sw.set_property_from_str("mode", "manual");
        sw.set_property("matrix", build_stereo_matrix(0.0));

        let src = gst::ElementFactory::make("audiotestsrc")
            .property("num-buffers", 30i32)
            .build()
            .unwrap();
        let queue = gst::ElementFactory::make("queue").build().unwrap();
        let conv = gst::ElementFactory::make("audioconvert").build().unwrap();
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("channels", 2i32)
            .build();
        let cf = gst::ElementFactory::make("capsfilter")
            .property("caps", &caps)
            .build()
            .unwrap();
        let comp = gst::ElementFactory::make("audiodynamic")
            .property("threshold", 0.42f32)
            .property("ratio", 1.0f32)
            .build()
            .unwrap();
        comp.set_property_from_str("characteristics", "soft-knee");
        comp.set_property_from_str("mode", "compressor");
        let rev = gst::ElementFactory::make("freeverb")
            .property("level", 0.0f32)
            .property("room-size", 0.35f32)
            .property("damping", 0.55f32)
            .property("width", 1.0f32)
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("fakesink").build().unwrap();

        let pipe = gst::Pipeline::new();
        pipe.add_many([&src, &queue, &conv, &cf, &comp, &sw, &rev, &sink])
            .unwrap();
        gst::Element::link_many([&src, &queue, &conv, &cf, &comp, &sw, &rev, &sink]).unwrap();

        pipe.set_state(gst::State::Playing).unwrap();
        let (res, _, _) = pipe.state(gst::ClockTime::from_seconds(2));
        assert!(res.is_ok(), "Pipeline failed to enter Playing state");

        sw.set_property("matrix", build_stereo_matrix(0.65));
        comp.set_property("ratio", 0.65f32);
        rev.set_property("level", 0.16f32);
        rev.set_property("room-size", 0.52f32);
        sw.set_property("matrix", build_stereo_matrix(0.0));
        comp.set_property("ratio", 1.0f32);
        rev.set_property("level", 0.0f32);

        let bus = pipe.bus().unwrap();
        let msg = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(5),
            &[gst::MessageType::Error, gst::MessageType::Eos],
        );
        pipe.set_state(gst::State::Null).unwrap();
        match msg.map(|m| m.type_()) {
            Some(gst::MessageType::Eos) => {}
            other => panic!("Expected clean EOS during live F32LE DSP test, got {:?}", other),
        }
    }
}
