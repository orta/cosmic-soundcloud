// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

struct MainView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var app = app
        VStack(spacing: 0) {
            NavigationSplitView {
                SidebarView()
                    .navigationSplitViewColumnWidth(min: 180, ideal: 220, max: 300)
            } detail: {
                DetailView()
            }
            .inspector(isPresented: $app.showQueue) {
                UpcomingView()
                    .inspectorColumnWidth(min: 240, ideal: 300, max: 420)
            }

            Divider()
            PlayerBar()
        }
        .alert(
            app.alert?.title ?? "",
            isPresented: Binding(get: { app.alert != nil }, set: { if !$0 { app.alert = nil } }),
            presenting: app.alert
        ) { _ in
            Button("OK") {}
        } message: { alert in
            Text(alert.message)
        }
    }
}

private struct SidebarView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var app = app
        List(selection: $app.selection) {
            Section("Library") {
                Label("Home", systemImage: "house").tag(SidebarItem.home)
                Label("Feed", systemImage: "dot.radiowaves.up.forward").tag(SidebarItem.feed)
                Label("Likes", systemImage: "heart").tag(SidebarItem.likes)
                Label("History", systemImage: "clock").tag(SidebarItem.history)
                Label("Following", systemImage: "person.2").tag(SidebarItem.following)
            }
            Section("Discover") {
                Label("Search", systemImage: "magnifyingglass").tag(SidebarItem.search)
                Label("Recommendations", systemImage: "sparkles").tag(SidebarItem.recommendations)
                Label("Claude", systemImage: "wand.and.stars").tag(SidebarItem.claude)
            }
            if !app.recentArtists.isEmpty {
                Section("Recent Artists") {
                    ForEach(app.recentArtists) { artist in
                        Label {
                            Text(artist.username)
                        } icon: {
                            ArtworkView(url: artworkURL(artist.avatarUrl, size: .small), placeholder: "person.fill", circular: true)
                                .frame(width: 18, height: 18)
                        }
                        .tag(SidebarItem.artist(artist.id))
                        .contextMenu {
                            Button("Remove from Recent Artists") { app.removeRecentArtist(artist.id) }
                        }
                    }
                }
            }
        }
        .listStyle(.sidebar)
    }
}

private struct DetailView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        Group {
            switch app.selection ?? .home {
            case .home:
                HomeView()
            case .feed:
                FeedView()
            case .likes:
                LikesView()
            case .history:
                HistoryView()
            case .following:
                FollowingView()
            case .search:
                SearchView()
            case .recommendations:
                RecommendationsView()
            case .claude:
                ClaudeView()
            case let .artist(id):
                if let model = app.artistModel(for: id) {
                    ArtistView(model: model).id(id)
                }
            }
        }
        .frame(minWidth: 480, maxWidth: .infinity, maxHeight: .infinity)
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                AccountMenu()
            }
        }
    }
}

private struct AccountMenu: View {
    @Environment(AppModel.self) private var app
    @State private var confirmingSignOut = false

    var body: some View {
        if let me = app.me {
            Menu {
                if let profile = me.permalinkUrl.flatMap(URL.init(string:)) {
                    Link("View Profile on SoundCloud", destination: profile)
                }
                SettingsLink {
                    Text("Settings…")
                }
                Divider()
                Button("Log Out…") { confirmingSignOut = true }
            } label: {
                Label(me.username, systemImage: "person.crop.circle")
            }
            .help("Signed in as \(me.username)")
            .signOutConfirmation(isPresented: $confirmingSignOut)
        }
    }
}

extension View {
    /// Logging out forgets the tokens, which are fiddly to fetch again, so confirm first.
    func signOutConfirmation(isPresented: Binding<Bool>) -> some View {
        modifier(SignOutConfirmation(isPresented: isPresented))
    }
}

private struct SignOutConfirmation: ViewModifier {
    @Binding var isPresented: Bool
    @Environment(AppModel.self) private var app

    func body(content: Content) -> some View {
        content.confirmationDialog("Log out of SoundCloud?", isPresented: $isPresented) {
            Button("Log Out", role: .destructive, action: app.signOut)
        } message: {
            Text("You'll need to copy your tokens from soundcloud.com again to sign back in.")
        }
    }
}
