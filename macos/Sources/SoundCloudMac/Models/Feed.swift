// SPDX-License-Identifier: MPL-2.0

import Observation

/// A paginated list from the SoundCloud API (likes, history, an artist's tracks, search results).
///
/// SoundCloud pages with an opaque `next_href`: `fetch(nil)` gets the first page, and
/// `fetch(nextHref)` each following one until it comes back `nil`.
@MainActor @Observable
final class Feed<Item: Sendable> {
    typealias Page = (items: [Item], next: String?)
    typealias Fetch = @Sendable (_ nextHref: String?) async throws -> Page

    private(set) var items: [Item] = []
    private(set) var isLoading = false
    /// The first page has been requested and answered (successfully or not).
    private(set) var hasLoaded = false
    private(set) var errorMessage: String?
    private(set) var hasMore = false

    /// Called with each page as it arrives.
    @ObservationIgnored var onPageLoaded: (([Item]) -> Void)?

    @ObservationIgnored private var nextHref: String?
    @ObservationIgnored private let fetch: Fetch

    init(fetch: @escaping Fetch) {
        self.fetch = fetch
    }

    /// A feed with nothing in it, used while signed out.
    static var empty: Feed<Item> {
        Feed { _ in ([], nil) }
    }

    func loadIfNeeded() async {
        guard !hasLoaded, !isLoading else { return }
        await load(from: nil)
    }

    func loadMore() async {
        guard let nextHref, !isLoading else { return }
        await load(from: nextHref)
    }

    func reload() async {
        guard !isLoading else { return }
        items = []
        nextHref = nil
        hasMore = false
        hasLoaded = false
        await load(from: nil)
    }

    private func load(from href: String?) async {
        isLoading = true
        defer { isLoading = false }
        do {
            let page = try await fetch(href)
            items.append(contentsOf: page.items)
            nextHref = page.next
            hasMore = page.next != nil
            errorMessage = nil
            onPageLoaded?(page.items)
        } catch {
            errorMessage = error.localizedDescription
        }
        hasLoaded = true
    }
}
