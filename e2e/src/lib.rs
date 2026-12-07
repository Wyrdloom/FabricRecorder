//! Fabric Recorder's end-to-end tests, in `tests/`: what the crate's own tests check against a stand-in for ffmpeg,
//! checked against the `ffmpeg` on this computer. They need ffmpeg (with libx264 and libwebp) and fail where it's
//! missing. They run on a developer's computer (`PowerShell/Publish.ps1`), never in CI; `cargo test` leaves them out
//! (they aren't a default member of the workspace), and `cargo test -p fabric_recorder_e2e` runs them.
