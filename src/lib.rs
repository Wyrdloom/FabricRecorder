//! Video recording for Fabric apps (Faryn's gameplay recordings, Task Proxy's website loops): frames of raw pixels
//! piped to `ffmpeg`, which encodes them, with live frames placed on a steady clock, a soundtrack added after, and a
//! still of the last frame. How frames are captured stays each app's own (Faryn's render thread, Task Proxy's
//! offscreen renderer); this takes them from there.
//!
//! - [`ffmpeg_args`] says how a recording is encoded ([`Encode`]): H.264 on the GPU (VAAPI) or with x264, its colours
//!   converted to and labeled limited-range BT.709 (as browsers read video right); lossless RGB for a master; or a
//!   web loop scaled to a width, as Task Proxy's site shows them. Frames may come already in a video's colours
//!   ([`Pixels::Nv12`], converted on the app's GPU), and are then only encoded.
//! - [`Encoder`] runs `ffmpeg` and takes frames; [`SystemEncoder`] encodes them with the computer's own encoder
//!   instead, no ffmpeg needed (a live recording's NV12 frames: [`system_encoder_works`] says whether it can here).
//! - [`place_frame`] places a live frame on the video's clock, so render jitter neither skips nor doubles frames.
//! - [`mux_args`] puts a soundtrack with the video; [`poster`] writes a still.

mod system;

pub use system::{Soundtrack, SystemEncoder, system_encoder_works};

use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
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

/// How a frame's pixels are laid out: four bytes each, red first or blue first (the fourth is alpha, or nothing); or
/// already in a video's colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixels {
    Rgba,
    Bgra,
    /// NV12: limited-range BT.709 Y′CbCr, a byte of lightness a pixel, then a half-size plane of blue and red
    /// differences side by side (1.5 bytes a pixel), each side even. Faryn, 2026-12-09: read back as RGB, a frame was
    /// 4 bytes a pixel to copy, pipe and upload again, which held ffmpeg under 60 frames a second while the game ran,
    /// and recordings froze; converted on the game's GPU, ffmpeg only encodes them. Not for `Lossless` (RGB).
    Nv12,
}

impl Pixels {
    /// A frame's bytes at `size` (for a size past what memory holds, a count no frame matches).
    pub fn frame_bytes(self, size: [u32; 2]) -> usize {
        let pixels = (size[0] as usize).saturating_mul(size[1] as usize);
        if self == Pixels::Nv12 { pixels.saturating_mul(3) / 2 } else { pixels.saturating_mul(4) }
    }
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
/// Frames already in a video's colours ([`Pixels::Nv12`]) labeled as what they are, so nothing converts them again.
const NV12_LABEL: &str = "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";
/// How a recording's colours are labeled: limited-range BT.709.
pub const VIDEO_COLOR: [&str; 8] = ["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"];

/// A file's path as ffmpeg must be given it: `file:` first, or a name such as `loop:1.mp4` is read as a protocol
/// (`concat:`, `pipe:` and `http:` among them) and one starting with `-` as an option.
pub fn file_arg(path: &str) -> String {
    format!("file:{path}")
}

fn strings(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// The threads a lossless master's x264 encodes on: half the computer's, at least 3. Faryn, 2026-12-09: on 3, x264's
/// lossless RGB took about 1.6 cores at 60 frames a second at 2340x1316 and couldn't keep up while the game and
/// anything else ran, and the recording froze; Erik chose more threads.
pub fn lossless_threads() -> usize {
    std::thread::available_parallelism().map_or(3, |n| n.get() / 2).max(3)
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
    let path = &file_arg(path);
    // (Lossless: the alpha byte read as padding, so x264 takes the frames as they come, unconverted: half its CPU
    // time went on converting them)
    let input = match (video.pixels, lossless) {
        (Pixels::Bgra, false) => "bgra",
        (Pixels::Rgba, false) => "rgba",
        (Pixels::Bgra, true) => "bgr0",
        (Pixels::Rgba, true) => "rgb0",
        (Pixels::Nv12, _) => "nv12",
    };
    // (Frames in a video's colours: labeled so, then scaled for the web or only encoded)
    let nv12 = video.pixels == Pixels::Nv12;
    let crop = if nv12 { format!("{crop},{NV12_LABEL}") } else { crop };
    let mut a = strings(&["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", input, "-s", &format!("{w}x{h}"), "-r", &video.fps.to_string(), "-i", "-"]);
    match video.encode {
        Encode::Lossless => {
            // Labeled as what it is (full range, the RGB matrix), on half the computer's threads
            let threads = lossless_threads().to_string();
            a.extend(strings(&["-vf", &crop, "-c:v", "libx264rgb", "-preset", "ultrafast", "-qp", "0", "-threads", &threads, "-pix_fmt", "bgr0", "-colorspace", "rgb", "-color_range", "pc", "-movflags", "+faststart", path]));
            return a;
        }
        Encode::Web { width, crf } => {
            // (Even, as yuv420p needs: x264 refuses an odd width)
            let width = (width & !1).max(2);
            a.extend(strings(&["-vf", &format!("{crop},scale={width}:-2:flags=lanczos:out_color_matrix=bt709:out_range=tv,format=yuv420p,{X264_LABEL}"), "-c:v", "libx264", "-preset", "slow", "-crf", &crf.to_string(), "-an"]));
        }
        Encode::Live | Encode::Offline => {
            let fine = video.encode == Encode::Offline;
            let quality = if fine { "16" } else { "20" };
            if vaapi {
                let convert = "scale_vaapi=format=nv12:out_range=limited:out_color_matrix=bt709:out_color_primaries=bt709:out_color_transfer=bt709";
                let filters = if nv12 { format!("{crop},hwupload") } else { format!("{crop},{VAAPI_LABEL},hwupload,{convert}") };
                a.extend(strings(&["-vaapi_device", VAAPI_DEVICE, "-vf", &filters, "-c:v", "h264_vaapi"]));
                // (Live: a bitrate, as a steady quality filled the disk, 180 Mbit/s for voxel grass at 1440p)
                if fine {
                    a.extend(strings(&["-qp", quality]));
                } else {
                    a.extend(strings(&["-rc_mode", "VBR", "-b:v", LIVE_BITRATE, "-maxrate", LIVE_MAXRATE]));
                }
            } else {
                let filters = if nv12 { format!("{crop},format=yuv420p") } else { format!("{crop},scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,{X264_LABEL}") };
                a.extend(strings(&["-vf", &filters, "-c:v", "libx264", "-preset", if fine { "medium" } else { "veryfast" }, "-crf", quality]));
            }
        }
    }
    a.extend(strings(&VIDEO_COLOR));
    a.extend(strings(&["-movflags", "+faststart", path]));
    a
}

/// The ffmpeg arguments that put `video` and `audio` together into `out`: the video copied as it is, the sound
/// encoded as AAC, or as FLAC when `lossless` (a master's). (`-nostdin`: run from a terminal, ffmpeg otherwise reads
/// its keys as commands, and run in the background, is stopped by the terminal until it's brought forward)
pub fn mux_args(video: &str, audio: &str, out: &str, lossless: bool) -> Vec<String> {
    let sound: &[&str] = if lossless { &["-c:a", "flac"] } else { &["-c:a", "aac", "-b:a", "160k"] };
    let (video, audio, out) = (&file_arg(video), &file_arg(audio), &file_arg(out));
    let mut a = strings(&["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", video, "-i", audio, "-map", "0:v", "-map", "1:a", "-c:v", "copy"]);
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

/// How `ffmpeg` is run: the program itself ([`System`]), or a stand-in in tests, which then need no ffmpeg.
trait Programs {
    /// Starts ffmpeg with `args`, its input piped to it and its output let go (its errors shown).
    fn start(&self, args: &[String]) -> std::io::Result<Box<dyn Process>>;
    /// Runs ffmpeg with `args`, with no input and its output and errors let go: whether it ended well.
    fn succeeds(&self, args: &[String]) -> bool;
}

/// A program started: its input, until it's taken, and its end.
trait Process: Send + Sync {
    /// Its input, piped to it; None once taken.
    fn input(&mut self) -> Option<Box<dyn Write + Send + Sync>>;
    /// Waits for it to end: whether it ended well.
    fn wait(&mut self) -> bool;
    /// Stops it, and waits for it to end.
    fn kill(&mut self);
    /// Removes a file it was writing, which isn't whole.
    fn remove(&mut self, path: &Path);
}

/// The `ffmpeg` on this computer's PATH. (On Windows, with no console window of its own: started by an app with no
/// console, one would open for each run)
fn ffmpeg() -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// The `ffmpeg` on this computer's PATH.
struct System;

impl Programs for System {
    fn start(&self, args: &[String]) -> std::io::Result<Box<dyn Process>> {
        let child = ffmpeg().args(args).stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
        Ok(Box::new(child))
    }

    fn succeeds(&self, args: &[String]) -> bool {
        // (No input: left the app's own, a terminal's, ffmpeg would read its keys, and be stopped run in the background)
        ffmpeg().args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }
}

impl Process for Child {
    fn input(&mut self) -> Option<Box<dyn Write + Send + Sync>> {
        self.stdin.take().map(|stdin| Box::new(stdin) as Box<dyn Write + Send + Sync>)
    }

    fn wait(&mut self) -> bool {
        Child::wait(self).is_ok_and(|status| status.success())
    }

    fn kill(&mut self) {
        let _ = Child::kill(self);
        let _ = Child::wait(self);
    }

    fn remove(&mut self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Whether ffmpeg run by `programs` encodes on the GPU (VAAPI): tried on a frame the size of `VAAPI_PROBE`.
fn vaapi_probe(programs: &dyn Programs) -> bool {
    programs.succeeds(&strings(&["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", &format!("color=black:s={VAAPI_PROBE}:d=0.1"), "-vaapi_device", VAAPI_DEVICE, "-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi", "-f", "null", "-"]))
}

/// Whether ffmpeg can encode H.264 on the GPU here (VAAPI): tried once, on a frame the size of `VAAPI_PROBE`
/// (Faryn, 2026-11-30: tried at 64x64, smaller than encoders take, it always failed, and every recording was encoded
/// on the CPU).
pub fn vaapi_works() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| vaapi_probe(&System))
}

/// `ffmpeg` encoding a recording: started with [`Encoder::start`], given frames with [`Encoder::write`], ended with
/// [`Encoder::finish`]. A recording that doesn't end whole (ffmpeg failed, or the encoder was dropped unfinished)
/// leaves no file.
pub struct Encoder {
    process: Box<dyn Process>,
    stdin: Option<Box<dyn Write + Send + Sync>>,
    frame_bytes: usize,
    /// The file ffmpeg writes.
    output: std::path::PathBuf,
    /// Whether ffmpeg has been waited for (by `finish`, or when dropped).
    ended: bool,
}

impl Encoder {
    /// Starts encoding `video` to `path`: on the GPU when it's `Live` or `Offline` and `gpu` and ffmpeg can there.
    pub fn start(path: &Path, video: Video, gpu: bool) -> Result<Encoder, String> {
        Encoder::start_with(&System, path, video, gpu && matches!(video.encode, Encode::Live | Encode::Offline) && vaapi_works())
    }

    /// Starts encoding `video` to `path` with `programs`, on the GPU when `vaapi`.
    fn start_with(programs: &dyn Programs, path: &Path, video: Video, vaapi: bool) -> Result<Encoder, String> {
        if video.size.iter().any(|side| *side < 2) {
            return Err(format!("A video {}x{} is too small to encode: each side needs 2 pixels or more.", video.size[0], video.size[1]));
        }
        if !(video.fps.is_finite() && video.fps > 0.0) {
            return Err(format!("A video can't be {} frames a second.", video.fps));
        }
        if video.pixels == Pixels::Nv12 && (video.encode == Encode::Lossless || video.size.iter().any(|side| side % 2 == 1)) {
            return Err(format!("Frames in a video's colours (NV12) need even sides and a lossy encoding: {}x{}, {:?}.", video.size[0], video.size[1], video.encode));
        }
        let args = ffmpeg_args(&path.to_string_lossy(), video, vaapi);
        let mut process = programs.start(&args).map_err(|err| format!("ffmpeg couldn't run: {err}"))?;
        let stdin = process.input().ok_or("ffmpeg took no input")?;
        Ok(Encoder { process, stdin: Some(stdin), frame_bytes: video.pixels.frame_bytes(video.size), output: path.to_path_buf(), ended: false })
    }

    /// One frame (four bytes a pixel, rows top first, as `Video::pixels` says), shown for one frame of the video.
    pub fn write(&mut self, frame: &[u8]) -> Result<(), String> {
        if frame.len() != self.frame_bytes {
            return Err(format!("A frame of {} bytes, where {} were expected.", frame.len(), self.frame_bytes));
        }
        let stdin = self.stdin.as_mut().ok_or("The recording has ended.")?;
        stdin.write_all(frame).map_err(|err| format!("ffmpeg stopped taking frames: {err}"))
    }

    /// Ends the recording: true when ffmpeg wrote the file whole; else what it wrote is removed.
    pub fn finish(mut self) -> bool {
        drop(self.stdin.take());
        self.ended = true;
        let whole = self.process.wait();
        if !whole {
            self.process.remove(&self.output);
        }
        whole
    }
}

/// An encoder dropped unfinished (a write failed and its caller gave up, or it panicked) stops its ffmpeg, waits for
/// it (or it stays behind as a zombie until the app ends) and removes what it wrote: let finish, ffmpeg would write a
/// file of the frames so far that plays as if it were the whole recording.
impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.ended {
            self.ended = true;
            self.process.kill();
            drop(self.stdin.take());
            self.process.remove(&self.output);
        }
    }
}

/// The ffmpeg arguments that write a frame (RGBA, `size`) to `path` as a WebP still at `width`, quality 85.
fn poster_args(size: [u32; 2], width: u32, path: &Path) -> Vec<String> {
    strings(&["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{}x{}", size[0], size[1]), "-i", "-", "-frames:v", "1", "-vf", &format!("scale={width}:-2:flags=lanczos"), "-c:v", "libwebp", "-quality", "85", &file_arg(&path.to_string_lossy())])
}

/// Writes `frame` (RGBA, `size`) to `path` as a WebP still at `width` (its height in step) and quality 85: a video's
/// poster. True when it was written.
pub fn poster(frame: &[u8], size: [u32; 2], width: u32, path: &Path) -> bool {
    poster_with(&System, frame, size, width, path)
}

fn poster_with(programs: &dyn Programs, frame: &[u8], size: [u32; 2], width: u32, path: &Path) -> bool {
    // (A frame short of its size would be taken as no frame, and ffmpeg can end well having written nothing)
    if frame.len() as u64 != u64::from(size[0]) * u64::from(size[1]) * 4 {
        return false;
    }
    let Ok(mut process) = programs.start(&poster_args(size, width, path)) else { return false };
    let wrote = process.input().is_some_and(|mut stdin| stdin.write_all(frame).is_ok());
    process.wait() && wrote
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
        assert_eq!(value(&master, "-threads"), Some(lossless_threads().to_string().as_str()));
        assert!(lossless_threads() >= 3);
        let web = ffmpeg_args("loop.mp4", Video { size: [1440, 900], pixels: Pixels::Rgba, fps: 30.0, encode: Encode::Web { width: 1280, crf: 24 } }, true);
        assert_eq!((value(&web, "-pix_fmt"), value(&web, "-r"), value(&web, "-c:v"), value(&web, "-crf"), value(&web, "-preset")), (Some("rgba"), Some("30"), Some("libx264"), Some("24"), Some("slow")));
        assert!(value(&web, "-vf").unwrap().contains("scale=1280:-2"));
        assert!(web.contains(&String::from("-an")));
        assert_eq!(web.last().map(String::as_str), Some("file:loop.mp4"));
        let mux = mux_args("v.mp4", "a.wav", "out.mp4", false);
        assert_eq!((value(&mux, "-c:v"), value(&mux, "-c:a")), (Some("copy"), Some("aac")));
        assert_eq!(value(&mux_args("v.mp4", "a.wav", "out.mp4", true), "-c:a"), Some("flac"));
    }

    /// Frames already in a video's colours go in as NV12, labeled limited-range BT.709, and are only uploaded to the
    /// GPU's encoder (no `scale_vaapi`) or handed to x264 as 4:2:0, or scaled for the web from what they are; the
    /// encoder, its rate and the file's labels as for RGB frames. Odd sides or a lossless master are refused.
    #[test]
    fn frames_in_a_videos_colours_are_only_encoded() {
        let video = |encode| Video { size: [2340, 1316], pixels: Pixels::Nv12, fps: 60.0, encode };
        let label = "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";
        let gpu = ffmpeg_args("out.mp4", video(Encode::Live), true);
        assert_eq!((value(&gpu, "-pix_fmt"), value(&gpu, "-c:v"), value(&gpu, "-b:v")), (Some("nv12"), Some("h264_vaapi"), Some("40M")));
        assert_eq!(value(&gpu, "-vf"), Some(format!("crop=2340:1316:0:0,{label},hwupload").as_str()));
        let cpu = ffmpeg_args("out.mp4", video(Encode::Offline), false);
        assert_eq!((value(&cpu, "-c:v"), value(&cpu, "-crf"), value(&cpu, "-vf")), (Some("libx264"), Some("16"), Some(format!("crop=2340:1316:0:0,{label},format=yuv420p").as_str())));
        let web = ffmpeg_args("loop.mp4", video(Encode::Web { width: 1280, crf: 24 }), false);
        assert!(value(&web, "-vf").unwrap().starts_with(&format!("crop=2340:1316:0:0,{label},scale=1280:-2")), "{web:?}");
        for args in [&gpu, &cpu, &web] {
            assert_eq!(value(args, "-color_range"), Some("tv"));
        }
        assert_eq!(Pixels::Nv12.frame_bytes([4, 2]), 12);
        let ffmpeg = Ffmpeg::default();
        let mut encoder = Encoder::start_with(&ffmpeg, Path::new("a.mp4"), Video { size: [4, 2], ..video(Encode::Live) }, false).unwrap();
        encoder.write(&[16; 12]).unwrap();
        assert_eq!(encoder.write(&[16; 32]), Err(String::from("A frame of 32 bytes, where 12 were expected.")));
        assert!(encoder.finish());
        assert!(Encoder::start_with(&ffmpeg, Path::new("a.mp4"), Video { size: [5, 2], ..video(Encode::Live) }, false).is_err(), "odd");
        assert!(Encoder::start_with(&ffmpeg, Path::new("a.mp4"), video(Encode::Lossless), false).is_err(), "lossless");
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

    /// A stand-in for ffmpeg: it records each run's arguments and what it was given, and ends as told (well, or
    /// not); it can refuse to start, or stop taking input partway.
    /// Each run's arguments, and what it was given.
    type Runs = Vec<(Vec<String>, Vec<u8>)>;

    #[derive(Clone, Default)]
    struct Ffmpeg {
        runs: std::sync::Arc<std::sync::Mutex<Runs>>,
        fails: bool,
        missing: bool,
        takes: Option<usize>,
        waited: std::sync::Arc<std::sync::Mutex<usize>>,
        killed: std::sync::Arc<std::sync::Mutex<usize>>,
        removed: std::sync::Arc<std::sync::Mutex<Vec<std::path::PathBuf>>>,
    }

    struct Run {
        ffmpeg: Ffmpeg,
        at: usize,
        input_taken: bool,
    }

    /// What a stand-in run is given: kept with its arguments, up to as much as it takes.
    struct Input(Run);

    impl Write for Input {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let mut runs = self.0.ffmpeg.runs.lock().unwrap();
            let given = &mut runs[self.0.at].1;
            let room = self.0.ffmpeg.takes.map_or(usize::MAX, |most| most.saturating_sub(given.len()));
            if room == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Broken pipe"));
            }
            let taken = bytes.len().min(room);
            given.extend_from_slice(&bytes[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Process for Run {
        fn input(&mut self) -> Option<Box<dyn Write + Send + Sync>> {
            if std::mem::replace(&mut self.input_taken, true) {
                return None;
            }
            Some(Box::new(Input(Run { ffmpeg: self.ffmpeg.clone(), at: self.at, input_taken: true })))
        }

        fn wait(&mut self) -> bool {
            *self.ffmpeg.waited.lock().unwrap() += 1;
            !self.ffmpeg.fails
        }

        fn kill(&mut self) {
            *self.ffmpeg.killed.lock().unwrap() += 1;
        }

        fn remove(&mut self, path: &Path) {
            self.ffmpeg.removed.lock().unwrap().push(path.to_path_buf());
        }
    }

    impl Programs for Ffmpeg {
        fn start(&self, args: &[String]) -> std::io::Result<Box<dyn Process>> {
            if self.missing {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "No such file or directory"));
            }
            let mut runs = self.runs.lock().unwrap();
            runs.push((args.to_vec(), Vec::new()));
            Ok(Box::new(Run { ffmpeg: self.clone(), at: runs.len() - 1, input_taken: false }))
        }

        fn succeeds(&self, args: &[String]) -> bool {
            self.runs.lock().unwrap().push((args.to_vec(), Vec::new()));
            !self.fails && !self.missing
        }
    }

    impl Ffmpeg {
        fn runs(&self) -> Runs {
            self.runs.lock().unwrap().clone()
        }

        fn removed(&self) -> Vec<std::path::PathBuf> {
            self.removed.lock().unwrap().clone()
        }
    }

    /// Frames given are piped to ffmpeg whole, in order, run with the recording's arguments; a frame of the wrong size
    /// is refused; the recording is whole when ffmpeg ends well. A poster is the frame piped to its own run.
    #[test]
    fn frames_given_are_written_as_a_video_and_a_poster() {
        let ffmpeg = Ffmpeg::default();
        let video = Video { size: [64, 48], pixels: Pixels::Rgba, fps: 30.0, encode: Encode::Web { width: 64, crf: 30 } };
        let mut encoder = Encoder::start_with(&ffmpeg, Path::new("out/loop.mp4"), video, false).unwrap();
        let frames: Vec<Vec<u8>> = (0..10).map(|n| vec![n as u8 * 20; 64 * 48 * 4]).collect();
        for frame in &frames {
            encoder.write(frame).unwrap();
        }
        assert_eq!(encoder.write(&[0; 3]), Err(String::from("A frame of 3 bytes, where 12288 were expected.")));
        assert!(encoder.finish());
        assert!(poster_with(&ffmpeg, &frames[9], [64, 48], 32, Path::new("out/loop.webp")));
        let runs = ffmpeg.runs();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].0, ffmpeg_args("out/loop.mp4", video, false));
        assert!(runs[0].1 == frames.concat(), "every frame, whole and in order");
        assert_eq!(runs[1].0, poster_args([64, 48], 32, Path::new("out/loop.webp")));
        assert_eq!((value(&runs[1].0, "-c:v"), value(&runs[1].0, "-vf"), runs[1].0.last().map(String::as_str)), (Some("libwebp"), Some("scale=32:-2:flags=lanczos"), Some("file:out/loop.webp")));
        assert!(runs[1].1 == frames[9]);
    }

    /// ffmpeg that isn't there, stops taking frames, or ends badly: each is said, and nothing's taken for whole.
    #[test]
    fn an_ffmpeg_that_fails_is_said() {
        let video = Video { size: [2, 2], pixels: Pixels::Bgra, fps: 30.0, encode: Encode::Live };
        let missing = Ffmpeg { missing: true, ..Ffmpeg::default() };
        assert_eq!(Encoder::start_with(&missing, Path::new("a.mp4"), video, false).err(), Some(String::from("ffmpeg couldn't run: No such file or directory")));
        assert!(!poster_with(&missing, &[0; 16], [2, 2], 2, Path::new("a.webp")));
        let stops = Ffmpeg { takes: Some(20), ..Ffmpeg::default() };
        let mut encoder = Encoder::start_with(&stops, Path::new("a.mp4"), video, true).unwrap();
        assert_eq!(value(&stops.runs()[0].0, "-c:v"), Some("h264_vaapi"), "on the GPU when asked");
        encoder.write(&[1; 16]).unwrap();
        assert_eq!(encoder.write(&[2; 16]), Err(String::from("ffmpeg stopped taking frames: Broken pipe")));
        assert!(!poster_with(&stops, &[0; 21], [2, 2], 2, Path::new("a.webp")), "a poster not all taken isn't written");
        let fails = Ffmpeg { fails: true, ..Ffmpeg::default() };
        let encoder = Encoder::start_with(&fails, Path::new("a.mp4"), video, false).unwrap();
        assert!(!encoder.finish());
        assert!(!poster_with(&fails, &[0; 16], [2, 2], 2, Path::new("a.webp")));
    }

    /// Names ffmpeg would read as a protocol or an option are given as files; an odd web width is made even; a video
    /// too small to crop is refused; a poster's frame of the wrong size is never sent; an encoder dropped unfinished
    /// still waits for its ffmpeg, once.
    #[test]
    fn what_ffmpeg_would_misread_is_never_asked_of_it() {
        let web = Video { size: [64, 48], pixels: Pixels::Rgba, fps: 30.0, encode: Encode::Web { width: 1279, crf: 24 } };
        let args = ffmpeg_args("loop:1.mp4", web, false);
        assert_eq!(args.last().map(String::as_str), Some("file:loop:1.mp4"));
        assert!(value(&args, "-vf").unwrap().contains("scale=1278:-2"), "{:?}", value(&args, "-vf"));
        let mux = mux_args("-v.mp4", "concat:a|b", "out.mp4", false);
        let inputs: Vec<&str> = mux.windows(2).filter(|w| w[0] == "-i").map(|w| w[1].as_str()).collect();
        assert_eq!((inputs, mux.last().map(String::as_str)), (vec!["file:-v.mp4", "file:concat:a|b"], Some("file:out.mp4")));
        let ffmpeg = Ffmpeg::default();
        let tiny = Video { size: [1, 48], ..web };
        assert!(Encoder::start_with(&ffmpeg, Path::new("a.mp4"), tiny, false).err().unwrap().contains("too small"));
        assert!(!poster_with(&ffmpeg, &[0; 15], [2, 2], 2, Path::new("a.webp")));
        assert!(ffmpeg.runs().is_empty(), "neither started ffmpeg");
        assert!(Encoder::start_with(&ffmpeg, Path::new("a.mp4"), web, false).unwrap().finish());
        assert_eq!((*ffmpeg.waited.lock().unwrap(), *ffmpeg.killed.lock().unwrap()), (1, 0), "finished: waited for once, not stopped when dropped");
        assert!(ffmpeg.removed().is_empty(), "a whole recording is kept");
    }

    /// An encoder dropped unfinished stops its ffmpeg (which, let finish, would write the frames so far as a file that
    /// plays as if whole) and removes what it wrote; one whose ffmpeg ends badly removes what it wrote too.
    #[test]
    fn a_recording_not_ended_whole_leaves_no_file() {
        let video = Video { size: [2, 2], pixels: Pixels::Rgba, fps: 30.0, encode: Encode::Live };
        let ffmpeg = Ffmpeg::default();
        let mut encoder = Encoder::start_with(&ffmpeg, Path::new("out/dropped.mp4"), video, false).unwrap();
        encoder.write(&[0; 16]).unwrap();
        drop(encoder);
        assert_eq!((*ffmpeg.killed.lock().unwrap(), *ffmpeg.waited.lock().unwrap()), (1, 0), "stopped, not let finish");
        assert_eq!(ffmpeg.removed(), vec![std::path::PathBuf::from("out/dropped.mp4")]);
        let fails = Ffmpeg { fails: true, ..Ffmpeg::default() };
        assert!(!Encoder::start_with(&fails, Path::new("out/failed.mp4"), video, false).unwrap().finish());
        assert_eq!(fails.removed(), vec![std::path::PathBuf::from("out/failed.mp4")]);
    }

    /// ffmpeg run with no input piped to it is told not to read the terminal (it read keys as commands, and run in
    /// the background, was stopped until brought forward).
    #[test]
    fn ffmpeg_run_without_frames_never_reads_the_terminal() {
        let ffmpeg = Ffmpeg::default();
        vaapi_probe(&ffmpeg);
        assert!(ffmpeg.runs()[0].0.contains(&String::from("-nostdin")), "the GPU probe");
        assert!(mux_args("v.mp4", "a.wav", "out.mp4", false).contains(&String::from("-nostdin")), "a soundtrack added");
    }

    /// A frame rate that isn't a number of frames a second is refused before ffmpeg starts; a frame size past what
    /// memory holds gives a count no frame matches, not an overflow.
    #[test]
    fn a_video_that_cant_be_is_refused() {
        let ffmpeg = Ffmpeg::default();
        for fps in [0.0, -30.0, f64::NAN, f64::INFINITY] {
            let video = Video { size: [2, 2], pixels: Pixels::Rgba, fps, encode: Encode::Live };
            assert!(Encoder::start_with(&ffmpeg, Path::new("a.mp4"), video, false).err().unwrap().contains("frames a second"), "{fps}");
        }
        assert!(ffmpeg.runs().is_empty());
        assert_eq!(Pixels::Rgba.frame_bytes([u32::MAX, u32::MAX]), usize::MAX);
        assert_eq!(Pixels::Nv12.frame_bytes([u32::MAX, u32::MAX]), usize::MAX / 2);
    }

    /// The GPU encoder is tried with ffmpeg on a frame of `VAAPI_PROBE` on the VAAPI device; it works when that run
    /// ends well.
    #[test]
    fn the_gpu_encoder_is_tried_on_the_vaapi_device() {
        let ffmpeg = Ffmpeg::default();
        assert!(vaapi_probe(&ffmpeg));
        let args = &ffmpeg.runs()[0].0;
        assert_eq!((value(args, "-i"), value(args, "-vaapi_device"), value(args, "-c:v")), (Some("color=black:s=256x256:d=0.1"), Some(VAAPI_DEVICE), Some("h264_vaapi")));
        assert!(!vaapi_probe(&Ffmpeg { fails: true, ..Ffmpeg::default() }));
        assert!(!vaapi_probe(&Ffmpeg { missing: true, ..Ffmpeg::default() }));
    }
}
