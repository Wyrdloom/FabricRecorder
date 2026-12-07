# Fabric Recorder

Video recording for Fabric apps (Faryn's gameplay recordings, Task Proxy's website loops): frames of raw pixels piped
to `ffmpeg`, paced on a steady clock, with a soundtrack added after and a still of the last frame. Its docs are a
[Task Proxy](https://www.taskproxy.com) page: [Fabric Recorder](.taskproxy/pages/9f4e5871-3587-4b70-b9c7-35c04a92689e.md), and
[Publish](.taskproxy/pages/25948db5-258f-43f9-9c75-added5a22ac6.md) for putting it on crates.io (`PowerShell/Publish.ps1` runs
before each commit).

The crate's own tests need nothing installed (ffmpeg is a stand-in in them), and `cargo test` runs only those. The end-to-end tests in `e2e/` (the `fabric_recorder_e2e` crate, never published) record with this computer's ffmpeg and fail where it's missing; they run on a developer's computer (`PowerShell/Publish.ps1` runs them, or `cargo test -p fabric_recorder_e2e`), never in CI.

Licensed under the MIT license or the Apache License 2.0, at your option.
