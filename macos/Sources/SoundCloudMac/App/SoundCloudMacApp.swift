// SPDX-License-Identifier: MPL-2.0

import AppKit
import SoundCloudCore
import SwiftUI

@main
struct SoundCloudMacApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var app = AppModel()

    var body: some Scene {
        // One main window, like Music: closing it keeps the music playing.
        Window("SoundCloud", id: "main") {
            RootView()
                .environment(app)
                .environment(app.player)
                .tint(.soundCloud)
                .frame(minWidth: 860, minHeight: 540)
        }
        .defaultSize(width: 1180, height: 760)
        .commands {
            AppCommands(app: app)
        }

        Settings {
            SettingsView()
                .environment(app)
                .environment(app.player)
                .tint(.soundCloud)
        }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        // Run outside an app bundle (`swift run`), macOS treats us as a command-line tool:
        // no Dock icon and no keyboard focus. Ask to be a regular app.
        NSApp.setActivationPolicy(.regular)
        NSApp.activate()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }
}

struct AppCommands: Commands {
    let app: AppModel

    var body: some Commands {
        CommandGroup(replacing: .newItem) {}

        CommandGroup(after: .sidebar) {
            Divider()
            NavigationMenuItems(app: app)
        }

        CommandMenu("Controls") {
            ControlsMenuItems(app: app, player: app.player)
        }
    }
}

private struct NavigationMenuItems: View {
    let app: AppModel

    var body: some View {
        let signedIn = app.auth == .signedIn
        Group {
            Button("Home") { app.selection = .home }
                .keyboardShortcut("1")
            Button("Likes") { app.selection = .likes }
                .keyboardShortcut("2")
            Button("History") { app.selection = .history }
                .keyboardShortcut("3")
            Button("Recommendations") { app.selection = .recommendations }
                .keyboardShortcut("4")
            Button("Claude") { app.selection = .claude }
                .keyboardShortcut("5")
            Button("Feed") { app.selection = .feed }
                .keyboardShortcut("6")
            Button("Following") { app.selection = .following }
                .keyboardShortcut("7")
            Button("Search") { app.focusSearch() }
                .keyboardShortcut("f")
        }
        .disabled(!signedIn)
    }
}

private struct ControlsMenuItems: View {
    let app: AppModel
    @Bindable var player: PlayerModel

    var body: some View {
        let track = player.currentTrack

        // Space also plays/pauses; see PlayerModel.installSpaceBarShortcut
        Button(player.isPlaying ? "Pause" : "Play", action: player.togglePlayPause)
            .disabled(track == nil)
        Button("Next", action: player.next)
            .keyboardShortcut(.rightArrow)
            .disabled(track == nil)
        Button("Previous", action: player.previous)
            .keyboardShortcut(.leftArrow)
            .disabled(track == nil)

        Divider()

        Toggle("Shuffle", isOn: $player.shuffle)
            .keyboardShortcut("s", modifiers: [.command, .option])
            .disabled(player.dj != nil)
        Picker("Repeat", selection: $player.repeatMode) {
            Text("Off").tag(RepeatMode.off)
            Text("All").tag(RepeatMode.all)
            Text("One").tag(RepeatMode.one)
        }
        Toggle("Autoplay Similar Tracks", isOn: $player.autoplay)

        Divider()

        if player.dj == nil {
            Menu("Start DJ") { StartDJButtons(app: app) }
                .disabled(app.auth != .signedIn)
        } else {
            Button("Shuffle DJ Set", action: player.shuffleDJSets)
            Button("Stop DJ", action: player.stopDJ)
        }

        Divider()

        Button(track.map { app.isLiked($0) } == true ? "Unlike Current Track" : "Like Current Track") {
            if let track { app.toggleLike(track) }
        }
        .keyboardShortcut("l")
        .disabled(track == nil)

        Button("Go to Current Artist") {
            if let track { app.showArtist(track.user) }
        }
        .keyboardShortcut("j")
        .disabled(track == nil)

        Divider()

        Button(app.showQueue ? "Hide Queue" : "Show Queue") { app.showQueue.toggle() }
            .keyboardShortcut("u", modifiers: [.command, .option])
            .disabled(app.auth != .signedIn)
    }
}
