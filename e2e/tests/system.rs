//! A recording written by this computer's own encoder (`SystemEncoder`), no ffmpeg program used to write it: every
//! frame and its soundtrack, which ffmpeg then reads without a word. It needs an encoder (on Linux, FFmpeg 9's
//! libavcodec) and ffmpeg to check it, and fails without them: an end-to-end test, run only on a developer's computer.

use fabric_recorder::{Soundtrack, SystemEncoder, system_encoder_works};

#[test]
fn a_recording_is_written_by_the_computers_own_encoder() {
    assert!(system_encoder_works());
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("a_recording_is_written_by_the_computers_own_encoder");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("recording.mp4");
    let (w, h) = (320usize, 180usize);
    let mut encoder = SystemEncoder::start(&path, [w as u32, h as u32], 60.0).unwrap_or_else(|e| panic!("{e}"));
    eprintln!("Encoding with {}", encoder.name());
    for n in 0..120 {
        let mut frame = vec![(30 + n) as u8; w * h];
        frame.resize(w * h * 3 / 2, 128);
        encoder.write(&frame).unwrap();
    }
    assert!(encoder.write(&[0; 3]).is_err(), "a frame of the wrong size");
    let samples: Vec<f32> = (0..96_000).map(|i| 0.25 * ((i / 2) as f32 * 0.05).sin()).collect();
    encoder.finish(Some(Soundtrack { samples: &samples, sample_rate: 48_000, channels: 2 })).unwrap();
    let probe = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-show_entries", "stream=codec_name,nb_read_frames,width,height,color_range,color_primaries", "-of", "csv=p=0"])
        .arg(&path)
        .output()
        .expect("ffprobe, to check it");
    let said = String::from_utf8_lossy(&probe.stdout);
    assert!(probe.status.success() && probe.stderr.is_empty(), "{}", String::from_utf8_lossy(&probe.stderr));
    assert!(said.lines().any(|l| l.starts_with("h264,320,180,tv,bt709,120")), "{said}");
    assert!(said.lines().any(|l| l.starts_with("aac,")), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}
