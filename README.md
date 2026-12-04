#  SoundCloud for COSMIC

A native SoundCloud client for the COSMIC desktop environment, with a SwiftUI sibling for macOS. Both apps share one Rust core for the SoundCloud API, audio playback and scrobbling.

## Features

- Browse your SoundCloud library: your feed, liked tracks, listening history and the artists you follow
- Search for tracks, albums and artists
- Play tracks with a built-in audio player: seeking, shuffle, repeat, and a queue you can add to and edit
- Keep playing similar tracks, which SoundCloud suggests, when the queue runs out
- View artist pages with their albums and tracks
- Quick access to recently visited artists in the sidebar
- Media keys and the desktop's media controls, through MPRIS on Linux
- Scrobble to [Rocksky](https://rocksky.app), signing in with your Bluesky account

![Library Overview](images/library.png)

![Liked Tracks](images/likes.png)

![Artist Page](images/artist.png)

Note: these are old, it does more now.

### Install via Flatpak

```bash
flatpak remote-add --if-not-exists cosmic-soundcloud https://orta.io/cosmic-soundcloud/index.flatpakrepo
flatpak install cosmic-soundcloud com.github.orta.cosmic-soundcloud
```

Or grab a `.deb` from the [Releases](https://github.com/orta/cosmic-soundcloud/releases).

### macOS

There's no prebuilt download yet. To build "SoundCloud for Mac" from source you need Xcode and Rust 1.88 or newer:

```bash
macos/scripts/bundle.sh
open "macos/build/SoundCloud for Mac.app"
```

See [macos/README.md](macos/README.md) for details.

## Code Layout

| Path | What it is |
| --- | --- |
| [`crates/soundcloud-core`](crates/soundcloud-core) | Shared Rust: SoundCloud API client, audio engine, play queue and controller, Rocksky scrobbling |
| [`src/`](src) | The COSMIC app (libcosmic UI, config, keyring) |
| [`crates/soundcloud-ffi`](crates/soundcloud-ffi) | [UniFFI](https://mozilla.github.io/uniffi-rs/) bindings that expose the core to Swift |
| [`macos/`](macos) | The SwiftUI app for macOS |

## Installation

A [justfile](./justfile) is included by default for the [casey/just][just] command runner.

- `just` builds the application with the default `just build-release` recipe
- `just run` builds and runs the application
- `just install` installs the project into the system
- `just vendor` creates a vendored tarball
- `just build-vendored` compiles with vendored dependencies from that tarball
- `just check` runs clippy on the project to check for linter warnings
- `just check-json` can be used by IDEs that support LSP

## Translators

[Fluent][fluent] is used for localization of the software. Fluent's translation files are found in the [i18n directory](./i18n). New translations may copy the [English (en) localization](./i18n/en) of the project, rename `en` to the desired [ISO 639-1 language code][iso-codes], and then translations can be provided for each [message identifier][fluent-guide]. If no translation is necessary, the message may be omitted.

## Packaging

If packaging for a Linux distribution, vendor dependencies locally with the `vendor` rule, and build with the vendored sources using the `build-vendored` rule. When installing files, use the `rootdir` and `prefix` variables to change installation paths.

```sh
just vendor
just build-vendored
just rootdir=debian/cosmic-soundcloud prefix=/usr install
```

It is recommended to build a source tarball with the vendored dependencies, which can typically be done by running `just vendor` on the host system before it enters the build environment.

## How Audio Playback Works

The app uses a background audio player thread that receives commands via async channels. Here's the playback flow:

1. Stream URL Resolution: When you play a track, the app requests stream URLs from SoundCloud's API. Tracks have multiple "transcodings" (stream formats). Since SoundCloud dropped MP3 and Opus at the end of 2025, these are normally AAC over HLS (`aac_160k`, `aac_96k`, plus `aac_256k` for Go+). The app picks the best unencrypted one: full track over preview, then higher quality, then HLS over progressive.

2. Audio Player: The [`AudioPlayer`](crates/soundcloud-core/src/audio/player.rs) runs in a dedicated thread using [rodio][rodio] for audio output. It communicates with the app via `AudioCommand` and `AudioEvent` message channels. The [`PlaybackController`](crates/soundcloud-core/src/playback.rs) sits in front of it in both apps and handles the queue, preloading, autoplay and scrobbling.

3. Stream Types:

   - HLS streams: The app downloads every segment of the `.m3u8` playlist (AAC in fragmented MP4), joins them in memory, then decodes and plays the result
   - Progressive streams: Direct files streamed using [`stream-download`][stream-download] for buffered playback (SoundCloud rarely serves these now)

4. **DRM Handling**: Some tracks, often label uploads, are only offered as DRM-protected HLS: `cbc-encrypted-hls` (FairPlay) or `ctr-encrypted-hls` (Widevine/PlayReady). For those the app first asks the official API (`api.soundcloud.com/tracks/{urn}/streams`) for an unencrypted AAC stream. If that isn't available, it opens the track in your browser, since DRM needs a browser's licensed decryption module. The macOS app plays these tracks itself, because macOS has FairPlay built in: it licenses the `cbc-encrypted-hls` stream through AVFoundation, as Safari does (see [macos/README.md](macos/README.md)).

[rodio]: https://github.com/RustAudio/rodio
[stream-download]: https://github.com/aschey/stream-download-rs

## Developers

Developers should install [rustup][rustup] and configure their editor to use [rust-analyzer][rust-analyzer]. To improve compilation times, disable LTO in the release profile, install the [mold][mold] linker, and configure [sccache][sccache] for use with Rust. The [mold][mold] linker will only improve link times if LTO is disabled.

## Releasing

The project uses GitHub Actions for automated releases. Three workflows handle CI and deployment:

### Continuous Integration

On every push and PR to `main`/`dev`, the [CI workflow](.github/workflows/ci.yml) runs:

- Linting (`cargo clippy`)
- Build verification
- Tests

### Creating a Release

Use the release script to create a new release:

```bash
./scripts/release.sh
```

The script will:

1. Ask you for the new version number
2. Ask you for release notes (one item per line)
3. Update `Cargo.toml` with the new version
4. Add release notes to the metainfo file
5. Create a commit and tag
6. Push to origin

The [release workflow](.github/workflows/release.yml) will then automatically:

- Build a `.deb` package for Debian/Ubuntu
- Build a `.flatpak` bundle
- Create a GitHub Release with both artifacts
- Extract release notes from the metainfo file

Note: You'll need to enable GitHub Pages in your repository settings (Settings → Pages → Source: GitHub Actions).

[fluent]: https://projectfluent.org/
[fluent-guide]: https://projectfluent.org/fluent/guide/hello.html
[iso-codes]: https://en.wikipedia.org/wiki/List_of_ISO_639-1_codes
[just]: https://github.com/casey/just
[rustup]: https://rustup.rs/
[rust-analyzer]: https://rust-analyzer.github.io/
[mold]: https://github.com/rui314/mold
[sccache]: https://github.com/mozilla/sccache
