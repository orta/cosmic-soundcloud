// SPDX-License-Identifier: MPL-2.0

//! Linux desktop integration for playback. The audio engine itself lives in
//! `soundcloud_core::audio`, shared with the macOS app.

pub mod system_volume;
mod webview_player;

pub use webview_player::open_in_browser;
