// SPDX-License-Identifier: MPL-2.0

//! Platform-independent core shared by the COSMIC (Linux) and SwiftUI (macOS) front-ends.
//!
//! - [`api`]: SoundCloud api-v2 client and response types
//! - [`audio`]: the audio engine (rodio output, HLS download, disk cache, DRM detection)
//! - [`playback`]: the play queue and a controller that drives the audio engine from it
//! - [`rocksky`]: Rocksky (Last.fm-compatible) scrobbling
//! - [`albums`]: album de-duplication for artist pages
//! - [`claude`]: music recommendations from Claude, through the Claude Code CLI
//! - [`matching`]: finding a recommended track, album or artist on SoundCloud
//!
//! Nothing in here knows about a UI toolkit, config storage or credential storage;
//! front-ends own those.

pub mod albums;
pub mod api;
pub mod audio;
pub mod claude;
pub mod matching;
pub mod playback;
pub mod rocksky;
