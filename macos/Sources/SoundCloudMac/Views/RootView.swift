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
        case .expired:
            SignInExpiredView()
        case let .failed(message):
            SignInFailedView(message: message)
        }
    }
}

private struct LoginView: View {
    @Environment(AppModel.self) private var app
    @State private var token = ""
    @State private var refreshToken = ""

    private var canSignIn: Bool {
        !token.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !refreshToken.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(spacing: 18) {
            Image(nsImage: NSApp.applicationIconImage)
                .resizable()
                .frame(width: 96, height: 96)
            Text("Welcome to SoundCloud for Mac")
                .font(.largeTitle.bold())
            VStack(alignment: .leading, spacing: 6) {
                Text("Sign in with two cookies from soundcloud.com:")
                Text("1. Open a private window (⇧⌘N in Safari and Chrome, ⇧⌘P in Firefox) and log in at soundcloud.com.")
                Text("2. Open the developer tools and find soundcloud.com's cookies, under Storage in Safari and Firefox or Application in Chrome.")
                Text("3. Copy **oauth_token** and **oauth_refresh_token** into the fields below.")
                Text("4. Close the private window without logging out. The app renews this sign-in from now on, and a browser renewing it too would sign the app out.")
            }
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: 460)
            if let error = app.signInError {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: 460)
            }
            VStack(spacing: 8) {
                SecureField("oauth_token", text: $token)
                SecureField("oauth_refresh_token", text: $refreshToken)
            }
            .textFieldStyle(.roundedBorder)
            .frame(width: 360)
            .onSubmit(signIn)
            Button("Sign In", action: signIn)
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!canSignIn)
        }
        .padding(40)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func signIn() {
        guard canSignIn else { return }
        app.signIn(token: token, refreshToken: refreshToken)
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
            Button("Use Different Tokens", action: app.signOut)
        }
    }
}

private struct SignInExpiredView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        ContentUnavailableView {
            Label("Your SoundCloud Sign-In Has Expired", systemImage: "person.crop.circle.badge.clock")
        } description: {
            Text("Sign in again with fresh cookies from soundcloud.com.")
        } actions: {
            Button("Sign In Again", action: app.signOut)
                .buttonStyle(.borderedProminent)
        }
    }
}
