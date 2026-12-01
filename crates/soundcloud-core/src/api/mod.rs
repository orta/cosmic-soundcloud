// SPDX-License-Identifier: MPL-2.0

mod client;
mod types;

pub use client::{ApiError, FAIRPLAY_LICENSE_URL, SoundCloudClient};
pub use types::{Album, Media, Playlist, Stream, Track, TrackUser, Transcoding, TranscodingFormat, User};
