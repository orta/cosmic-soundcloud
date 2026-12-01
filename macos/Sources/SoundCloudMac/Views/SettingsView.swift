// SPDX-License-Identifier: MPL-2.0

import SwiftUI

struct SettingsView: View {
    var body: some View {
        TabView {
            AccountSettings()
                .tabItem { Label("Account", systemImage: "person.crop.circle") }
            ScrobblingSettingsForm()
                .tabItem { Label("Scrobbling", systemImage: "music.note.list") }
        }
        .frame(width: 520)
    }
}

private struct AccountSettings: View {
    @Environment(AppModel.self) private var app
    @State private var confirmingSignOut = false

    var body: some View {
        Form {
            if let me = app.me {
                LabeledContent("Signed in as") {
                    HStack(spacing: 8) {
                        ArtworkView(url: artworkURL(me.avatarUrl, size: .small), placeholder: "person.fill", circular: true)
                            .frame(width: 22, height: 22)
                        Text(me.username)
                    }
                }
                HStack {
                    Spacer()
                    Button("Log Out…") { confirmingSignOut = true }
                }
            } else {
                Text("Not signed in.")
                    .foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .signOutConfirmation(isPresented: $confirmingSignOut)
    }
}

private struct ScrobblingSettingsForm: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var settings = app.scrobbling
        Form {
            Section {
                LabeledContent("Rocksky") {
                    if settings.isConnected {
                        Label("Connected", systemImage: "checkmark.circle.fill")
                            .foregroundStyle(.green)
                    } else {
                        Text("Not connected")
                            .foregroundStyle(.secondary)
                    }
                }
            } footer: {
                Text("Tracks are scrobbled to [Rocksky](https://rocksky.app) as they start playing.")
            }

            Section {
                SecureField("API Key", text: $settings.apiKey)
                SecureField("Shared Secret", text: $settings.sharedSecret)
                SecureField("Session Key", text: $settings.sessionKey)
            } header: {
                Text("Credentials")
            } footer: {
                Text("The API key and shared secret are at rocksky.app/settings → Developer. For the session key, run `rocksky login` in a terminal, or look under rocksky.app/settings → Sessions.")
            }

            Section {
                HStack {
                    if let message = settings.message {
                        Text(message)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if settings.isConnected {
                        Button("Disconnect", role: .destructive, action: settings.disconnect)
                    }
                    Button("Save", action: settings.save)
                        .keyboardShortcut(.defaultAction)
                }
            }
        }
        .formStyle(.grouped)
    }
}
