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
    @Published private(set) var folderProgress: FolderProgress?
    @Published var importNotice: String?
    @Published var importProblem: ImportProblem?
    private var folderScan: Task<FolderScan, Error>?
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

    func createImportGroup(_ name: String) async -> String? {
        guard !working, let core else { return nil }
        working = true
        defer { finishLibraryWork() }
        do {
            let created = try await core.createImportGroup(name: name)
            shelf = created.shelf
            return created.id
        } catch {
            self.error = message(error)
            reloadAfterSync = true
            return nil
        }
    }

    func importFolder(_ folder: URL, formats: Set<String>, destination: ImportDestination? = nil) async {
        guard !working, !formats.isEmpty else { return }
        working = true
        folderProgress = FolderProgress()
        importNotice = nil
        UserDefaults.standard.set(Array(formats), forKey: BookFormats.preference)
        let scoped = folder.startAccessingSecurityScopedResource()
        defer {
            if scoped { folder.stopAccessingSecurityScopedResource() }
            folderScan = nil
            folderProgress = nil
            finishLibraryWork()
        }
        do {
            let task = Task.detached(priority: .userInitiated) { try FolderScan.read(folder, groups: formats) }
            folderScan = task
            let scan = try await task.value
            folderScan = nil
            await importDocuments(scan.books, root: folder, scanFailures: scan.failures, destination: destination)
        } catch is CancellationError {
            importNotice = mobileText("已取消", "Cancelled")
        } catch {
            importProblem = ImportProblem(summary: mobileText("1 项无法访问", "1 inaccessible entry"),
                failures: [ImportFailure(folder, root: nil, reason: message(error), stage: .scan)], folder: true)
        }
    }

    func cancelImport() {
        folderProgress?.stopping = true
        folderScan?.cancel()
    }

    func importBooks(_ urls: [URL]) async {
        guard !working else { return }
        working = true
        defer { finishLibraryWork() }
        importNotice = nil
        await importDocuments(urls)
    }

    private func importDocuments(_ urls: [URL], root: URL? = nil, scanFailures: [ImportFailure] = [],
                                 destination: ImportDestination? = nil) async {
        let core: MobileCore
        let batch: MobileFolderImport?
        do { core = try makeCore() }
        catch { self.error = message(error); return }
        do { batch = root != nil && !urls.isEmpty ? try await core.beginFolderImport() : nil }
        catch {
            let failure = ImportFailure(nil, root: root, reason: message(error), stage: .batch)
            importProblem = ImportProblem(summary: mobileText("导入失败", "Import failed"),
                                          failures: scanFailures + [failure], folder: true)
            return
        }
        var failures = scanFailures
        var added = 0, skipped = 0, failed = 0, stagedCount = 0
        var groupFailed = false
        var latest: [BookSummary]?
        for (index, url) in urls.enumerated() {
            if Task.isCancelled || folderProgress?.stopping == true { break }
            if root != nil {
                folderProgress = FolderProgress(done: index, total: urls.count, current: url.lastPathComponent)
            }
            var stage = ImportFailure.Stage.read
            do {
                let staged = try await Task.detached(priority: .userInitiated) { try Self.stage(url, includeImages: root != nil) }.value
                defer { try? FileManager.default.removeItem(at: staged.deletingLastPathComponent()) }
                if Task.isCancelled || folderProgress?.stopping == true { break }
                stage = .import
                if let batch {
                    if try await batch.stageBook(path: staged.path) { stagedCount += 1 }
                    else { skipped += 1 }
                } else {
                    let result = try await core.importBookOutcome(path: staged.path)
                    latest = result.books
                    if result.added { added += 1 } else { skipped += 1 }
                }
            } catch is CancellationError { break }
            catch {
                failed += 1
                failures.append(ImportFailure(url, root: root, reason: message(error), stage: stage, index: index + 1))
            }
        }
        if let batch {
            folderProgress?.saving = true
            do {
                let result = try await batch.finish(destination: destination)
                added = result.addedIds.count
                skipped += stagedCount - added
                groupFailed = result.groupFailed
            } catch {
                failures.append(ImportFailure(nil, root: root, reason: message(error), stage: .batch))
                failed += stagedCount
            }
        }
        if let latest { books = latest }
        var parts: [String] = []
        do {
            if batch != nil && added > 0 { books = try await core.books() }
            shelf = try await core.bookGroups()
        }
        catch {
            failures.append(ImportFailure(nil, root: nil, reason: message(error), stage: .batch))
            parts.append(mobileText("书架刷新失败", "Shelf refresh failed"))
        }
        if folderProgress?.stopping == true { parts.append(mobileText("已取消导入", "Import cancelled")) }
        else if urls.isEmpty && failures.isEmpty { parts.append(mobileText("未找到符合所选格式的书籍", "No books match the selected formats")) }
        if added > 0 {
            if let destination, !groupFailed, failures.isEmpty {
                parts.append(mobileText("已导入 {n} 本至「{n}」", "Imported {n} books into “{n}”", "\(added)", destination.importLabel))
            } else {
                parts.append(mobileText("已导入 {n} 本", "Imported {n} books", "\(added)"))
            }
            if groupFailed {
                parts.append(mobileText("书籍已导入书架，但未能加入分组。", "Could not add the imported books to the group. They are still in your library."))
            }
        }
        if skipped > 0 { parts.append(mobileText("重复 {n} 本", "Skipped {n} duplicates", "\(skipped)")) }
        if failed > 0 { parts.append(mobileText("失败 {n} 本", "{n} failed", "\(failed)")) }
        if !scanFailures.isEmpty { parts.append(mobileText("{n} 项无法访问", "{n} inaccessible entries", "\(scanFailures.count)")) }
        let summary = parts.joined(separator: mobileText("，", ", "))
        if !failures.isEmpty {
            importProblem = ImportProblem(summary: summary, failures: failures, folder: root != nil)
        } else if root != nil {
            importNotice = summary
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
            let summary = mobileText("已移除 {n} / {n} 本书", "Removed {n} of {n} books", "\(removed.count)", "\(ids.count)")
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

    nonisolated static let extensions = BookFormats.extensions(Set(BookFormats.groups))

    // Apply the mobile import limit to the whole package before copying from a file provider.
    nonisolated private static func stagedSize(_ url: URL) throws -> Int {
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .isSymbolicLinkKey, .isRegularFileKey, .fileSizeKey]
        var pending = [url]
        var total = 0
        var count = 0
        while let item = pending.popLast() {
            let info = try item.resourceValues(forKeys: keys)
            guard info.isSymbolicLink != true else { throw ImportError.unsupported }
            if info.isDirectory == true {
                if item == url && !BookFormats.isEpubDirectory(url) { throw ImportError.unsupported }
                let children = try FileManager.default.contentsOfDirectory(at: item, includingPropertiesForKeys: Array(keys))
                count += children.count
                guard count <= 10000 else { throw ImportError.size }
                pending.append(contentsOf: children)
            } else {
                guard info.isRegularFile == true, let bytes = info.fileSize, bytes >= 0,
                      bytes <= 256 * 1024 * 1024 - total else { throw ImportError.size }
                total += bytes
            }
        }
        guard total > 0 else { throw ImportError.size }
        return total
    }

    // Only a folder grant covers sidecars. Never follow a link outside the
    // selected document's directory, even when the app can access that URL.
    nonisolated private static func stageMarkdownImages(_ url: URL, staged: URL) throws {
        let files = FileManager.default
        let root = url.deletingLastPathComponent().resolvingSymlinksInPath()
        let target = staged.deletingLastPathComponent()
        var remaining = 256 * 1024 * 1024
        for path in markdownImagePaths(path: staged.path) {
            try Task.checkCancellation()
            var src = root
            var safe = true
            for part in path.split(separator: "/") {
                src.appendPathComponent(String(part))
                if (try? src.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink) != false {
                    safe = false
                    break
                }
            }
            guard safe, let values = try? src.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]),
                  values.isRegularFile == true, let bytes = values.fileSize,
                  bytes <= min(remaining, 32 * 1024 * 1024) else { continue }
            let dest = target.appendingPathComponent(path)
            do {
                try files.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true)
                try files.copyItem(at: src, to: dest)
                remaining -= bytes
            } catch { continue }
        }
    }

    nonisolated private static func stage(_ url: URL, includeImages: Bool) throws -> URL {
        guard BookFormats.matches(url, extensions: extensions) else {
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
                    let bytes = try stagedSize(readable)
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
            if includeImages && ["md", "markdown"].contains(url.pathExtension.lowercased()) {
                try stageMarkdownImages(url, staged: staged)
            }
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
