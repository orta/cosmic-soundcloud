# SoundCloud for Mac

A SwiftUI app for macOS 14 or later. It uses the same Rust core as the COSMIC app, so the SoundCloud API, audio engine, play queue and Rocksky scrobbling behave the same on both.

## Building

You need Xcode (for Swift 6) and Rust 1.88 or newer. Check with `rustc --version`. If yours is older, run `rustup update stable`.

```bash
macos/scripts/bundle.sh                 # release build → macos/build/SoundCloud for Mac.app
open "macos/build/SoundCloud for Mac.app"
```

`bundle.sh` takes some options:

- `--debug` builds faster
- `--universal` builds for both Apple silicon and Intel
- `--skip-core` reuses the last Rust build after a Swift-only change

With [just](https://github.com/casey/just) installed, use `just mac`, `just mac-run` or `just mac-test` instead.

### Working in Xcode

Run `macos/scripts/build-core.sh --debug` once first, then `open macos/Package.swift`. Rerun the script whenever the Rust code changes. Xcode runs the app straight from the package, without a `.app` bundle. That works for development, but the Dock icon and Now Playing artwork only look right in the bundled app.

### Tests

```bash
cargo test -p soundcloud-core              # queue, album de-duplication, stream selection, scrobble signing
cd macos && swift test                     # Swift ↔ Rust bridge
SOUNDCLOUD_NETWORK_TESTS=1 swift test      # also checks a real API call

# Real playback through AVPlayer at volume 0. Include a DRM-only track ID to exercise FairPlay.
SOUNDCLOUD_TOKEN=<oauth token> SOUNDCLOUD_TRACK_IDS=2385490077,223418652 swift test

# Ask the real Claude Code CLI (needs it installed and signed in; uses your Claude quota)
cargo test -p soundcloud-core -- --ignored claude
CLAUDE_TESTS=1 swift test
```

## Signing In

Like the COSMIC app, this takes over a soundcloud.com browser session:

1. Open a private window (⇧⌘N in Safari and Chrome, ⇧⌘P in Firefox) and log in at soundcloud.com.
2. Open the developer tools and find soundcloud.com's cookies: under Storage in Safari and Firefox, or Application in Chrome.
3. Paste the `oauth_token` and `oauth_refresh_token` cookies into the app.
4. Close the private window without logging out.

The access token (`oauth_token`) expires a day after it's issued. The app renews it before then with the refresh token, the way soundcloud.com does. Each refresh token works only once, so after the app renews, the browser's copy stops working. If the browser renewed first, the app would be signed out. That's why you sign in with a private window and then close it.

If SoundCloud stops accepting the sign-in, at launch or while you're using the app, the window says it has expired and **Sign In Again** takes you back to these steps. If you were only offline, you get **Try Again** instead.

The app stores both tokens in your login keychain (service `com.github.orta.soundcloud-mac`) and replaces them after each renewal. Rocksky credentials, set under Settings → Scrobbling, are stored there too.

By default builds are ad-hoc signed. macOS sees each rebuild as a new app, so the keychain asks for access again every time. To stop that, sign with a certificate you already have. List them with `security find-identity -v -p codesigning`, and put the name or SHA-1 hash of one in `macos/.sign-identity` (git-ignored), or set `SIGN_IDENTITY`. An Apple Development certificate works. Choose "Always Allow" once after switching, and the keychain won't ask again after rebuilds.

## Scrobbling to Rocksky

Rocksky needs an API key and shared secret, which you create at [rocksky.app/apikeys](https://rocksky.app/apikeys), and a session key, which rocksky.app doesn't show. To get one, enter your Bluesky handle under Settings → Scrobbling and choose **Sign In…**. This works like `rocksky login`: the app listens on `localhost:6996`, opens Rocksky's sign-in page in your browser, and the page hands the session key back once you approve. If your browser won't let the page reach `localhost` (Safari may block it), sign in at rocksky.app instead. Then run `localStorage.token` in its developer console and paste the result into the Session Key field.

## Claude Recommendations

The Claude page (⌘5) asks [Claude Code](https://claude.com/claude-code) for recommendations by running `claude -p` with your own Claude sign-in, so Claude Code needs to be installed and signed in. Then each recommendation is found on SoundCloud so you can play it.

- **Anything** takes a free-form request. Claude recommends albums where it can, and songs or artists where they suit the request better.
- **Similar Songs**, **Similar Albums** and **Similar Artists** take a song, album or artist and recommend more like it. These are also in track context menus (Ask Claude), on artist pages and in album context menus.
- Each recommended artist comes with a fan-favourite album to start with, which you can play straight from the list.
- The artist's name on a song or album goes to their page in the app, once their SoundCloud account is found.
- A **twist** steers the picks, for example "someone modern" or "lesser known".
- **Consider my likes** sends your most recently liked tracks along, so Claude can match your taste and skip what you know.

The CLI runs with no tools and no MCP servers, and saves no session. Answers take about 10 seconds. If no good match turns up on SoundCloud, the row links to soundcloud.com's own search instead.

### About an Artist

An artist page's **About** tab is Claude telling you about them. The app starts asking when the page opens, and stops if you leave before the answer arrives, which takes 20 to 30 seconds. Claude gets what the page knows: the releases, the most played tracks and your likes. Then it writes:

- a short bio, and which release to start with
- how their sound changed over time, with the releases from each era
- how they fit your taste, from your likes
- deep cuts: songs fans love that aren't the most played
- the scene they came from, and a few stories

Claude can only name releases that are on the page, so each one plays when you click it. It checks that the account is the artist it knows, and says so if it isn't sure. When it doesn't know the artist, it only describes the page.

## DJ Mode

Claude can pick the songs instead, five at a time. Start it with **DJ From Here** on any track, with **DJ From My Likes** on the Likes page, or from the queue's DJ menu. The opening song plays straight away while Claude picks the first five, and the queue panel shows the DJ.

- **Next five** has buttons for where to go: Keep going, Surprise me, and three that Claude suggests to suit the set. Picking takes a few seconds. You can choose another until those songs start. If you don't choose, it keeps going from the fourth song.
- **Requests:** while the DJ is on, right-click a song, album or artist and choose **Request From DJ**. Each set takes up to two, and the rest wait in line. A requested song always plays, and for an artist or album Claude picks one of their songs. The songs around a request are chosen to fit it, and its feel carries into the set after. Changing what's due picks the next set again a few seconds later.
- **Shuffle** reorders the songs still to play, within each set.
- A set has about two songs you like, and the rest are new to you. Requests take the places of songs you like.
- Claude hears which songs you skipped, finished or took out, and nothing repeats unless you request it.

It also needs Claude Code. If Claude can't answer, similar tracks from SoundCloud fill the set, and the panel says so. Playing something else ends DJ mode. Stopping it leaves the songs in the queue.

## How It Fits Together

```text
SwiftUI views ──► AppModel / PlayerModel (@Observable, main actor)
                        │  async calls          ▲ PlayerEvent callbacks
                        ▼                       │
            SoundCloudCore (Swift, generated by UniFFI)
                        │                       ▲
            soundcloud-ffi (Rust) ──► soundcloud-core
                        │              ├─ api        SoundCloud api-v2 client, stream choice
                        │              ├─ playback   queue + controller
                        │              └─ rocksky    scrobbling
                        ▼  AudioOutput: play(url, licenseToken) / pause / …
            SoundCloudPlayback (Swift): AVPlaybackEngine ── AVPlayer, FairPlay key loader
                        └──────────────► report(event:) back to the controller
```

- `scripts/build-core.sh` compiles `crates/soundcloud-ffi` into `Frameworks/SoundCloudCoreFFI.xcframework` and generates `Sources/SoundCloudCore/SoundCloudCore.swift`. Both are git-ignored.
- The Rust `PlaybackController` owns the queue. It decides what plays: next, repeat, auto-advance and scrobbling. Swift sends it commands (`playQueue`, `next`, ...) and mirrors the events it reports. Events arrive on a Rust thread, and `PlayerModel` replays them on the main thread in order.
- On the Mac, audio plays through `AVPlayer` (`Sources/SoundCloudPlayback`), not the core's rodio engine, which the COSMIC app still uses. The controller calls an `AudioOutput` protocol implemented in Swift, and the engine reports back with `PlaybackController.report(event:)`.
- **DRM-only tracks play through FairPlay**, the way soundcloud.com does in Safari:
  1. The core resolves the `cbc-encrypted-hls` stream along with its `licenseAuthToken`.
  2. `FairPlayKeyLoader` fetches SoundCloud's certificate from `fairplayLicenseUrl()`.
  3. macOS builds the key request, which is exchanged at the licence server for the key.
  4. Decryption happens inside AVFoundation.

  Tracks offered only with Widevine or PlayReady (`ctr-encrypted-hls`) still open in the browser, but these are rare.
- Swift owns everything platform-specific:
  - Keychain and `UserDefaults`
  - Now Playing and the media keys (`MediaPlayer`)
  - the Space bar shortcut
  - the audio engine

## Differences From the COSMIC App

- DRM-only tracks (many label uploads) play in the app, using FairPlay. On Linux they open in the browser.
- Audio streams through `AVPlayer`, so tracks start without first downloading every segment.
- Feed, Likes, History and Following are sidebar items rather than tabs. The placeholder tabs (Playlists, Albums, Stations) aren't there.
- The volume slider sets the app's volume rather than the system volume.
- Rocksky credentials live in the keychain instead of a config file.
- There's a Claude page for recommendations, an About tab on artist pages, and DJ mode. Their logic is in the core (`claude`, `claude::about`, `matching`, `playback::dj`), so the COSMIC app could add them too.
- The queue can be reordered by dragging.
- Tracks are scrobbled once they actually start playing, rather than when they're requested.

## Known Limitations

- There's no prebuilt release. Distributing beyond your own Mac needs a Developer ID signature and notarization.
