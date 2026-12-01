// SPDX-License-Identifier: MPL-2.0

import AppKit

/// SoundCloud serves each artwork/avatar in several sizes, picked by a suffix on the URL.
enum ArtworkSize: String {
    /// 67×67, for small list rows
    case small = "t67x67"
    /// 100×100, what the API returns by default
    case original = "large"
    /// 300×300, for grid cards and headers
    case medium = "t300x300"
    /// 500×500, for Now Playing
    case large = "t500x500"
}

/// Rewrite an artwork URL like `…-large.jpg` to the requested size.
func artworkURL(_ string: String?, size: ArtworkSize) -> URL? {
    guard let string, !string.isEmpty else { return nil }
    return URL(string: string.replacingOccurrences(of: "-large.", with: "-\(size.rawValue)."))
}

/// In-memory image cache, so scrolling back through a list doesn't re-download artwork.
@MainActor
final class ArtworkCache {
    static let shared = ArtworkCache()

    private let images = NSCache<NSURL, NSImage>()
    private var inFlight: [URL: Task<Data?, Never>] = [:]

    func cachedImage(for url: URL) -> NSImage? {
        images.object(forKey: url as NSURL)
    }

    func image(for url: URL) async -> NSImage? {
        if let cached = cachedImage(for: url) {
            return cached
        }
        let task = inFlight[url] ?? Task {
            try? await URLSession.shared.data(from: url).0
        }
        inFlight[url] = task
        let data = await task.value
        inFlight[url] = nil

        guard let data, let image = NSImage(data: data) else { return nil }
        images.setObject(image, forKey: url as NSURL)
        return image
    }
}
