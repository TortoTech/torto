import Foundation
import SwiftUI

/// The Rust environment is process-wide. A failed shelf refresh must not
/// reinitialize its paths or credential store.
@MainActor
final class LibraryModel: ObservableObject {
    static let shared = LibraryModel()
    @Published private(set) var books: [BookSummary] = []
    @Published private(set) var shelf = BookGroupsSnapshot(groups: [], assignments: [:], toReadIds: [], finishedIds: [])
    @Published private(set) var core: MobileCore?
    @Published private(set) var working = false
    @Published var error: String?
    @Published private(set) var syncRevision = 0
    @Published private(set) var coverRevision = 0
    @Published private(set) var fontsReady = false
    @Published private(set) var downloadedFonts = 0
    @Published private(set) var fontsDownloading = false
    private var triedFonts = false
    lazy var cloud = CloudSyncCoordinator(library: self)
    private var syncRefresh: Task<Void, Never>?
    private var reloadAfterSync = false
    private var loadingSyncedBooks = false

    func syncChanged(covers: Bool, reloadBooks: Bool) {
        if covers { coverRevision &+= 1 }
        reloadAfterSync = reloadAfterSync || reloadBooks
        guard syncRefresh == nil else { return }
        syncRefresh = Task {
            try? await Task.sleep(for: .milliseconds(250))
            syncRefresh = nil
            syncRevision &+= 1
            await refreshAfterSync()
        }
    }

    private func refreshAfterSync() async {
        guard reloadAfterSync, let core, !working, !loadingSyncedBooks else { return }
        loadingSyncedBooks = true
        defer {
            loadingSyncedBooks = false
            if reloadAfterSync, !working { Task { await refreshAfterSync() } }
        }
        reloadAfterSync = false
        let generation = shelfGeneration
        guard let updated = try? await core.books(), let groups = try? await core.bookGroups() else { return }
        guard !working, generation == shelfGeneration else { reloadAfterSync = true; return }
        books = updated
        shelf = groups
    }

    private var shelfGeneration = 0

    private func finishLibraryWork() {
        shelfGeneration &+= 1
        working = false
        if reloadAfterSync { Task { await refreshAfterSync() } }
    }

    func downloadFonts(retry: Bool = false) async {
        guard (!triedFonts || retry), !fontsDownloading, let core else { return }
        fontsDownloading = true
        defer { fontsDownloading = false }
        triedFonts = true
        if let report = try? await core.downloadReadingFonts() {
            fontsReady = report.ready
            downloadedFonts = Int(report.downloaded)
        }
    }

    func refresh() async {
        guard !working else { return }
        working = true
        defer { finishLibraryWork() }
        do {
            let core = try makeCore()
            books = try await core.books()
            shelf = try await core.bookGroups()
        } catch { self.error = message(error) }
    }

    func importBooks(_ urls: [URL]) async {
        guard !working else { return }
        working = true
        defer { finishLibraryWork() }
        var failures: [String] = []
        var added = 0, skipped = 0
        do {
            let core = try makeCore()
            for url in urls {
                if Task.isCancelled { break }
                do {
                    let staged = try await Task.detached(priority: .userInitiated) {
                        try Self.stage(url)
                    }.value
                    defer { try? FileManager.default.removeItem(at: staged.deletingLastPathComponent()) }
                    let result = try await core.importBookOutcome(path: staged.path)
                    books = result.books
                    if result.added { added += 1 } else { skipped += 1 }
                } catch { failures.append("\(url.lastPathComponent): \(message(error))") }
            }
            shelf = try await core.bookGroups()
        } catch { self.error = message(error); return }
        if !failures.isEmpty {
            let summary = mobileText("新增 \(added) 本，已存在 \(skipped) 本，失败 \(failures.count) 本",
                                     "Added \(added), already on shelf \(skipped), failed \(failures.count)")
            error = ([summary] + failures).joined(separator: "\n")
        }
    }

    func applyShelfChange(_ change: @escaping (MobileCore) async throws -> BookGroupsSnapshot) async -> Bool {
        guard !working, let core else { return false }
        working = true
        defer { finishLibraryWork() }
        do {
            shelf = try await change(core)
            return true
        } catch {
            self.error = message(error)
            reloadAfterSync = true
            return false
        }
    }

    /// Return only confirmed removals so the remaining selection can be retried.
    func removeBooks(_ ids: [String]) async -> Set<String> {
        guard !working, let core else { return [] }
        working = true
        defer { finishLibraryWork() }
        var removed = Set<String>()
        var firstFailure: String?
        for id in ids {
            do {
                try await core.removeBook(id: id)
                removed.insert(id)
            } catch {
                if firstFailure == nil { firstFailure = message(error) }
            }
        }
        do {
            books = try await core.books()
            shelf = try await core.bookGroups()
        } catch {
            books.removeAll { removed.contains($0.id) }
            reloadAfterSync = true
            if firstFailure == nil { firstFailure = message(error) }
        }
        if let firstFailure {
            let summary = mobileText("已移除 \(removed.count) / \(ids.count) 本书",
                                     "Removed \(removed.count) of \(ids.count) books")
            error = summary + "\n" + firstFailure
        }
        return removed
    }

    func makeCore() throws -> MobileCore {
        if let core { return core }
        let files = FileManager.default
        let base = try files.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                 appropriateFor: nil, create: true)
        let root = base.appendingPathComponent("Torto", isDirectory: true)
        var privateConfig = root.appendingPathComponent("config", isDirectory: true)
        try files.createDirectory(at: privateConfig, withIntermediateDirectories: true)
        // Allow system-scheduled sync after the first device unlock, while
        // keeping the local credentials protected before that unlock.
        for name in ["", "credentials.json", "credentials.lock", "webdav-sync.json", "cloud-schedule-v1.json"] {
            let url = name.isEmpty ? privateConfig : privateConfig.appendingPathComponent(name)
            if files.fileExists(atPath: url.path) {
                try files.setAttributes([.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication],
                                        ofItemAtPath: url.path)
            }
        }
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try privateConfig.setResourceValues(values)
        var cache = root.appendingPathComponent("cache", isDirectory: true)
        try files.createDirectory(at: cache, withIntermediateDirectories: true)
        try cache.setResourceValues(values)
        let newCore = try MobileCore(dataDirectory: root.path)
        try initializeIosCredentialStorage(path: privateConfig.appendingPathComponent("credentials.json").path)
        core = newCore
        cloud.coreReady(newCore)
        return newCore
    }

    nonisolated static let extensions: Set<String> = ["epub", "pdf", "mobi", "azw", "azw3", "fb2", "fbz", "cbz", "chm", "lit", "txt"]

    nonisolated private static func stage(_ url: URL) throws -> URL {
        guard extensions.contains(url.pathExtension.lowercased()) else {
            throw ImportError.unsupported
        }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let files = FileManager.default
        let folder = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let staged = folder.appendingPathComponent(url.lastPathComponent)
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        do {
            var coordinationError: NSError?
            var copyResult: Result<Void, Error>?
            NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &coordinationError) { readable in
                copyResult = Result {
                    let metadata = try readable.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                    guard metadata.isRegularFile == true, let bytes = metadata.fileSize,
                          bytes > 0, bytes <= 256 * 1024 * 1024 else { throw ImportError.size }
                    let capacity = try? folder.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey])
                    if let freeBytes = capacity?.volumeAvailableCapacityForImportantUsage, freeBytes < Int64(bytes) {
                        throw ImportError.insufficientSpace
                    }
                    try files.copyItem(at: readable, to: staged)
                }
            }
            if let coordinationError { throw coordinationError }
            guard let copyResult else { throw ImportError.unavailable }
            try copyResult.get()
            return staged
        } catch {
            try? files.removeItem(at: folder)
            throw error
        }
    }

    enum ImportError: LocalizedError {
        case unsupported, size, unavailable, insufficientSpace
        var errorDescription: String? {
            switch self {
            case .unsupported: String(localized: "This book format is not supported.")
            case .size: String(localized: "Select a book file no larger than 256 MB.")
            case .insufficientSpace: mobileText("设备空间不足，无法导入此书。", "There isn’t enough space to import this book.")
            case .unavailable: String(localized: "The selected file could not be read.")
            }
        }
    }
}
