// SPDX-License-Identifier: MPL-2.0

//! Browser fallback for DRM-protected content
//!
//! Some tracks (often label uploads) are only streamed with DRM: FairPlay, Widevine or
//! PlayReady. Those need a licensed CDM (Content Decryption Module), which only browsers
//! like Chrome, Edge, Firefox and Safari ship. When DRM content is detected, we open the
//! track in the user's default browser.

/// Open a SoundCloud track URL in the default browser
pub fn open_in_browser(track_url: &str) -> Result<(), String> {
    open::that(track_url).map_err(|e| format!("Failed to open browser: {e}"))
}
