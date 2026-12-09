//! Recording with the computer's own encoders, no `ffmpeg` program needed: H.264 by Fabric Media's
//! `fabric_system_codecs` (Media Foundation on Windows, VideoToolbox on macOS, FFmpeg 9's libavcodec on Linux, on the
//! GPU where it can), its soundtrack as AAC, both written to an MP4 by `fabric_mp4`, its index first (`faststart`) so
//! it plays as it downloads. Frames come in the video's colours (NV12) only, so `Live` recordings, as players make.
//! Faryn, 2026-12-09: Steam's builds don't ship ffmpeg, so players without it couldn't record.

use fabric_mp4::{AudioTrack, Colour, Mp4Writer, VideoTrack};
use fabric_system_codecs::{AudioSettings, Packet, VideoEncoder, VideoSettings};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A live recording's bit rate, as ffmpeg's on the GPU (`LIVE_BITRATE`).
const LIVE_BIT_RATE: u32 = 40_000_000;
/// The soundtrack's AAC bit rate.
const SOUND_BIT_RATE: u32 = 192_000;
/// Seconds from one key frame to the next, at most.
const KEY_SECONDS: f64 = 2.0;

/// A soundtrack: interleaved samples (from -1 to 1) at `sample_rate`.
pub struct Soundtrack<'a> {
    pub samples: &'a [f32],
    pub sample_rate: u32,
    pub channels: u16,
}

/// A recording being encoded by the computer's own encoder: started with [`SystemEncoder::start`], given frames with
/// [`SystemEncoder::write`], ended with [`SystemEncoder::finish`].
pub struct SystemEncoder {
    encoder: VideoEncoder,
    /// The file (taken to finish it).
    mp4: Option<Mp4Writer>,
    path: PathBuf,
    /// The video's track, once its parameter sets are known (with its first frame), and the frames before.
    track: Option<usize>,
    held: Vec<Packet>,
    /// Frames given, and each one's length in the track's time scale.
    frames: i64,
    duration: u32,
}

impl SystemEncoder {
    /// Starts encoding NV12 frames of `size` (each side even) at `fps` to `path`. The error says why it can't (no
    /// encoder here: what to install).
    pub fn start(path: &Path, size: [u32; 2], fps: f64) -> Result<SystemEncoder, String> {
        // (The rate as a fraction over 1000, so 59.94 is kept)
        let (fps_num, fps_den) = ((fps * 1000.0).round() as u32, 1000);
        let settings = VideoSettings { width: size[0], height: size[1], fps_num, fps_den, bit_rate: LIVE_BIT_RATE, key_interval: (fps * KEY_SECONDS).round().max(1.0) as u32 };
        let encoder = VideoEncoder::new(settings).map_err(|e| e.to_string())?;
        let mp4 = Mp4Writer::create(path).map_err(|e| format!("The recording couldn't be written to {}: {e}", path.display()))?;
        Ok(SystemEncoder { encoder, mp4: Some(mp4), path: path.to_path_buf(), track: None, held: Vec::new(), frames: 0, duration: fps_den })
    }

    /// Which encoder it is, for logs ("Media Foundation: …", "VideoToolbox", "FFmpeg: VAAPI").
    pub fn name(&self) -> &str {
        self.encoder.name()
    }

    /// One frame (NV12, packed: `size` as started with), shown for one frame of the video.
    pub fn write(&mut self, nv12: &[u8]) -> Result<(), String> {
        let packets = self.encoder.encode(nv12, self.frames).map_err(|e| e.to_string())?;
        self.frames += 1;
        self.keep(packets)
    }

    /// Frames encoded: into the video's track, which is made once the encoder has said its parameter sets.
    fn keep(&mut self, packets: Vec<Packet>) -> Result<(), String> {
        self.held.extend(packets);
        let mp4 = self.mp4.as_mut().ok_or("The recording has ended.")?;
        if self.track.is_none() {
            let Some(avcc) = self.encoder.config() else { return Ok(()) };
            let s = *self.encoder.settings();
            self.track = Some(mp4.add_video(VideoTrack { width: s.width, height: s.height, timescale: s.fps_num, avcc, colour: Some(Colour::BT709) }));
        }
        let Some(track) = self.track else { return Ok(()) };
        for packet in self.held.drain(..) {
            mp4.write(track, &packet.data, self.duration, packet.key).map_err(|e| format!("The recording couldn't be written: {e}"))?;
        }
        Ok(())
    }

    /// Ends the recording, with `sound` as its soundtrack: the frames still held written, the sound encoded, the
    /// file's index written first. The error says what failed (the file is then removed).
    pub fn finish(mut self, sound: Option<Soundtrack>) -> Result<(), String> {
        let result = self.end(sound);
        if result.is_err() {
            let _ = std::fs::remove_file(&self.path);
        }
        result
    }

    fn end(&mut self, sound: Option<Soundtrack>) -> Result<(), String> {
        let rest = self.encoder.finish().map_err(|e| e.to_string())?;
        self.keep(rest)?;
        if self.track.is_none() {
            return Err(String::from("The encoder gave no frames."));
        }
        if let Some(sound) = sound.filter(|s| !s.samples.is_empty()) {
            // (A soundtrack that can't be encoded leaves the video without it, rather than without the video)
            match fabric_system_codecs::encode_aac(&AudioSettings { sample_rate: sound.sample_rate, channels: sound.channels, bit_rate: SOUND_BIT_RATE }, sound.samples) {
                Ok(aac) => {
                    let mp4 = self.mp4.as_mut().ok_or("The recording has ended.")?;
                    let track = mp4.add_audio(AudioTrack { sample_rate: aac.sample_rate, channels: aac.channels, config: aac.config, priming: aac.priming, bit_rate: SOUND_BIT_RATE });
                    for packet in &aac.packets {
                        mp4.write(track, packet, aac.frame_length, true).map_err(|e| format!("The soundtrack couldn't be written: {e}"))?;
                    }
                }
                Err(e) => eprintln!("Recording: the soundtrack couldn't be encoded: {e}"),
            }
        }
        let mp4 = self.mp4.take().ok_or("The recording has ended.")?;
        mp4.finish(true).map_err(|e| format!("The recording couldn't be finished: {e}"))
    }
}

/// Whether this computer can record with its own encoder: one tried once, on a small picture, and let go.
pub fn system_encoder_works() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        let settings = VideoSettings { width: 256, height: 256, fps_num: 60, fps_den: 1, bit_rate: 4_000_000, key_interval: 60 };
        VideoEncoder::new(settings).is_ok()
    })
}
