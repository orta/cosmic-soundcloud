# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build Commands

This project uses [just](https://github.com/casey/just) as the command runner:

- `just` - Build release (default)
- `just run` - Build and run with `RUST_BACKTRACE=full`
- `just check` - Run clippy with pedantic warnings (`-W clippy::pedantic`) across the workspace
- `just check-json` - Clippy with JSON output for IDE integration
- `just build-debug` - Debug build
- `just install` - Install to system (uses `rootdir` and `prefix` variables)
- `just clean` - Clean build artifacts
- `just mac` / `just mac-run` / `just mac-test` - Build, launch or test the macOS app (see `macos/README.md`)

The workspace needs Rust 1.88+ (edition 2024 with let-chains). The COSMIC app only builds on Linux: libcosmic's `wayland` feature needs `xkbcommon`. On macOS you can still build and test `soundcloud-core`, `soundcloud-ffi` and the Swift app.

## Architecture

A Cargo workspace with two front-ends sharing one Rust core:

- **`crates/soundcloud-core`** - UI-independent Rust shared by both apps:
  - `api/` - SoundCloud api-v2 client (`SoundCloudClient`) and response types:
    - `get_stream_url()` is the preloading path.
    - `get_history()` and `get_feed()` read wrapper entries leniently: `/me/play-history/tracks` wraps tracks as `{played_at, track}`, and `/stream` as `{type, track, user}`. They skip entries that are null, not tracks, or unreadable, rather than failing the page.
    - `get_stream(track, fairplay)` returns `Stream::{Clear, FairPlay, UnsupportedDrm}`. The FairPlay variant carries the `licenseAuthToken`, and `FAIRPLAY_LICENSE_URL` documents the licence exchange.
    - `session.rs` keeps the sign-in alive. soundcloud.com's `oauth_token` is a JWT that expires a day after it's issued. Every request checks its `exp` and renews it 5 minutes early with the `oauth_refresh_token` cookie at `TOKEN_URL`. `SoundCloudClient::with_refresh_token` takes a `SessionListener`, which both apps implement as `SessionStore` (in Swift and in `src/keyring.rs`). It hears each renewed pair, which the apps save because refresh tokens are single-use. It also hears, once, that the sign-in was rejected, which the apps show as an expired sign-in. A rejection is a failed renewal of an expired token or a 401 from api-v2, but not from the public API's stream lookup.
  - `audio/` - `AudioPlayer` thread (rodio output, HLS segment download, disk cache for preloading, DRM detection)
  - `playback.rs` - `Queue` (next/previous/repeat rules, shuffle, edits) and `PlaybackController`, which drives an `AudioBackend` from a queue (stream resolution, auto-advance, seeking, preload at 25%, Rocksky scrobble) and emits `PlayerEvent`s:
    - The backend is the rodio engine (`AudioBackend::builtin()`), or a platform player speaking the same `AudioCommand`/`AudioEvent` protocol. The macOS app uses AVPlayer, which can also play FairPlay.
    - Both apps use it. They keep a copy of the queue from `QueueChanged` (a new queue: reset the position) and `QueueUpdated` (an edit to the same queue: keep it).
    - Queue entries have their own keys, so a track can be queued twice. Shuffle remembers the order it replaced, and turning it off restores that order.
    - Autoplay: when the last track starts, it fetches `/tracks/{id}/related` and adds up to 10 that aren't queued yet. If the queue ends before they arrive, it waits for them.
    - `playback/dj.rs` - DJ mode, in the controller: Claude fills the queue five songs at a time, instead of autoplay. `Dj` tracks the current and next set by queue key, as songs can be moved. The next set is picked when the listener chooses a `Direction` or the fourth song starts, and is replaced until it starts playing. Up to two requests go into each set, and a change to those picks the set again after `REPICK_DELAY`. `fill_set` finds Claude's songs, and falls back to related tracks. The UI renders the `DjState` in `PlayerEvent::DjChanged`, whose positions are in the latest queue. Only the macOS app has a UI for it. Tests replace Claude with a `Picker`.
  - `albums.rs` - album de-duplication for artist pages
  - `claude.rs` - music recommendations from the Claude Code CLI. It runs `claude -p` with a per-request JSON schema, no tools, `--effort low` (about 10s rather than 35s) and the prompt on stdin. `find_cli()` also checks the usual install directories, because apps opened from Finder don't get the shell's `PATH`. Dropping the future kills the process.
    - `claude/about.rs` - what Claude can say about an artist, for the artist page's About tab. The prompt carries the page's releases, most played tracks (`get_user_top_tracks`) and the listener's likes. The schema's `enum` limits the releases Claude names to the titles on the page, and the answer returns their IDs. Deep cuts are matched to the given tracks with `matching::title_score`. When Claude says it doesn't know the artist (`Familiarity::Unknown`), only the bio and identity note are kept, because anything more would be made up.
    - `claude/dj.rs` - the question DJ mode asks for each set (about 5s). Liked songs and requests go into the prompt with codes ("L3", "R1") that the schema's `enum` limits answers to, so they're the exact tracks.
  - `matching.rs` - finds a recommended track, album or artist on SoundCloud by searching and scoring the results. A match needs the title, and the artist credited as the uploader or in the title. Covers and remixes are skipped, and live or acoustic takes are marked down.
  - `rocksky.rs` - Rocksky (Last.fm-compatible) scrobbling, and `Login`, which gets a session key the way `rocksky login` does. It listens on `localhost:6996`, asks `api.rocksky.app/login` (with `cli: true`, for a long-lived key) for the authorize URL, and the browser page POSTs `{token}` back, preflight and all. The key is a JWT whose `did` claim `session_key_did()` reads.
- **Root package (`src/`)** - the COSMIC app, described below
- **`crates/soundcloud-ffi`** - UniFFI bindings over the core for Swift. Its records mirror the core types field-for-field, so when a core type changes, update its mirror and `From` impls here. `crates/uniffi-bindgen` is the bindgen CLI. Swift task cancellation doesn't reach Rust, so anything cancellable needs an explicit `cancel()`, as `ClaudeQuestion` has.
- **`macos/`** - the SwiftUI app (SwiftPM package). `macos/scripts/build-core.sh` builds the Rust static library into `Frameworks/SoundCloudCoreFFI.xcframework` and generates `Sources/SoundCloudCore/SoundCloudCore.swift` (both git-ignored). `macos/scripts/bundle.sh` makes the `.app`. Models are `@MainActor @Observable` classes in `Sources/SoundCloudMac/Models`, and `PlayerModel` mirrors the Rust `PlaybackController`. Audio plays through `Sources/SoundCloudPlayback`: `AVPlaybackEngine` and the FairPlay key loader, behind the FFI `AudioOutput` protocol.
- **Swift 6 isolation:** AVFoundation and MediaPlayer call some closures on their own queues. A closure created inside a `@MainActor` type traps there, which is how the Now Playing artwork crash happened. Create such closures in `nonisolated` code, or deliver them to the main queue (Combine `.receive(on: DispatchQueue.main)`, `addPeriodicTimeObserver(queue: .main)`).

### COSMIC App Structure

- **`src/main.rs`** - Entry point: initializes i18n, configures window settings, runs the cosmic app event loop
- **`src/app.rs`** - Main application model implementing `cosmic::Application` trait with:
  - `AppModel` struct holding application state (nav bar, config, context pages)
  - `Message` enum for all application events
  - `view()` renders UI based on current nav page
  - `update()` handles message dispatch
  - `subscription()` manages async background tasks (config watching, the `PlaybackController`'s events, MPRIS, key presses)
- **`src/config.rs`** - Persistent configuration using `cosmic_config` with versioned schema. Rocksky credentials live in the keyring (`src/keyring.rs`); the old config fields only exist so they can be moved there.
- **`src/mpris.rs`** - MPRIS media controls (`mpris-server`). Its D-Bus objects aren't `Send`, so it runs on its own thread with a current-thread runtime. The app sends it `Update`s and gets the desktop's `Command`s back through a subscription. While it runs, the app stops handling media keys itself, because the desktop sends them over MPRIS and handling both would act twice.
- **`src/i18n.rs`** - Localization setup using Fluent; exports `fl!()` macro for translations

### Key Patterns

- Navigation uses `nav_bar::Model` with `Page` enum variants
- Context drawer pattern for side panels (e.g., About page)
- Config changes watched via subscription and auto-applied
- Menu actions map to messages via `MenuAction` enum implementing `menu::action::MenuAction`

### Localization

Translations in `i18n/{lang_code}/cosmic_soundcloud.ftl` using Fluent format. Use `fl!("message-id")` or `fl!("message-id", arg = value)` for parameterized messages.

### App ID

The COSMIC application ID is `com.github.orta.cosmic-soundcloud` (defined in justfile and `APP_ID` constant in app.rs). The macOS bundle ID is `com.github.orta.soundcloud-mac` (`macos/Resources/Info.plist`, and the Keychain service in `Keychain.swift`).
