//! Video recording for Fabric apps (Faryn's gameplay recordings, Task Proxy's website loops): frames of raw pixels
//! piped to `ffmpeg`, which encodes them, with live frames placed on a steady clock, a soundtrack added after, and a
//! still of the last frame. How frames are captured stays each app's own (Faryn's render thread, Task Proxy's
//! offscreen renderer); this takes them from there.
//!
//! - [`ffmpeg_args`] says how a recording is encoded ([`Encode`]): H.264 on the GPU (VAAPI) or with x264, its colours
//!   converted to and labeled limited-range BT.709 (as browsers read video right); lossless RGB for a master; or a
//!   web loop scaled to a width, as Task Proxy's site shows them.
//! - [`Encoder`] runs `ffmpeg` and takes frames.
//! - [`place_frame`] places a live frame on the video's clock, so render jitter neither skips nor doubles frames.
//! - [`mux_args`] puts a soundtrack with the video; [`poster`] writes a still.

use std::io::Write;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;

/// How a recording's video is encoded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encode {
    /// Played live and kept as delivered video: H.264 at 40 Mbit/s on the GPU, or x264 at a steady quality 20, colours
    /// at half resolution (4:2:0), as every delivered video has them.
    Live,
    /// A master: lossless RGB at full colour resolution (x264's lossless RGB, its fastest preset), to be exported.
    Lossless,
    /// Every frame kept, at a steady high quality (16): offline renders, such as a music video.
    Offline,
    /// A short loop for a website: x264 at quality `crf`, its slow preset, scaled to `width` (its height in step).
    Web { width: u32, crf: u8 },
}

/// How a frame's pixels are laid out: four bytes each, red first or blue first (the fourth is alpha, or nothing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixels {
    Rgba,
    Bgra,
}

/// What a recording is: its frames' size and layout, its frame rate, and how it's encoded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Video {
    pub size: [u32; 2],
    pub pixels: Pixels,
    pub fps: f64,
    pub encode: Encode,
}

const VAAPI_DEVICE: &str = "/dev/dri/renderD128";
/// A live recording's bitrate on the GPU encoder, and its most: about 300 MB a minute at 1440p, looking as a steady
/// quality 20 did at a quarter of the size (Faryn, 2026-11-30).
const LIVE_BITRATE: &str = "40M";
const LIVE_MAXRATE: &str = "60M";
/// The frame size the GPU encoder is tried at: within what every encoder takes (at least 128 a side, often 256).
pub const VAAPI_PROBE: &str = "256x256";
/// The GPU encoder's frames labeled BT.709 as they go up, so it converts only the matrix and the range.
const VAAPI_LABEL: &str = "setparams=color_primaries=bt709:color_trc=bt709";
/// x264's frames labeled limited-range BT.709 too (the output's flags alone left their primaries and transfer
/// unknown).
const X264_LABEL: &str = "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";
/// How a recording's colours are labeled: limited-range BT.709.
pub const VIDEO_COLOR: [&str; 8] = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"];

fn strings(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// The ffmpeg arguments for raw frames of `video` piped in, written to `path`: cropped to even sides (H.264 needs
/// them), on the GPU's encoder (`vaapi`, for `Live` and `Offline`) or x264, as `video.encode` says.
///
/// Colours (Faryn, 2026-12-01): frames come in as RGB, and left to itself ffmpeg labeled the GPU's video full range
/// with the RGB matrix, which browsers read as limited range, every shadow below level 16 black; so they're
/// converted to limited-range BT.709 and labeled so, before they go up to the GPU (as sRGB, the GPU converted their
/// curve to BT.709's, lifting the mid-tones).
pub fn ffmpeg_args(path: &str, video: Video, vaapi: bool) -> Vec<String> {
    let [w, h] = video.size;
    let crop = format!("crop={}:{}:0:0", w & !1, h & !1);
    let lossless = video.encode == Encode::Lossless;
    // (Lossless: the alpha byte read as padding, so x264 takes the frames as they come, unconverted: half its CPU
    // time went on converting them)
    let input = match (video.pixels, lossless) {
        (Pixels::Bgra, false) => "bgra",
        (Pixels::Rgba, false) => "rgba",
        (Pixels::Bgra, true) => "bgr0",
        (Pixels::Rgba, true) => "rgb0",
    };
    let mut a = strings(&["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", input, "-s", &format!("{w}x{h}"), "-r", &video.fps.to_string(), "-i", "-"]);
    match video.encode {
        Encode::Lossless => {
            // Labeled as what it is (full range, the RGB matrix); three threads leave a game its cores
            a.extend(strings(&["-vf", &crop, "-c:v", "libx264rgb", "-preset", "ultrafast", "-qp", "0", "-threads", "3", "-pix_fmt", "bgr0", "-colorspace", "rgb", "-color_range", "pc", "-movflags", "+faststart", path]));
            return a;
        }
        Encode::Web { width, crf } => {
            a.extend(strings(&["-vf", &format!("{crop},scale={width}:-2:flags=lanczos:out_color_matrix=bt709:out_range=tv,format=yuv420p,{X264_LABEL}"), "-c:v", "libx264", "-preset", "slow", "-crf", &crf.to_string(), "-an"]));
        }
        Encode::Live | Encode::Offline => {
            let fine = video.encode == Encode::Offline;
            let quality = if fine { "16" } else { "20" };
            if vaapi {
                let convert = "scale_vaapi=format=nv12:out_range=limited:out_color_matrix=bt709:out_color_primaries=bt709:out_color_transfer=bt709";
                a.extend(strings(&["-vaapi_device", VAAPI_DEVICE, "-vf", &format!("{crop},{VAAPI_LABEL},hwupload,{convert}"), "-c:v", "h264_vaapi"]));
                // (Live: a bitrate, as a steady quality filled the disk, 180 Mbit/s for voxel grass at 1440p)
                if fine {
                    a.extend(strings(&["-qp", quality]));
                } else {
                    a.extend(strings(&["-rc_mode", "VBR", "-b:v", LIVE_BITRATE, "-maxrate", LIVE_MAXRATE]));
                }
            } else {
                a.extend(strings(&["-vf", &format!("{crop},scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,{X264_LABEL}"), "-c:v", "libx264", "-preset", if fine { "medium" } else { "veryfast" }, "-crf", quality]));
            }
        }
    }
    a.extend(strings(&VIDEO_COLOR));
    a.extend(strings(&["-movflags", "+faststart", path]));
    a
}

/// The ffmpeg arguments that put `video` and `audio` together into `out`: the video copied as it is, the sound
/// encoded as AAC, or as FLAC when `lossless` (a master's).
pub fn mux_args(video: &str, audio: &str, out: &str, lossless: bool) -> Vec<String> {
    let sound: &[&str] = if lossless { &["-c:a", "flac"] } else { &["-c:a", "aac", "-b:a", "160k"] };
    let mut a = strings(&["-hide_banner", "-loglevel", "error", "-y", "-i", video, "-i", audio, "-map", "0:v", "-map", "1:a", "-c:v", "copy"]);
    a.extend(strings(sound));
    a.extend(strings(&["-movflags", "+faststart", out]));
    a
}

/// Where a frame captured `at` seconds into a live recording goes on a `fps` clock, `written` frames having been
/// written: None to leave it out (it came more than half a frame early: the app ran quicker than the video), else how
/// many times the frame before it is shown again first (a slow stretch: the whole frames gone by since its place),
/// then it. A frame up to a frame late still takes the next place, so small unevenness doesn't skip one and double
/// another (Faryn, 2026-11-30: the first gameplay video stuttered).
pub fn place_frame(at: f64, written: u64, fps: f64) -> Option<u64> {
    let slot = at * fps;
    let w = written as f64;
    if slot < w - 0.5 {
        return None;
    }
    Some((slot - w).floor().max(0.0) as u64)
}

/// Whether ffmpeg can encode H.264 on the GPU here (VAAPI): tried once, on a frame the size of `VAAPI_PROBE`
/// (Faryn, 2026-11-30: tried at 64x64, smaller than encoders take, it always failed, and every recording was encoded
/// on the CPU).
pub fn vaapi_works() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", &format!("color=black:s={VAAPI_PROBE}:d=0.1"), "-vaapi_device", VAAPI_DEVICE, "-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi", "-f", "null", "-"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// `ffmpeg` encoding a recording: started with [`Encoder::start`], given frames with [`Encoder::write`], ended with
/// [`Encoder::finish`].
pub struct Encoder {
    child: Child,
    stdin: Option<ChildStdin>,
    frame_bytes: usize,
}

impl Encoder {
    /// Starts encoding `video` to `path`: on the GPU when it's `Live` or `Offline` and `gpu` and ffmpeg can there.
    pub fn start(path: &Path, video: Video, gpu: bool) -> Result<Encoder, String> {
        let vaapi = gpu && matches!(video.encode, Encode::Live | Encode::Offline) && vaapi_works();
        let args = ffmpeg_args(&path.to_string_lossy(), video, vaapi);
        let mut child = Command::new("ffmpeg").args(&args).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().map_err(|err| format!("ffmpeg couldn't run: {err}"))?;
        let stdin = child.stdin.take().ok_or("ffmpeg took no input")?;
        Ok(Encoder { child, stdin: Some(stdin), frame_bytes: video.size[0] as usize * video.size[1] as usize * 4 })
    }

    /// One frame (four bytes a pixel, rows top first, as `Video::pixels` says), shown for one frame of the video.
    pub fn write(&mut self, frame: &[u8]) -> Result<(), String> {
        if frame.len() != self.frame_bytes {
            return Err(format!("A frame of {} bytes, where {} were expected.", frame.len(), self.frame_bytes));
        }
        let stdin = self.stdin.as_mut().ok_or("The recording has ended.")?;
        stdin.write_all(frame).map_err(|err| format!("ffmpeg stopped taking frames: {err}"))
    }

    /// Ends the recording: true when ffmpeg wrote the file whole.
    pub fn finish(mut self) -> bool {
        drop(self.stdin.take());
        self.child.wait().is_ok_and(|status| status.success())
    }
}

/// Writes `frame` (RGBA, `size`) to `path` as a WebP still at `width` (its height in step) and quality 85: a video's
/// poster. True when it was written.
pub fn poster(frame: &[u8], size: [u32; 2], width: u32, path: &Path) -> bool {
    let args = strings(&["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{}x{}", size[0], size[1]), "-i", "-", "-frames:v", "1", "-vf", &format!("scale={width}:-2:flags=lanczos"), "-c:v", "libwebp", "-quality", "85", &path.to_string_lossy()]);
    let Ok(mut child) = Command::new("ffmpeg").args(&args).stdin(Stdio::piped()).stdout(Stdio::null()).spawn() else { return false };
    let wrote = child.stdin.take().is_some_and(|mut stdin| stdin.write_all(frame).is_ok());
    child.wait().is_ok_and(|s| s.success()) && wrote
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.windows(2).find(|w| w[0] == flag).map(|w| w[1].as_str())
    }

    #[test]
    fn each_encoding_is_asked_of_ffmpeg_as_it_should_be() {
        let video = |encode| Video { size: [1441, 901], pixels: Pixels::Bgra, fps: 60.0, encode };
        let live = ffmpeg_args("out.mp4", video(Encode::Live), false);
        assert_eq!((value(&live, "-pix_fmt"), value(&live, "-s"), value(&live, "-c:v"), value(&live, "-crf")), (Some("bgra"), Some("1441x901"), Some("libx264"), Some("20")));
        assert!(value(&live, "-vf").unwrap().starts_with("crop=1440:900:0:0,"), "even sides");
        assert_eq!(value(&live, "-color_range"), Some("tv"));
        let gpu = ffmpeg_args("out.mp4", video(Encode::Live), true);
        assert_eq!((value(&gpu, "-c:v"), value(&gpu, "-b:v")), (Some("h264_vaapi"), Some("40M")));
        assert_eq!(value(&ffmpeg_args("out.mp4", video(Encode::Offline), true), "-qp"), Some("16"));
        let master = ffmpeg_args("out.mkv", video(Encode::Lossless), false);
        assert_eq!((value(&master, "-pix_fmt"), value(&master, "-qp"), value(&master, "-c:v")), (Some("bgr0"), Some("0"), Some("libx264rgb")));
        let web = ffmpeg_args("loop.mp4", Video { size: [1440, 900], pixels: Pixels::Rgba, fps: 30.0, encode: Encode::Web { width: 1280, crf: 24 } }, true);
        assert_eq!((value(&web, "-pix_fmt"), value(&web, "-r"), value(&web, "-c:v"), value(&web, "-crf"), value(&web, "-preset")), (Some("rgba"), Some("30"), Some("libx264"), Some("24"), Some("slow")));
        assert!(value(&web, "-vf").unwrap().contains("scale=1280:-2"));
        assert!(web.contains(&String::from("-an")));
        assert_eq!(web.last().map(String::as_str), Some("loop.mp4"));
        let mux = mux_args("v.mp4", "a.wav", "out.mp4", false);
        assert_eq!((value(&mux, "-c:v"), value(&mux, "-c:a")), (Some("copy"), Some("aac")));
        assert_eq!(value(&mux_args("v.mp4", "a.wav", "out.mp4", true), "-c:a"), Some("flac"));
    }

    /// The GPU encoder is tried at a size every encoder takes (at 64x64 AMD's refused it, and every recording fell
    /// back to the CPU).
    #[test]
    fn the_gpu_encoder_is_tried_at_a_size_it_takes() {
        let side: Vec<u32> = VAAPI_PROBE.split('x').map(|v| v.parse().unwrap()).collect();
        assert!(side.iter().all(|s| (256..=1024).contains(s)), "{VAAPI_PROBE}");
    }

    #[test]
    fn live_frames_keep_the_videos_clock() {
        // On time, a little late, a little early: each takes its place
        assert_eq!(place_frame(0.0, 0, 60.0), Some(0));
        assert_eq!(place_frame(1.4 / 60.0, 1, 60.0), Some(0));
        assert_eq!(place_frame(1.6 / 60.0, 2, 60.0), Some(0));
        // More than half a frame early: left out
        assert_eq!(place_frame(1.0 / 60.0, 2, 60.0), None);
        // A slow stretch: the frame before shown again for the frames gone by
        assert_eq!(place_frame(5.0 / 60.0, 2, 60.0), Some(3));
    }

    /// ffmpeg, where it's installed, writes a short recording and a poster from frames given.
    #[test]
    fn frames_given_are_written_as_a_video_and_a_poster() {
        if Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("fabric-recorder-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = Video { size: [64, 48], pixels: Pixels::Rgba, fps: 30.0, encode: Encode::Web { width: 64, crf: 30 } };
        let mut encoder = Encoder::start(&dir.join("loop.mp4"), video, false).unwrap();
        let frame = vec![200u8; 64 * 48 * 4];
        for _ in 0..10 {
            encoder.write(&frame).unwrap();
        }
        assert!(encoder.write(&[0; 3]).is_err(), "a frame of the wrong size");
        assert!(encoder.finish());
        assert!(std::fs::metadata(dir.join("loop.mp4")).unwrap().len() > 0);
        assert!(poster(&frame, [64, 48], 32, &dir.join("loop.webp")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
