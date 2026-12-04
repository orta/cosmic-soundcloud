// SPDX-License-Identifier: MPL-2.0

mod client;
mod session;
#[cfg(test)]
pub(crate) mod test_server;
mod types;

pub use client::{ApiError, FAIRPLAY_LICENSE_URL, SoundCloudClient};
pub use types::{Album, Media, Playlist, Stream, Track, TrackUser, Transcoding, TranscodingFormat, User};
pub use session::{SessionListener, SessionTokens, TOKEN_URL};
