// SPDX-License-Identifier: MPL-2.0

import AppKit
import SwiftUI

struct RootView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        switch app.auth {
        case .signedIn:
            MainView()
        case .signingIn:
            ProgressView("Signing in…")
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        case .signedOut:
            LoginView()
        case let .failed(message):
            SignInFailedView(message: message)
        }
    }
}

private struct LoginView: View {
    @Environment(AppModel.self) private var app
    @State private var token = ""

    private var trimmedToken: String {
        token.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var body: some View {
        VStack(spacing: 18) {
            Image(nsImage: NSApp.applicationIconImage)
                .resizable()
                .frame(width: 96, height: 96)
            Text("Welcome to SoundCloud for Mac")
                .font(.largeTitle.bold())
            Text("Sign in with the OAuth token from your browser. Log in at soundcloud.com, open the developer tools, find a request to api-v2.soundcloud.com in the Network tab, and copy the value of its Authorization header.")
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
                .frame(maxWidth: 460)
            SecureField("OAuth token (e.g. 2-310174-…)", text: $token)
                .textFieldStyle(.roundedBorder)
                .frame(width: 360)
                .onSubmit(signIn)
            HStack(spacing: 16) {
                Link("Open SoundCloud", destination: URL(string: "https://soundcloud.com/signin")!)
                Button("Sign In", action: signIn)
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(trimmedToken.isEmpty)
            }
        }
        .padding(40)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func signIn() {
        guard !trimmedToken.isEmpty else { return }
        app.signIn(token: trimmedToken)
    }
}

private struct SignInFailedView: View {
    let message: String
    @Environment(AppModel.self) private var app

    var body: some View {
        ContentUnavailableView {
            Label("Couldn't Sign In", systemImage: "person.crop.circle.badge.exclamationmark")
        } description: {
            Text(message)
        } actions: {
            Button("Try Again", action: app.retrySignIn)
                .buttonStyle(.borderedProminent)
            Button("Use a Different Token", action: app.signOut)
        }
    }
}
