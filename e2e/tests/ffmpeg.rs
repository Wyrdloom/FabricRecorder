//! Recordings and posters written by this computer's ffmpeg. It needs ffmpeg, and fails without it: an end-to-end
//! test, run only on a developer's computer.

use fabric_recorder::{Encode, Encoder, Pixels, Video, poster};

/// Frames given are written as a short recording, and one as a poster.
#[test]
fn frames_given_are_written_as_a_video_and_a_poster() {
    // (Cargo's folder for integration tests' files, in the target folder)
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("frames_given_are_written_as_a_video_and_a_poster");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let video = Video { size: [64, 48], pixels: Pixels::Rgba, fps: 30.0, encode: Encode::Web { width: 64, crf: 30 } };
    let mut encoder = Encoder::start(&dir.join("loop.mp4"), video, false).unwrap_or_else(|e| panic!("{e}"));
    let frame = vec![200u8; 64 * 48 * 4];
    for _ in 0..10 {
        encoder.write(&frame).unwrap();
    }
    assert!(encoder.write(&[0; 3]).is_err(), "a frame of the wrong size");
    assert!(encoder.finish(), "ffmpeg wrote the recording");
    assert!(std::fs::metadata(dir.join("loop.mp4")).unwrap().len() > 0);
    assert!(poster(&frame, [64, 48], 32, &dir.join("loop.webp")), "ffmpeg wrote the poster");
    assert!(std::fs::metadata(dir.join("loop.webp")).unwrap().len() > 0);
}
