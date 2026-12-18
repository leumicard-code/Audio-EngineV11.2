# 🎧 Audio Engine V10.2 — GTK4 Player
### Built from scratch. 32-bit float engine. Modern GTK4 interface. with Adwaita.
<img width="666" height="931" alt="889" src="https://github.com/user-attachments/assets/63bcfab3-29bc-4d88-8fe3-1214c95e3f29" />
<img width="666" height="931" alt="AA44" src="https://github.com/user-attachments/assets/ddf43307-bb31-470a-9f3d-a5e0bc91d242" />
-----------------------------------------------------------------------------------------------------------------------------------------------------
<img width="678" height="1077" alt="image" src="https://github.com/user-attachments/assets/d61d94b4-e030-411e-90f5-7942679411c4" />
<img width="678" height="1077" alt="image" src="https://github.com/user-attachments/assets/c619fef9-0fa5-4770-8f65-207c085085ae" />


> Not just another player. A full studio.
> Real F32LE engine, 10-Band EQ, Transparent Limiter, Live 1024-Bin Spectrum, and 6 skins.
> Hand-built — Rust + GStreamer + GTK4.

---

## ✨ The New Interface — What You See On Screen

### 🎛️ One Window, Everything In Place

```
┌────────────────────────────────────────────┐
│ File | Playback | DSP | View | Help        │
├────────────────────────────────────────────┤
│ 🎵 Track Name — Artist                     │
│ ▓▓▓▓▓▓▓▓▓░░░░░░░░  01:23 / 03:45          │
│ [⏮] [▶] [⏭]  🔊 ━━━━━━  [🔀] [🔁]         │
├────────────────────────────────────────────┤
│ 🎚️ Live Spectrum Studio — 64-Band Log RTA │
│ ▂▅▇▃▆▂▅▇▃▆▂▅▇▃▆▂▅▇▃▆▂▅▇▃▆              │
│ 🌊 Waterfall Spectrogram                   │
├────────────────────────────────────────────┤
│ 🎛️ Audio Controller                        │
│ EQ 10-Band | PUNCH | WIDE | REV | HEADROOM │
├────────────────────────────────────────────┤
│ 📂 Playlist & Media Library — 78 Tracks    │
│ 01  FLAC  Track Name ...                   │
│ 02  MP3   Track Name ...                   │
└────────────────────────────────────────────┘
```

* **Top:** Full menu — File, Playback, DSP, View, Help
* **Middle:** Live Spectrum + Waterfall — you see the music, not just hear it
* **Bottom:** EQ + Playlist with `FLAC` / `MP3` / `FLAC 96kHz` badges
* **Everything symmetric, everything one unified unit.** No popups, no clutter.

---

## 🔊 The Engine — Audio Engine V10.2

### Why It Is One Of The Best In The World

| What | How It Works Here |
|---|---|
| **32-bit Float** | Full `F32LE` chain from start to finish. No 16-bit conversion in the middle. Clean, studio-grade sound |
| **10-Band EQ** | Real GStreamer frequencies: `29, 59, 119, 237, 474, 947, 1889, 3770, 7523, 15011 Hz` |
| **Smart Auto-Headroom** | Boost EQ by +6dB? Pre-Gain drops automatically by -6dB. Never reaches clipping |
| **Transparent Limiter** | `rglimiter` fully OFF up to 100%. Engages only when you really need it — above 100% or without Headroom. Does not squash drums, does not kill punch |
| **Mid/Side Stereo** | Real matrix `<<1.0, -0.35>, <-0.35, 1.0>>`. At 0.0 it is bit-perfect. At 1.0 it opens the stage by 2.08x |
| **Soft-Knee Punch** | Gentle `audiodynamic` compressor, ratio 0.65, with +1.15dB make-up. Gives body to the kick without breaking it |
| **Freeverb** | Subtle acoustic room ambience. `0.0` = fully dry, `1.0` = concert hall |
| **Spectrum** | 1024 bins, -75dB floor, placed before master volume — the graph shows the real music, not the speaker volume |
| **TPDF Dithering** | At the end of the chain, with noise shaping. No quantization noise when going back to 16-bit |
| **Live StreamInfo** | Auto-detects Codec, Sample Rate, Bitrate. Shows badge: `FLAC 96kHz` / `MP3 320k • 44.1kHz` |

### Signal Chain

```
filesrc
  → decodebin
  → queue (2.0s buffer — isolates disk I/O from DSP)
  → audioconvert
  → capsfilter F32LE
  → audioresample (quality 10 = max, Sinc)
  → pre_gain (Auto-Headroom)
  → equalizer-10bands
  → studio_punch (Soft-Knee)
  → stereo_widener (Mid/Side)
  → room_reverb (Freeverb)
  → balance (audiopanorama)
  → spectrum (1024 bins)
  → master_volume
  → limiter (rglimiter — only when needed)
  → convert_out (TPDF)
  → autoaudiosink
```

> Video / embedded cover art in the file? Goes to `fakesink`. Never disturbs the audio.

---

## 🎨 6 Skins — Each One Has Its Own Character

A skin changes only colors. **Never changes size, never changes structure.** Everything stays symmetric.

| Skin | Best For... |
|---|---|
| **🩶 Pioneer Silver** | Classic, clean, like vintage hardware |
| **💚 Emerald** | Spaceship, futuristic, glowing green |
| **🌃 Cyberpunk Neon** | Studio, blue-purple with live spectrum |
| **💜 Violet** | Elegant for the night, calm purple |
| **🌑 Tokyo Night** | Dark, modern, easiest on the eyes at night |
| **❤️ Red-Black** | Powerful, aggressive, like a power amp |

---

## 🎚️ Presets — 6 Studio Curves

| Preset | What It Does |
|---|---|
| **Flat (Normal)** | `0.0` on all bands. Fully clean |
| **Warm Vintage** | Warm bass, soft highs. Like a good old record |
| **Modern Clean** | Clean, balanced, with a little air on top |
| **Bass Boosted** | Strong bass. `+6.8dB` at 29Hz |
| **Vocal Enhancer** | Brings vocals forward. Cuts a little bass, boosts mids |
| **Club Master** | For the club. Deep bass + sparkling highs |

---

## 🛠️ Tech Stack

* **Rust** — The engine, the DSP, everything
* **GStreamer** — `F32LE`, `equalizer-10bands`, `audiodynamic`, `freeverb`, `rglimiter`, `spectrum`
* **GTK4** — The interface. **No Adwaita.** Custom design, custom CSS
* **Pango / Cairo** — Sharp text rendering
* **Vulkan Shaders** — Spectrum, glow, waterfall

> If Linux Mint were not afraid — they would write with GTK4 like I do.

---

## 🚀 Installation

```bash
# Requirements
# Rust + GTK4 + GStreamer + gst-plugins-good

cargo build --release
./target/release/audio_engine_v10
```

### GStreamer Dependencies

```bash
sudo apt install libgstreamer1.0-dev \
  gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-base \
  gstreamer1.0-plugins-bad
```

---

## ⌨️ Keyboard Shortcuts

| Key | Action |
|---|---|
| `Space` | Play / Pause |
| `→` / `←` | Seek forward / backward |
| `↑` / `↓` | Volume |
| `N` | Next track |
| `P` | Previous track |
| `S` | Shuffle |
| `R` | Repeat |

---

## 📁 Project Structure

```
audio_engine_v10/
├── src/
│   ├── audio.rs        — Engine: F32LE, EQ, Limiter, Spectrum
│   ├── main.rs         — GTK4 UI
│   ├── theme.rs        — 6 skins
│   ├── playlist.rs     — Playlist + StreamInfo
│   └── shaders.rs      — Vulkan: Spectrum, Glow, Waterfall
├── Cargo.toml
└── README.md
```

---

## 💬 Why Did I Build This?

Because every player in the store looks the same.
Because no player gave me truly clean 32-bit float sound.
Because I wanted a player where I understand every single line.
Because I wanted a player that is beautiful, fast, lightweight — no ads, no tracking, no 500MB.

**So I built it myself.**

---

## 👤 Built By

**Shay Kadosh**
*Audio Engine V10.2 — Built from scratch, line by line.*

> Programming is not FUN. It's a headache. But when it works in terminal perfectly, without bugs — it's a good engine.

---

### 📝 License

Open source for personal use. If you use the engine — give credit.
