// SPDX-License-Identifier: MPL-2.0

use super::{cache, hls};
use reqwest::Client;
use rodio::cpal::BufferSize;
use rodio::{Decoder, DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink, Player, Source};
use std::io::Cursor;
use stream_download::storage::temp::TempStorageProvider;
use stream_download::{Settings, StreamDownload};
use tokio::sync::mpsc;

const AUDIO_THREAD_NAME: &str = "soundcloud-audio";

/// Open the default audio output.
///
/// rodio asks for a fixed ~50ms buffer (2048 frames at 44.1kHz), which some devices reject:
/// AirPlay and Sonos speakers on macOS only accept up to 1024. Its own fallback skips every
/// macOS device, so on failure retry the default device and let the OS pick the buffer size.
fn open_output() -> Result<MixerDeviceSink, DeviceSinkError> {
    DeviceSinkBuilder::open_default_sink().or_else(|original| {
        DeviceSinkBuilder::from_default_device()
            .and_then(|builder| builder.with_buffer_size(BufferSize::Default).open_stream())
            .map_err(|retry| {
                eprintln!("Audio output retry with the OS buffer size failed: {}", error_chain(&retry));
                original
            })
    })
}

/// An error and its causes, e.g. "Error opening the stream with the OS: Buffer size 2048
/// is not in the supported range 14..=1024".
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// Commands sent to the audio player thread
#[derive(Debug, Clone)]
pub enum AudioCommand {
    /// Play audio from a stream URL, with optional track ID for cache lookup
    Play {
        track_id: Option<u64>,
        stream_url: String,
        permalink_url: Option<String>,
        /// Set for FairPlay streams, for players that can license them (AVPlayer on
        /// macOS). The built-in engine can't, and is never sent one.
        license_token: Option<String>,
    },
    /// Preload audio data for a track into the disk cache without playing
    Preload {
        track_id: u64,
        stream_url: String,
    },
    /// Pause playback
    Pause,
    /// Resume playback
    Resume,
    /// Stop playback completely
    Stop,
    /// Set volume (0.0 to 1.0)
    SetVolume(f32),
}

/// Events emitted by the audio player
#[derive(Debug, Clone)]
pub enum AudioEvent {
    /// Player is ready
    Ready,
    /// Started playing
    Playing,
    /// Playback paused
    Paused,
    /// Playback stopped
    Stopped,
    /// Track finished playing
    Finished,
    /// Buffering state changed
    Buffering(bool),
    /// Error occurred
    Error(String),
    /// DRM-protected content detected - includes track URL for browser fallback
    DrmProtected { drm_type: String, track_url: String },
    /// Playback position update (elapsed seconds)
    Position(f32),
    /// Preloading complete for the given track ID
    PreloadComplete(u64),
}

/// Audio player that runs in a background thread
pub struct AudioPlayer {
    /// The audio output device - must be kept alive for playback
    output: MixerDeviceSink,
    /// Playback queue for the current track
    sink: Option<Player>,
    volume: f32,
    event_tx: mpsc::Sender<AudioEvent>,
    http_client: Client,
    /// Time when playback started (for position tracking)
    playback_start: Option<std::time::Instant>,
    /// Accumulated time from before pause (for accurate position after pause/resume)
    accumulated_time: f32,
    /// Whether currently paused
    is_paused: bool,
}

impl AudioPlayer {
    /// Spawn the audio player in a background thread
    /// Returns channels for sending commands and receiving events
    pub fn spawn() -> (mpsc::Sender<AudioCommand>, mpsc::Receiver<AudioEvent>) {
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<AudioCommand>(32);
        let (evt_tx, evt_rx) = mpsc::channel::<AudioEvent>(32);

        let thread = std::thread::Builder::new().name(AUDIO_THREAD_NAME.to_string());
        let spawned = thread.spawn(move || {
            // Report panics on this thread to the UI. The hook is process-wide, so ignore
            // other threads' panics, and use try_send: blocking_send panics when called
            // from inside a Tokio runtime, which would turn any panic into an abort.
            let evt_tx_panic = evt_tx.clone();
            let orig_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if std::thread::current().name() == Some(AUDIO_THREAD_NAME) {
                    eprintln!("Audio thread panic: {info}");
                    let _ = evt_tx_panic.try_send(AudioEvent::Error(format!("Audio thread panic: {info}")));
                }
                orig_hook(info);
            }));

            // Open the default audio output - must be kept alive
            let mut output = match open_output() {
                Ok(s) => s,
                Err(e) => {
                    let _ = evt_tx.blocking_send(AudioEvent::Error(format!(
                        "Failed to create audio output: {}",
                        error_chain(&e)
                    )));
                    return;
                }
            };
            output.log_on_drop(false);

            let mut player = AudioPlayer {
                output,
                sink: None,
                volume: 0.8,
                event_tx: evt_tx.clone(),
                http_client: Client::new(),
                playback_start: None,
                accumulated_time: 0.0,
                is_paused: false,
            };

            // Signal ready
            let _ = evt_tx.blocking_send(AudioEvent::Ready);

            // Create a tokio runtime for this thread
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            // Process commands and monitor playback completion
            rt.block_on(async {
                let mut check_interval = tokio::time::interval(std::time::Duration::from_millis(500));
                let mut was_playing = false;

                loop {
                    tokio::select! {
                        cmd = cmd_rx.recv() => {
                            match cmd {
                                Some(AudioCommand::Play { track_id, stream_url, permalink_url, .. }) => {
                                    player.play_url(track_id, &stream_url, permalink_url.as_deref()).await;
                                    was_playing = true;
                                }
                                Some(AudioCommand::Preload { track_id, stream_url }) => {
                                    player.preload(track_id, &stream_url).await;
                                }
                                Some(AudioCommand::Pause) => {
                                    player.pause().await;
                                }
                                Some(AudioCommand::Resume) => {
                                    player.resume().await;
                                }
                                Some(AudioCommand::Stop) => {
                                    player.stop().await;
                                    was_playing = false;
                                }
                                Some(AudioCommand::SetVolume(vol)) => {
                                    player.set_volume(vol);
                                }
                                None => break, // Channel closed
                            }
                        }
                        _ = check_interval.tick() => {
                            // Check if playback finished
                            if was_playing
                                && let Some(sink) = &player.sink
                                && sink.empty()
                            {
                                eprintln!("Track finished playing");
                                was_playing = false;
                                player.playback_start = None;
                                player.accumulated_time = 0.0;
                                let _ = player.event_tx.send(AudioEvent::Finished).await;
                            }

                            // Emit position update if playing
                            if was_playing && !player.is_paused {
                                if let Some(start) = player.playback_start {
                                    let elapsed = start.elapsed().as_secs_f32() + player.accumulated_time;
                                    let _ = player.event_tx.send(AudioEvent::Position(elapsed)).await;
                                }
                            }
                        }
                    }
                }
            });
        });
        if let Err(e) = spawned {
            // The event sender went down with the closure, so callers see a closed channel
            eprintln!("Failed to start the audio thread: {e}");
        }

        (cmd_tx, evt_rx)
    }

    async fn play_url(&mut self, track_id: Option<u64>, url: &str, permalink_url: Option<&str>) {
        // Stop any existing playback
        self.stop().await;

        eprintln!("play_url: {}...", &url[..url.len().min(80)]);

        // Check if we have cached audio data for this track
        if let Some(id) = track_id
            && cache::has_cached(id)
        {
            eprintln!("  -> Found cached audio for track {id}, playing from cache");
            if let Some(data) = cache::read_cached(id) {
                self.play_from_data(data).await;
                // Clean up cache file after loading into player
                cache::remove_cached(id);
                return;
            }
            eprintln!("  -> Cache read failed, falling back to download");
        }

        let _ = self.event_tx.send(AudioEvent::Buffering(true)).await;

        // Check if this is an HLS stream (m3u8)
        if url.contains(".m3u8") {
            eprintln!("  -> HLS stream detected");
            self.play_hls(url, permalink_url).await;
            return;
        }

        eprintln!("  -> Progressive stream, downloading...");

        // Regular progressive stream
        let url = match url.parse::<reqwest::Url>() {
            Ok(u) => u,
            Err(e) => {
                let _ = self
                    .event_tx
                    .send(AudioEvent::Error(format!("Invalid URL: {e}")))
                    .await;
                return;
            }
        };

        // Create streaming download
        let stream = match StreamDownload::new_http(
            url,
            TempStorageProvider::default(),
            Settings::default(),
        )
        .await
        {
            Ok(s) => {
                eprintln!("  -> Stream download started");
                s
            }
            Err(e) => {
                eprintln!("  -> Stream download FAILED: {e}");
                let _ = self
                    .event_tx
                    .send(AudioEvent::Error(format!("Failed to stream: {e}")))
                    .await;
                let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;
                return;
            }
        };

        let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;

        // Decode audio
        eprintln!("  -> Decoding audio...");
        let source = match Decoder::new(stream) {
            Ok(s) => {
                eprintln!("  -> Decoder created successfully");
                s
            }
            Err(e) => {
                eprintln!("  -> Decode FAILED: {e}");
                let _ = self
                    .event_tx
                    .send(AudioEvent::Error(format!("Failed to decode: {e}")))
                    .await;
                return;
            }
        };

        eprintln!("  -> Playing!");
        self.start_playback(source).await;
    }

    /// Play audio from in-memory data (downloaded HLS segments or a cached track)
    async fn play_from_data(&mut self, data: Vec<u8>) {
        let _ = self.event_tx.send(AudioEvent::Buffering(true)).await;

        // SoundCloud's AAC HLS is fragmented MP4, which symphonia can only read from a
        // seekable source when it also knows the byte length (rodio 0.19 omitted it and
        // panicked).
        let byte_len = data.len() as u64;
        let decoded = Decoder::builder()
            .with_data(Cursor::new(data))
            .with_byte_len(byte_len)
            .with_seekable(true)
            .build();

        let source = match decoded {
            Ok(s) => s,
            Err(e) => {
                eprintln!("  -> Decode in-memory audio FAILED: {e}");
                let _ = self
                    .event_tx
                    .send(AudioEvent::Error(format!("Failed to decode audio: {e}")))
                    .await;
                let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;
                return;
            }
        };

        let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;

        eprintln!("  -> Playing from memory!");
        self.start_playback(source).await;
    }

    /// Start playing a decoded source on a fresh player and begin position tracking
    async fn start_playback<S: Source + Send + 'static>(&mut self, source: S) {
        let sink = Player::connect_new(self.output.mixer());
        sink.set_volume(self.volume);
        sink.append(source);
        self.sink = Some(sink);
        self.playback_start = Some(std::time::Instant::now());
        self.accumulated_time = 0.0;
        self.is_paused = false;
        let _ = self.event_tx.send(AudioEvent::Playing).await;
    }

    /// Preload audio data for a track into the disk cache without playing it.
    /// Downloads the audio data (HLS segments or progressive stream) and writes
    /// it to ~/.cache/cosmic-soundcloud/audio/{track_id}.audio
    async fn preload(&mut self, track_id: u64, url: &str) {
        // Skip if already cached
        if cache::has_cached(track_id) {
            eprintln!("[preload] Track {track_id} already cached, skipping");
            let _ = self.event_tx.send(AudioEvent::PreloadComplete(track_id)).await;
            return;
        }

        eprintln!("[preload] Starting preload for track {track_id}: {}...", &url[..url.len().min(80)]);

        let audio_data = if url.contains(".m3u8") {
            self.download_hls_data(url).await
        } else {
            self.download_progressive_data(url).await
        };

        match audio_data {
            Some(data) if !data.is_empty() => {
                match cache::write_cached(track_id, &data) {
                    Ok(()) => {
                        eprintln!("[preload] Track {track_id} cached ({} bytes)", data.len());
                        let _ = self.event_tx.send(AudioEvent::PreloadComplete(track_id)).await;
                    }
                    Err(e) => {
                        eprintln!("[preload] Failed to write cache for track {track_id}: {e}");
                    }
                }
            }
            _ => {
                eprintln!("[preload] Failed to download audio data for track {track_id}");
            }
        }
    }

    /// Download HLS audio data without playing it. Returns the concatenated segment bytes.
    async fn download_hls_data(&self, url: &str) -> Option<Vec<u8>> {
        let playlist = hls::fetch_playlist(&self.http_client, url).await.ok()?;

        // Encrypted means DRM - nothing to preload, play_hls opens the browser instead
        if playlist.encryption.is_some() {
            return None;
        }

        self.download_hls_segments(&playlist).await
    }

    /// Download all HLS segments and return concatenated bytes.
    async fn download_hls_segments(&self, playlist: &hls::HlsStream) -> Option<Vec<u8>> {
        if playlist.segments.is_empty() {
            return None;
        }

        let mut audio_data = Vec::new();

        // Download init segment if present
        if let Some(init_url) = &playlist.init_segment_url {
            let data = hls::download_segment(&self.http_client, init_url).await.ok()?;
            audio_data.extend(data);
        }

        // Download all segments
        for segment in &playlist.segments {
            let data = hls::download_segment(&self.http_client, &segment.uri).await.ok()?;
            audio_data.extend(data);
        }

        Some(audio_data)
    }

    /// Download a progressive stream fully into memory.
    async fn download_progressive_data(&self, url: &str) -> Option<Vec<u8>> {
        let response = self.http_client.get(url).send().await.ok()?;
        let bytes = response.bytes().await.ok()?;
        Some(bytes.to_vec())
    }

    async fn pause(&mut self) {
        if let Some(sink) = &self.sink {
            sink.pause();
            // Track accumulated time before pause
            if let Some(start) = self.playback_start.take() {
                self.accumulated_time += start.elapsed().as_secs_f32();
            }
            self.is_paused = true;
            let _ = self.event_tx.send(AudioEvent::Paused).await;
        }
    }

    async fn resume(&mut self) {
        if let Some(sink) = &self.sink {
            sink.play();
            // Restart the timer from now
            self.playback_start = Some(std::time::Instant::now());
            self.is_paused = false;
            let _ = self.event_tx.send(AudioEvent::Playing).await;
        }
    }

    async fn stop(&mut self) {
        if let Some(sink) = self.sink.take() {
            sink.stop();
            self.playback_start = None;
            self.accumulated_time = 0.0;
            self.is_paused = false;
            let _ = self.event_tx.send(AudioEvent::Stopped).await;
        }
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        if let Some(sink) = &self.sink {
            sink.set_volume(self.volume);
        }
    }

    /// Play an HLS stream by downloading and concatenating segments
    async fn play_hls(&mut self, url: &str, permalink_url: Option<&str>) {
        // Fetch and parse the m3u8 playlist
        let playlist = match hls::fetch_playlist(&self.http_client, url).await {
            Ok(p) => p,
            Err(e) => {
                let _ = self
                    .event_tx
                    .send(AudioEvent::Error(format!("Failed to parse HLS: {e}")))
                    .await;
                let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;
                return;
            }
        };

        // SoundCloud only encrypts streams with DRM: FairPlay (`cbc-encrypted-hls`) or
        // Widevine/PlayReady (`ctr-encrypted-hls`). Those need a licensed CDM, so hand
        // the track off to the browser.
        if let Some(enc) = &playlist.encryption {
            eprintln!("DRM-protected HLS: method={}, keyformat={:?}", enc.method, enc.keyformat);
            let drm_type = enc.keyformat.clone().unwrap_or_else(|| enc.method.clone());
            let track_url = permalink_url.unwrap_or("").to_string();
            let _ = self
                .event_tx
                .send(AudioEvent::DrmProtected { drm_type, track_url })
                .await;
            let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;
            return;
        }

        self.stream_hls_playlist(&playlist).await;
    }

    /// Download and play HLS segments from a parsed playlist
    async fn stream_hls_playlist(&mut self, playlist: &hls::HlsStream) {
        if let Some(audio_data) = self.download_hls_segments(playlist).await {
            let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;
            self.play_from_data(audio_data).await;
        } else {
            let _ = self
                .event_tx
                .send(AudioEvent::Error("Failed to download HLS segments".into()))
                .await;
            let _ = self.event_tx.send(AudioEvent::Buffering(false)).await;
        }
    }
}
