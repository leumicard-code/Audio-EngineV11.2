// ============================================================================
// waveform.rs — Background GStreamer Waveform Scanner & Interactive Cairo Scrubber
// ============================================================================

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer::prelude::ObjectExt;
use gtk::cairo::{Context, LinearGradient, RadialGradient};
use gtk::glib;
use gtk::prelude::*;
use gtk::{
    Align, DrawingArea, EventControllerMotion, EventControllerScroll, EventControllerScrollFlags,
    GestureClick, GestureDrag,
};

use crate::theme::Theme;

pub const WAVEFORM_BARS: usize = 128;

pub struct WaveformScanResult {
    pub generation: u64,
    pub peaks: Vec<f32>,
}

/// Spawns a cancellable background GStreamer decode thread that computes `WAVEFORM_BARS`
/// normalized peak/RMS amplitudes across the full audio track without touching
/// the live playback pipeline.
pub fn spawn_waveform_scan(
    path: PathBuf,
    generation: u64,
    active_gen: Arc<AtomicU64>,
    tx: mpsc::Sender<WaveformScanResult>,
) {
    std::thread::spawn(move || {
        if let Some(peaks) = extract_waveform_peaks(&path, WAVEFORM_BARS, generation, &active_gen) {
            if active_gen.load(Ordering::Acquire) == generation {
                let _ = tx.send(WaveformScanResult { generation, peaks });
            }
        }
    });
}

fn extract_waveform_peaks(
    path: &PathBuf,
    bar_count: usize,
    generation: u64,
    active_gen: &Arc<AtomicU64>,
) -> Option<Vec<f32>> {
    let _ = gst::init();
    let pipeline = gst::Pipeline::new();

    let src = gst::ElementFactory::make("filesrc").build().ok()?;
    src.set_property("location", path.to_string_lossy().as_ref());

    let decode = gst::ElementFactory::make("decodebin").build().ok()?;
    let convert = gst::ElementFactory::make("audioconvert").build().ok()?;
    let resample = gst::ElementFactory::make("audioresample").build().ok()?;
    let capsfilter = gst::ElementFactory::make("capsfilter").build().ok()?;
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("channels", 1i32)
        .field("rate", 8000i32)
        .build();
    capsfilter.set_property("caps", &caps);

    let sink = gst::ElementFactory::make("fakesink").build().ok()?;
    sink.set_property("sync", false);
    sink.set_property("signal-handoffs", true);

    pipeline
        .add_many([&src, &decode, &convert, &resample, &capsfilter, &sink])
        .ok()?;
    src.link(&decode).ok()?;
    gst::Element::link_many([&convert, &resample, &capsfilter, &sink]).ok()?;

    let convert_weak = convert.downgrade();
    let pipe_weak = pipeline.downgrade();
    decode.connect_pad_added(move |_, src_pad| {
        let media_name = src_pad
            .current_caps()
            .or_else(|| Some(src_pad.query_caps(None)))
            .and_then(|c| c.structure(0).map(|s| s.name().to_string()))
            .unwrap_or_default();

        if media_name.starts_with("audio/") {
            if let Some(conv) = convert_weak.upgrade() {
                if let Some(sink_pad) = conv.static_pad("sink") {
                    if !sink_pad.is_linked() {
                        let _ = src_pad.link(&sink_pad);
                    }
                }
            }
        } else if media_name.starts_with("video/") || media_name.starts_with("image/") {
            // Drain embedded album cover art pads so decodebin never stalls
            if let Some(pipe) = pipe_weak.upgrade() {
                if let Ok(fake) = gst::ElementFactory::make("fakesink")
                    .property("sync", false)
                    .property("async", false)
                    .build()
                {
                    if pipe.add(&fake).is_ok() {
                        let _ = fake.sync_state_with_parent();
                        if let Some(sink_pad) = fake.static_pad("sink") {
                            let _ = src_pad.link(&sink_pad);
                        }
                    }
                }
            }
        }
    });

    // Collect downsampled block peaks (~50 ms blocks = 400 samples at 8 kHz)
    let raw_peaks: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::with_capacity(4096)));
    let buffers_seen = Arc::new(AtomicU64::new(0));
    let raw_peaks_cb = Arc::clone(&raw_peaks);
    let active_gen_cb = Arc::clone(active_gen);
    let buffers_cb = Arc::clone(&buffers_seen);
    sink.connect("handoff", false, move |values| {
        if active_gen_cb.load(Ordering::Acquire) != generation {
            return None;
        }
        buffers_cb.fetch_add(1, Ordering::Relaxed);
        if let Ok(buf) = values[1].get::<gst::Buffer>() {
            if let Ok(map) = buf.map_readable() {
                let bytes = map.as_slice();
                let chunk_samples = 400usize; // 50 ms at 8 kHz
                let mut local = Vec::new();
                let mut acc_sq = 0.0_f32;
                let mut peak = 0.0_f32;
                let mut n = 0usize;

                for b in bytes.chunks_exact(4) {
                    let s = f32::from_ne_bytes([b[0], b[1], b[2], b[3]]).abs();
                    if s.is_finite() {
                        peak = peak.max(s);
                        acc_sq += s * s;
                    }
                    n += 1;
                    if n >= chunk_samples {
                        let rms = (acc_sq / n as f32).sqrt();
                        local.push((rms * 0.65 + peak * 0.35).clamp(0.0, 1.0));
                        acc_sq = 0.0;
                        peak = 0.0;
                        n = 0;
                    }
                }
                if n > 0 {
                    let rms = (acc_sq / n as f32).sqrt();
                    local.push((rms * 0.65 + peak * 0.35).clamp(0.0, 1.0));
                }
                if let Ok(mut guard) = raw_peaks_cb.lock() {
                    guard.extend_from_slice(&local);
                }
            }
        }
        None
    });

    if pipeline.set_state(gst::State::Playing).is_err() {
        let _ = pipeline.set_state(gst::State::Null);
        drop(pipeline);
        crate::mem_opt::trim();
        return None;
    }

    if let Some(bus) = pipeline.bus() {
        let mut last_buffers = 0u64;
        let mut idle_ticks = 0u32;
        let mut failed = false;
        loop {
            if active_gen.load(Ordering::Acquire) != generation {
                let _ = pipeline.set_state(gst::State::Null);
                drop(pipeline);
                crate::mem_opt::trim();
                return None;
            }
            if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(80)) {
                match msg.view() {
                    gst::MessageView::Eos(_) => break,
                    gst::MessageView::Error(_) => {
                        failed = true;
                        break;
                    }
                    _ => {}
                }
            } else {
                let cur = buffers_seen.load(Ordering::Relaxed);
                if cur != last_buffers {
                    last_buffers = cur;
                    idle_ticks = 0;
                } else {
                    idle_ticks += 1;
                    if idle_ticks >= 188 {
                        failed = true;
                        break;
                    }
                }
            }
        }
        if failed {
            let _ = pipeline.set_state(gst::State::Null);
            drop(pipeline);
            crate::mem_opt::trim();
            return None;
        }
    }

    let _ = pipeline.set_state(gst::State::Null);
    drop(pipeline);

    let samples = {
        let mut guard = raw_peaks.lock().ok()?;
        std::mem::take(&mut *guard)
    };
    if samples.is_empty() {
        crate::mem_opt::trim();
        return None;
    }

    // Resample collected envelopes into exact `bar_count` bars
    let mut bars = vec![0.12_f32; bar_count];
    let len = samples.len();
    for i in 0..bar_count {
        let start = (i * len) / bar_count;
        let end = (((i + 1) * len) / bar_count).max(start + 1).min(len);
        let mut max_v = 0.0_f32;
        let mut sum_v = 0.0_f32;
        for &v in &samples[start..end] {
            max_v = max_v.max(v);
            sum_v += v;
        }
        let avg = sum_v / (end - start).max(1) as f32;
        bars[i] = max_v * 0.6 + avg * 0.4;
    }

    let global_max = bars.iter().copied().fold(0.001_f32, f32::max);
    for v in &mut bars {
        let norm = (*v / global_max).clamp(0.0, 1.0);
        *v = (0.10 + 0.90 * norm.powf(0.72)).clamp(0.10, 1.0);
    }

    drop(samples);
    crate::mem_opt::trim();
    Some(bars)
}

fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

struct WaveformState {
    peaks: Vec<f32>,
    is_real_scan: bool,
    progress: f64,       // 0.0..1.0
    hover_frac: Option<f64>,
    theme: Theme,
}

#[derive(Clone)]
pub struct WaveformSeekBar {
    area: DrawingArea,
    state: Rc<RefCell<WaveformState>>,
    is_dragging: Rc<Cell<bool>>,
}

impl WaveformSeekBar {
    pub fn new(theme: &Theme) -> Self {
        let area = DrawingArea::builder()
            .content_height(46)
            .hexpand(true)
            .tooltip_text("Click or drag waveform to seek")
            .build();
        area.set_cursor_from_name(Some("pointer"));

        let placeholder = Self::placeholder_wave(WAVEFORM_BARS);
        let state = Rc::new(RefCell::new(WaveformState {
            peaks: placeholder,
            is_real_scan: false,
            progress: 0.0,
            hover_frac: None,
            theme: theme.clone(),
        }));
        let is_dragging = Rc::new(Cell::new(false));

        let st_draw = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            let st = st_draw.borrow();
            let th = &st.theme;
            let wf = w as f64;
            let hf = h as f64;
            if wf < 10.0 || hf < 10.0 {
                return;
            }

            // Subtle dark studio trough
            let (bg_r, bg_g, bg_b) = th.card_bg.cairo_f64();
            let (bd_r, bd_g, bd_b) = th.border.cairo_f64();
            cr.set_source_rgba(bg_r, bg_g, bg_b, if th.is_dark() { 0.72 } else { 0.90 });
            rounded_rect(cr, 0.5, 0.5, wf - 1.0, hf - 1.0, 8.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(bd_r, bd_g, bd_b, 0.55);
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            let pad_x = 8.0;
            let pad_y = 5.0;
            let inner_w = (wf - pad_x * 2.0).max(1.0);
            let inner_h = (hf - pad_y * 2.0).max(8.0);
            let mid_y = pad_y + inner_h * 0.64; // SoundCloud-style 64/36 reflection split
            let upper_max = inner_h * 0.60;
            let lower_max = inner_h * 0.30;

            let n = st.peaks.len().max(1);
            let step = inner_w / n as f64;
            let bar_w = (step - 1.4).max(1.6);

            let (lo_r, lo_g, lo_b) = th.spec_low.cairo_f64();
            let (ac_r, ac_g, ac_b) = th.accent.cairo_f64();
            let (hi_r, hi_g, hi_b) = th.spec_high.cairo_f64();
            let (mu_r, mu_g, mu_b) = th.text_muted.cairo_f64();
            let (tx_r, tx_g, tx_b) = th.text_main.cairo_f64();

            let played_grad = LinearGradient::new(pad_x, 0.0, pad_x + inner_w, 0.0);
            played_grad.add_color_stop_rgba(0.0, lo_r, lo_g, lo_b, 0.96);
            played_grad.add_color_stop_rgba(0.55, ac_r, ac_g, ac_b, 0.98);
            played_grad.add_color_stop_rgba(1.0, hi_r, hi_g, hi_b, 0.96);

            let refl_grad = LinearGradient::new(pad_x, 0.0, pad_x + inner_w, 0.0);
            refl_grad.add_color_stop_rgba(0.0, lo_r, lo_g, lo_b, 0.34);
            refl_grad.add_color_stop_rgba(0.55, ac_r, ac_g, ac_b, 0.36);
            refl_grad.add_color_stop_rgba(1.0, hi_r, hi_g, hi_b, 0.34);

            let prog = st.progress.clamp(0.0, 1.0);
            let hover = st.hover_frac;
            let base_alpha = if st.is_real_scan { 0.34 } else { 0.18 };

            for i in 0..n {
                let frac = (i as f64 + 0.5) / n as f64;
                let x = pad_x + i as f64 * step;
                let amp = st.peaks[i].clamp(0.08, 1.0) as f64;
                let up_h = (amp * upper_max).max(2.0);
                let dn_h = (amp * lower_max).max(1.5);

                let is_played = frac <= prog;
                let is_hover_preview = hover.map(|h| frac <= h && !is_played).unwrap_or(false);

                // Upper bar
                if is_played {
                    let _ = cr.set_source(&played_grad);
                } else if is_hover_preview {
                    cr.set_source_rgba(ac_r, ac_g, ac_b, 0.45);
                } else {
                    cr.set_source_rgba(mu_r, mu_g, mu_b, base_alpha);
                }
                rounded_rect(cr, x, mid_y - up_h - 0.5, bar_w, up_h, 1.2);
                let _ = cr.fill();

                // Lower reflection bar
                if is_played {
                    let _ = cr.set_source(&refl_grad);
                } else if is_hover_preview {
                    cr.set_source_rgba(ac_r, ac_g, ac_b, 0.22);
                } else {
                    cr.set_source_rgba(mu_r, mu_g, mu_b, base_alpha * 0.45);
                }
                rounded_rect(cr, x, mid_y + 1.0, bar_w, dn_h, 1.0);
                let _ = cr.fill();
            }

            // Subtle centerline
            cr.set_source_rgba(bd_r, bd_g, bd_b, 0.35);
            cr.set_line_width(0.8);
            cr.move_to(pad_x, mid_y + 0.25);
            cr.line_to(pad_x + inner_w, mid_y + 0.25);
            let _ = cr.stroke();

            // Glowing playhead cursor
            let head_x = pad_x + prog * inner_w;
            if prog > 0.001 {
                cr.set_source_rgba(ac_r, ac_g, ac_b, 0.28);
                cr.rectangle(head_x - 3.0, pad_y, 6.0, inner_h);
                let _ = cr.fill();

                cr.set_source_rgba(tx_r, tx_g, tx_b, 0.92);
                rounded_rect(cr, head_x - 1.0, pad_y, 2.0, inner_h, 1.0);
                let _ = cr.fill();
            }

            // Hover guide line
            if let Some(hf_pos) = hover {
                let hx = pad_x + hf_pos.clamp(0.0, 1.0) * inner_w;
                cr.set_source_rgba(tx_r, tx_g, tx_b, 0.45);
                cr.set_line_width(1.0);
                cr.move_to(hx, pad_y);
                cr.line_to(hx, pad_y + inner_h);
                let _ = cr.stroke();
            }
        });

        // Hover tracking
        let motion = EventControllerMotion::new();
        {
            let st = Rc::clone(&state);
            let area_c = area.clone();
            motion.connect_motion(move |_, x, _| {
                let w = area_c.width() as f64;
                if w > 16.0 {
                    let frac = ((x - 8.0) / (w - 16.0)).clamp(0.0, 1.0);
                    st.borrow_mut().hover_frac = Some(frac);
                    area_c.queue_draw();
                }
            });
        }
        {
            let st = Rc::clone(&state);
            let area_c = area.clone();
            motion.connect_leave(move |_| {
                st.borrow_mut().hover_frac = None;
                area_c.queue_draw();
            });
        }
        area.add_controller(motion);

        Self {
            area,
            state,
            is_dragging,
        }
    }

    fn placeholder_wave(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / n as f32;
                let v = 0.22
                    + 0.28 * (t * 14.0).sin().abs()
                    + 0.16 * (t * 31.0 + 1.2).cos().abs();
                v.clamp(0.12, 0.72)
            })
            .collect()
    }

    pub fn widget(&self) -> &DrawingArea {
        &self.area
    }

    pub fn is_dragging(&self) -> bool {
        self.is_dragging.get()
    }

    pub fn set_progress(&self, frac: f64) {
        let clamped = frac.clamp(0.0, 1.0);
        let mut st = self.state.borrow_mut();
        if (st.progress - clamped).abs() > 0.0015 || clamped == 0.0 {
            st.progress = clamped;
            drop(st);
            self.area.queue_draw();
        }
    }

    pub fn set_peaks(&self, peaks: Vec<f32>) {
        if peaks.is_empty() {
            return;
        }
        let mut st = self.state.borrow_mut();
        st.peaks = peaks;
        st.is_real_scan = true;
        drop(st);
        self.area.queue_draw();
    }

    pub fn reset_placeholder(&self) {
        let mut st = self.state.borrow_mut();
        st.peaks = Self::placeholder_wave(WAVEFORM_BARS);
        st.is_real_scan = false;
        st.progress = 0.0;
        drop(st);
        self.area.queue_draw();
    }

    pub fn set_theme(&self, theme: &Theme) {
        self.state.borrow_mut().theme = theme.clone();
        self.area.queue_draw();
    }

    pub fn on_seek<F: Fn(f64) + 'static>(&self, cb: F) {
        let cb = Rc::new(cb);

        // Unified single click + smooth drag scrubbing (fires seek callback ONCE on release)
        let drag = GestureDrag::new();
        let drag_start_x = Rc::new(Cell::new(0.0_f64));
        {
            let dragging = Rc::clone(&self.is_dragging);
            let start_x = Rc::clone(&drag_start_x);
            let st = Rc::clone(&self.state);
            let area_c = self.area.clone();
            drag.connect_drag_begin(move |_, x, _| {
                dragging.set(true);
                start_x.set(x);
                let w = area_c.width() as f64;
                if w > 16.0 {
                    let frac = ((x - 8.0) / (w - 16.0)).clamp(0.0, 1.0);
                    st.borrow_mut().progress = frac;
                    area_c.queue_draw();
                }
            });
        }
        {
            let st = Rc::clone(&self.state);
            let area_c = self.area.clone();
            let start_x = Rc::clone(&drag_start_x);
            drag.connect_drag_update(move |_, offset_x, _| {
                let w = area_c.width() as f64;
                if w > 16.0 {
                    let x = start_x.get() + offset_x;
                    let frac = ((x - 8.0) / (w - 16.0)).clamp(0.0, 1.0);
                    st.borrow_mut().progress = frac;
                    area_c.queue_draw();
                }
            });
        }
        {
            let dragging = Rc::clone(&self.is_dragging);
            let st = Rc::clone(&self.state);
            let cb_c = Rc::clone(&cb);
            drag.connect_drag_end(move |_, _, _| {
                let frac = st.borrow().progress;
                dragging.set(false);
                cb_c(frac);
            });
        }
        self.area.add_controller(drag);
    }
}

// ============================================================================
// Custom Cairo Studio Volume Fader (`StudioVolumeSlider`) — Unlocked 0..=150%
// ============================================================================

struct VolumeSliderState {
    value: f64, // 0.0..=150.0
    muted: bool,
    hovered: bool,
    dragging: bool,
    hover_t: f64,
    animating: bool,
    theme: Theme,
}

#[derive(Clone)]
pub struct StudioVolumeSlider {
    area: DrawingArea,
    state: Rc<RefCell<VolumeSliderState>>,
}

impl StudioVolumeSlider {
    pub fn new(initial_pct: f64, theme: &Theme) -> Self {
        let area = DrawingArea::builder()
            .content_width(116)
            .content_height(30)
            .hexpand(false)
            .valign(Align::Center)
            .tooltip_text("Master Volume (0–150%, drag/click/scroll; Peak Limiter active >100%)")
            .build();
        area.set_cursor_from_name(Some("pointer"));

        let state = Rc::new(RefCell::new(VolumeSliderState {
            value: initial_pct.clamp(0.0, 150.0),
            muted: false,
            hovered: false,
            dragging: false,
            hover_t: 0.0,
            animating: false,
            theme: theme.clone(),
        }));

        let st_draw = Rc::clone(&state);
        area.set_draw_func(move |_, cr, w, h| {
            let st = st_draw.borrow();
            let th = &st.theme;
            let wf = w as f64;
            let hf = h as f64;
            if wf < 28.0 || hf < 12.0 {
                return;
            }

            let pad_x = 11.0;
            let track_w = (wf - pad_x * 2.0).max(1.0);
            let track_h = 6.5;
            let cy = hf / 2.0;
            let ty = cy - track_h / 2.0;
            let frac = (st.value / 150.0).clamp(0.0, 1.0);
            let unity_frac = 100.0 / 150.0;
            let unity_x = pad_x + unity_frac * track_w;
            let active_w = (frac * track_w).clamp(0.0, track_w);
            let thumb_x = pad_x + active_w;
            let is_boost = st.value > 100.5 && !st.muted;
            let ht = st.hover_t;
            let dark = th.is_dark();

            let (lo_r, lo_g, lo_b) = th.spec_low.cairo_f64();
            let (ac_r, ac_g, ac_b) = th.accent.cairo_f64();
            let (hi_r, hi_g, hi_b) = th.spec_high.cairo_f64();
            let (bd_r, bd_g, bd_b) = th.border.cairo_f64();
            let (mu_r, mu_g, mu_b) = th.text_muted.cairo_f64();
            let (sl_r, sl_g, sl_b) = th.spec_slot.cairo_f64();
            let (cb_r, cb_g, cb_b) = th.card_bg.cairo_f64();
            let (boost_r, boost_g, boost_b) = (0.96, 0.62, 0.04);

            // 1. Calibration ticks: 50%, Unity 100% (taller), 125%
            cr.set_line_width(1.0);
            for (mark, taller) in [(1.0 / 3.0, false), (unity_frac, true), (5.0 / 6.0, false)] {
                let mx = (pad_x + mark * track_w).round() + 0.5;
                if taller {
                    cr.set_source_rgba(ac_r, ac_g, ac_b, if dark { 0.65 } else { 0.72 });
                    cr.move_to(mx, ty + track_h + 1.5);
                    cr.line_to(mx, ty + track_h + 6.5);
                } else {
                    cr.set_source_rgba(mu_r, mu_g, mu_b, if dark { 0.28 } else { 0.35 });
                    cr.move_to(mx, ty + track_h + 2.5);
                    cr.line_to(mx, ty + track_h + 5.0);
                }
                let _ = cr.stroke();
            }

            // 2. Recessed Studio Pill Track
            cr.set_source_rgba(sl_r, sl_g, sl_b, if dark { 0.85 } else { 0.92 });
            rounded_rect(cr, pad_x, ty, track_w, track_h, track_h / 2.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(bd_r, bd_g, bd_b, if dark { 0.65 } else { 0.75 });
            cr.set_line_width(0.9);
            let _ = cr.stroke();

            // 3. Active Gradient Fill + Boost Zone >100% + Soft Neon Bloom
            if active_w > 1.5 {
                if !st.muted {
                    let aura = if is_boost {
                        (boost_r, boost_g, boost_b)
                    } else {
                        (ac_r, ac_g, ac_b)
                    };
                    cr.set_source_rgba(
                        aura.0,
                        aura.1,
                        aura.2,
                        (if dark { 0.20 } else { 0.13 }) + 0.12 * ht,
                    );
                    rounded_rect(
                        cr,
                        pad_x - 1.5,
                        ty - 2.5,
                        active_w + 3.0,
                        track_h + 5.0,
                        (track_h + 5.0) / 2.0,
                    );
                    let _ = cr.fill();

                    let grad = LinearGradient::new(pad_x, 0.0, pad_x + track_w, 0.0);
                    grad.add_color_stop_rgba(0.0, lo_r, lo_g, lo_b, 0.96);
                    grad.add_color_stop_rgba(0.45, ac_r, ac_g, ac_b, 1.0);
                    grad.add_color_stop_rgba(unity_frac, hi_r, hi_g, hi_b, 0.98);
                    grad.add_color_stop_rgba(1.0, boost_r, boost_g, boost_b, 1.0);
                    let _ = cr.set_source(&grad);
                } else {
                    cr.set_source_rgba(mu_r, mu_g, mu_b, 0.45);
                }
                rounded_rect(cr, pad_x, ty, active_w, track_h, track_h / 2.0);
                let _ = cr.fill();

                if !st.muted {
                    cr.set_source_rgba(1.0, 1.0, 1.0, if dark { 0.22 } else { 0.30 });
                    rounded_rect(cr, pad_x + 1.5, ty + 1.0, (active_w - 3.0).max(0.0), 1.6, 0.8);
                    let _ = cr.fill();
                }
            }

            // Unity 100% subtle tick across track
            cr.set_source_rgba(cb_r, cb_g, cb_b, 0.55);
            cr.set_line_width(1.1);
            cr.move_to(unity_x, ty + 1.0);
            cr.line_to(unity_x, ty + track_h - 1.0);
            let _ = cr.stroke();

            // 4. Precision Glowing Studio Fader Knob
            let outer_glow_r = 10.0 + 2.8 * ht;
            let glow_col = if st.muted {
                (mu_r, mu_g, mu_b)
            } else if is_boost {
                (boost_r, boost_g, boost_b)
            } else {
                (ac_r, ac_g, ac_b)
            };
            let halo = RadialGradient::new(thumb_x, cy, 2.0, thumb_x, cy, outer_glow_r);
            halo.add_color_stop_rgba(
                0.0,
                glow_col.0,
                glow_col.1,
                glow_col.2,
                (if dark { 0.34 } else { 0.22 }) + 0.24 * ht,
            );
            halo.add_color_stop_rgba(1.0, glow_col.0, glow_col.1, glow_col.2, 0.0);
            let _ = cr.set_source(&halo);
            cr.arc(thumb_x, cy, outer_glow_r, 0.0, 2.0 * PI);
            let _ = cr.fill();

            let knob_r = 6.2 + 1.2 * ht;
            if dark {
                cr.set_source_rgb(cb_r, cb_g, cb_b);
            } else {
                cr.set_source_rgb(1.0, 1.0, 1.0);
            }
            cr.arc(thumb_x, cy, knob_r, 0.0, 2.0 * PI);
            let _ = cr.fill_preserve();

            cr.set_source_rgba(
                glow_col.0,
                glow_col.1,
                glow_col.2,
                if st.muted { 0.65 } else { 0.95 },
            );
            cr.set_line_width(1.8 + 0.3 * ht);
            let _ = cr.stroke();

            cr.set_source_rgba(
                glow_col.0,
                glow_col.1,
                glow_col.2,
                if st.muted { 0.45 } else { 0.95 },
            );
            cr.arc(thumb_x, cy, 2.1 + 0.35 * ht, 0.0, 2.0 * PI);
            let _ = cr.fill();
        });

        let slider = Self { area, state };

        // Smooth hover animation controller
        let motion = EventControllerMotion::new();
        {
            let s = slider.clone();
            motion.connect_enter(move |_, _, _| {
                s.state.borrow_mut().hovered = true;
                s.start_anim();
            });
        }
        {
            let s = slider.clone();
            motion.connect_leave(move |_| {
                s.state.borrow_mut().hovered = false;
                s.start_anim();
            });
        }
        slider.area.add_controller(motion);

        slider
    }

    fn start_anim(&self) {
        if self.state.borrow().animating {
            return;
        }
        self.state.borrow_mut().animating = true;
        let st = Rc::clone(&self.state);
        let area = self.area.clone();
        glib::timeout_add_local(Duration::from_millis(16), move || {
            let mut s = st.borrow_mut();
            let target = if s.hovered || s.dragging { 1.0 } else { 0.0 };
            let diff = target - s.hover_t;
            if diff.abs() < 0.03 {
                s.hover_t = target;
                s.animating = false;
                drop(s);
                area.queue_draw();
                glib::ControlFlow::Break
            } else {
                s.hover_t += diff * 0.30;
                drop(s);
                area.queue_draw();
                glib::ControlFlow::Continue
            }
        });
    }

    pub fn widget(&self) -> &DrawingArea {
        &self.area
    }

    pub fn set_muted(&self, muted: bool) {
        self.state.borrow_mut().muted = muted;
        self.area.queue_draw();
    }

    pub fn set_value(&self, pct: f64) {
        self.state.borrow_mut().value = pct.clamp(0.0, 150.0);
        self.area.queue_draw();
    }

    pub fn set_theme(&self, theme: &Theme) {
        self.state.borrow_mut().theme = theme.clone();
        self.area.queue_draw();
    }

    pub fn on_change<F: Fn(i32) + 'static>(&self, cb: F) {
        let cb = Rc::new(cb);

        // 1. Click anywhere to set volume immediately (0..=150%)
        let click = GestureClick::new();
        {
            let st = Rc::clone(&self.state);
            let area_c = self.area.clone();
            let cb_c = Rc::clone(&cb);
            click.connect_pressed(move |_, _, x, _| {
                let w = area_c.width() as f64;
                if w > 22.0 {
                    let pct = (((x - 11.0) / (w - 22.0)).clamp(0.0, 1.0) * 150.0).round();
                    {
                        let mut s = st.borrow_mut();
                        s.value = pct;
                        s.muted = false;
                    }
                    area_c.queue_draw();
                    cb_c(pct as i32);
                }
            });
        }
        self.area.add_controller(click);

        // 2. Smooth live drag scrubbing
        let drag = GestureDrag::new();
        let drag_start_x = Rc::new(Cell::new(0.0_f64));
        {
            let s = self.clone();
            let start_x = Rc::clone(&drag_start_x);
            drag.connect_drag_begin(move |_, x, _| {
                s.state.borrow_mut().dragging = true;
                start_x.set(x);
                s.start_anim();
            });
        }
        {
            let st = Rc::clone(&self.state);
            let area_c = self.area.clone();
            let start_x = Rc::clone(&drag_start_x);
            let cb_c = Rc::clone(&cb);
            drag.connect_drag_update(move |_, offset_x, _| {
                let w = area_c.width() as f64;
                if w > 22.0 {
                    let x = start_x.get() + offset_x;
                    let pct = (((x - 11.0) / (w - 22.0)).clamp(0.0, 1.0) * 150.0).round();
                    let changed = {
                        let mut s = st.borrow_mut();
                        let prev = s.value as i32;
                        s.value = pct;
                        s.muted = false;
                        prev != pct as i32
                    };
                    area_c.queue_draw();
                    if changed {
                        cb_c(pct as i32);
                    }
                }
            });
        }
        {
            let s = self.clone();
            drag.connect_drag_end(move |_, _, _| {
                s.state.borrow_mut().dragging = false;
                s.start_anim();
            });
        }
        self.area.add_controller(drag);

        // 3. Mouse wheel scroll over slider (±5% per notch, 0..=150%)
        let scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        {
            let st = Rc::clone(&self.state);
            let area_c = self.area.clone();
            let cb_c = Rc::clone(&cb);
            scroll.connect_scroll(move |_, _, dy| {
                let delta = if dy < 0.0 { 5.0 } else { -5.0 };
                let new_pct = {
                    let mut s = st.borrow_mut();
                    let next = (s.value + delta).clamp(0.0, 150.0).round();
                    s.value = next;
                    s.muted = false;
                    next as i32
                };
                area_c.queue_draw();
                cb_c(new_pct);
                glib::Propagation::Stop
            });
        }
        self.area.add_controller(scroll);
    }
}
