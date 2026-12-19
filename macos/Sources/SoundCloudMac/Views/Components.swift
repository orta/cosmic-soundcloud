// SPDX-License-Identifier: MPL-2.0

import SoundCloudCore
import SwiftUI

/// Square artwork (or a round avatar) that fills whatever frame it's given.
struct ArtworkView: View {
    let url: URL?
    var placeholder = "music.note"
    var cornerRadius: CGFloat = 4
    var circular = false

    @State private var image: NSImage?

    init(url: URL?, placeholder: String = "music.note", cornerRadius: CGFloat = 4, circular: Bool = false) {
        self.url = url
        self.placeholder = placeholder
        self.cornerRadius = cornerRadius
        self.circular = circular
        // Start with the cached image to avoid a placeholder flash while scrolling
        _image = State(initialValue: url.flatMap { ArtworkCache.shared.cachedImage(for: $0) })
    }

    var body: some View {
        Color.clear
            .overlay {
                if let image {
                    Image(nsImage: image)
                        .resizable()
                        .scaledToFill()
                } else {
                    GeometryReader { proxy in
                        ZStack {
                            Rectangle().fill(.quaternary)
                            Image(systemName: placeholder)
                                .font(.system(size: min(proxy.size.width, proxy.size.height) * 0.4))
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .clipShape(circular ? AnyShape(Circle()) : AnyShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)))
            .task(id: url) {
                guard let url else {
                    image = nil
                    return
                }
                if let cached = ArtworkCache.shared.cachedImage(for: url) {
                    image = cached
                    return
                }
                image = nil
                image = await ArtworkCache.shared.image(for: url)
            }
    }
}

/// An album, playlist or track shown as artwork with a title underneath.
/// Clicking the artwork or title plays it; hovering shows a play button. The subtitle sits
/// outside the play button, so it can hold its own controls, such as an `ArtistLink`.
struct CollectionCard<Subtitle: View>: View {
    let title: String
    let artworkURL: URL?
    let isLoading: Bool
    let action: @MainActor () -> Void
    let subtitle: Subtitle

    @State private var isHovering = false

    init(
        title: String,
        artworkURL: URL?,
        isLoading: Bool = false,
        action: @escaping @MainActor () -> Void,
        @ViewBuilder subtitle: () -> Subtitle
    ) {
        self.title = title
        self.artworkURL = artworkURL
        self.isLoading = isLoading
        self.action = action
        self.subtitle = subtitle()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            playButton
            subtitle
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
    }

    private var playButton: some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 6) {
                ArtworkView(url: artworkURL, placeholder: "square.stack", cornerRadius: 8)
                    .aspectRatio(1, contentMode: .fit)
                    .overlay {
                        if isHovering || isLoading {
                            ZStack {
                                Color.black.opacity(0.3)
                                if isLoading {
                                    ProgressView().controlSize(.small).tint(.white)
                                } else {
                                    Image(systemName: "play.circle.fill")
                                        .font(.system(size: 40))
                                        .foregroundStyle(.white)
                                }
                            }
                            .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                    .shadow(color: .black.opacity(0.15), radius: 3, y: 1)
                Text(title)
                    .font(.callout.weight(.medium))
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { isHovering = $0 }
        .help("Play \(title)")
    }
}

extension CollectionCard where Subtitle == Text {
    init(
        title: String,
        subtitle: String,
        artworkURL: URL?,
        isLoading: Bool = false,
        action: @escaping @MainActor () -> Void
    ) {
        self.init(title: title, artworkURL: artworkURL, isLoading: isLoading, action: action) {
            Text(subtitle)
        }
    }
}

/// Grid layout used for albums, playlists and the home page.
struct CardGrid<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        LazyVGrid(
            columns: [GridItem(.adaptive(minimum: 140, maximum: 190), spacing: 20, alignment: .top)],
            alignment: .leading,
            spacing: 24
        ) {
            content
        }
    }
}

struct StatTile: View {
    let value: UInt32
    let label: String

    var body: some View {
        VStack(spacing: 2) {
            Text(Int(value), format: .number)
                .font(.title2.weight(.semibold))
                .monospacedDigit()
            Text(label)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .frame(minWidth: 96)
        .padding(.vertical, 12)
        .padding(.horizontal, 16)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }
}

struct LikeButton: View {
    let track: Track
    @Environment(AppModel.self) private var app

    var body: some View {
        let liked = app.isLiked(track)
        Button {
            app.toggleLike(track)
        } label: {
            Image(systemName: liked ? "heart.fill" : "heart")
                .foregroundStyle(liked ? Color.soundCloud : Color.secondary)
        }
        .buttonStyle(.borderless)
        .help(liked ? "Unlike" : "Like")
        .accessibilityLabel(liked ? "Unlike" : "Like")
    }
}

/// An artist's name that opens their page, underlined on hover.
struct ArtistLink: View {
    let user: TrackUser
    /// Shown instead of the account's name, such as the name Claude gave the artist
    var name: String?
    @Environment(AppModel.self) private var app
    @State private var isHovering = false

    var body: some View {
        Button {
            app.showArtist(user)
        } label: {
            Text(name ?? user.username)
                .underline(isHovering)
                .lineLimit(1)
        }
        .buttonStyle(.plain)
        .foregroundStyle(.secondary)
        .onHover { isHovering = $0 }
        .help("Go to \(user.username)")
    }
}

/// Shared "couldn't load" state with a retry button.
struct LoadErrorView: View {
    let message: String
    let retry: @MainActor () -> Void

    var body: some View {
        ContentUnavailableView {
            Label("Couldn't Load", systemImage: "exclamationmark.triangle")
        } description: {
            Text(message)
        } actions: {
            Button("Try Again", action: retry)
        }
    }
}

/// Context menu actions for an album.
struct AlbumMenuItems: View {
    let album: Album
    /// Offer to go to the artist, where the album isn't already on their page
    var showsArtist = false
    @Environment(AppModel.self) private var app

    var body: some View {
        Button("Play") { app.playCollection(id: album.id) }
        Button("Play Next") { app.queueCollection(id: album.id, next: true) }
        Button("Add to Queue") { app.queueCollection(id: album.id, next: false) }
        DJRequestButton(item: .init(album))
        Divider()
        if showsArtist {
            Button("Go to \(album.user.username)") { app.showArtist(album.user) }
        }
        Button("Ask Claude for Similar Albums") { app.askClaude(.albums, about: album.claudeSeed) }
        if let permalink = album.permalinkUrl {
            Divider()
            Button("Open on SoundCloud") { openOnSoundCloud(permalink) }
        }
    }
}

/// One of a few choices, filled in when it's the one chosen.
struct ChoiceChip: View {
    let title: String
    let isSelected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(title)
                .font(.callout)
                .padding(.horizontal, 10)
                .padding(.vertical, 4)
                .foregroundStyle(isSelected ? Color.white : Color.primary)
                .background(
                    isSelected ? AnyShapeStyle(Color.soundCloud) : AnyShapeStyle(.quaternary.opacity(0.6)),
                    in: Capsule()
                )
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}

/// Lays out its subviews in rows, starting a new row when the next one doesn't fit.
struct FlowLayout: Layout {
    var spacing: CGFloat

    private struct Row {
        var indices: [Int] = []
        var width: CGFloat = 0
        var height: CGFloat = 0
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = rows(of: subviews, fitting: proposal.width ?? .infinity)
        let height = rows.map(\.height).reduce(0, +) + spacing * CGFloat(max(rows.count - 1, 0))
        return CGSize(width: rows.map(\.width).max() ?? 0, height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for row in rows(of: subviews, fitting: bounds.width) {
            var x = bounds.minX
            for index in row.indices {
                let size = subviews[index].sizeThatFits(.unspecified)
                subviews[index].place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
                x += size.width + spacing
            }
            y += row.height + spacing
        }
    }

    private func rows(of subviews: Subviews, fitting width: CGFloat) -> [Row] {
        var rows: [Row] = []
        var row = Row()
        for index in subviews.indices {
            let size = subviews[index].sizeThatFits(.unspecified)
            if !row.indices.isEmpty, row.width + spacing + size.width > width {
                rows.append(row)
                row = Row()
            }
            row.width += (row.indices.isEmpty ? 0 : spacing) + size.width
            row.height = max(row.height, size.height)
            row.indices.append(index)
        }
        if !row.indices.isEmpty { rows.append(row) }
        return rows
    }
}
