import CoreFoundation
import CoreGraphics
import Foundation

@main
struct BridgeSmoke {
    static func main() async throws {
        let args = CommandLine.arguments
        precondition(args.count == 4)
        let root = args[1], mode = args[2], fixture = args[3]
        try initializeIosCredentialStorage(path: root + "/config/credentials.json")
        let core = try MobileCore(dataDirectory: root)
        let phone = Viewport(width: 390, height: 720, scale: 2)
        let tablet = Viewport(width: 820, height: 1040, scale: 2)
        if mode == "update" {
            try await verifyUpdateBridge(core, root: root)
        } else if mode == "write" {
            let result = try await core.importBookOutcome(path: fixture)
            let duplicate = try await core.importBookOutcome(path: fixture)
            precondition(result.added && !duplicate.added)
            let books = result.books
            precondition(books.count == 1)
            let ids = [books[0].id]
            let created = try await core.createBookGroup(name: "Test")
            let group = created.groups[0].id
            _ = try await core.renameBookGroup(id: group, name: "Renamed")
            _ = try await core.setBooksGroup(bookIds: ids, groupId: group)
            let shelf = try await core.setShelfToRead(ids: ids, enabled: true)
            let matches = try await shelfResults(books: books, shelf: shelf, order: .recent,
                filter: .toRead, group: group, query: books[0].title)
            precondition(matches.map(\.id) == ids && shelf.groups[0].name == "Renamed")
            let removed = try await core.deleteBookGroup(id: group)
            precondition(removed.groups.isEmpty && removed.assignments[ids[0]] == nil)
            _ = try await core.setShelfToRead(ids: ids, enabled: false)
            let finished = try await core.setShelfFinished(ids: ids, finished: true)
            precondition(finished.finishedIds.contains(ids[0]))
            _ = try await core.setShelfFinished(ids: ids, finished: false)
            let reader = try await core.openBook(id: books[0].id, viewport: phone)
            let initialOptions = try await core.aiOptions()
            let toggled = try await reader.setAiLayoutEnabled(enabled: !initialOptions.layoutEnabled)
            let stored = try await core.aiOptions()
            precondition(toggled.layoutEnabled != initialOptions.layoutEnabled && stored == toggled)
            let emptyCache = try await reader.layoutCacheGeneration()
            precondition(emptyCache == nil)
            _ = try await reader.setAiLayoutEnabled(enabled: initialOptions.layoutEnabled)
            let vertical = try await reader.pageTurnMode(mode: .vertical).info()
            precondition(vertical.vertical && vertical.isScroll && vertical.focusBounds.isEmpty)
            let moved = try await reader.scrollBy(delta: 30).info()
            precondition(moved.vertical && moved.scrollContext == vertical.scrollContext)
            _ = try await reader.scrollBy(delta: -30)
            let horizontal = try await reader.pageTurnMode(mode: .horizontal).info()
            precondition(!horizontal.vertical && !horizontal.isScroll)
            let initial = try await reader.pageTurnMode(mode: .focus).info()
            let feedback = try await core.openFeedback(reader: reader, environment: FeedbackEnvironment(
                osVersion: "test", device: "test", arch: "arm64", width: phone.width, height: phone.height, scale: phone.scale))
            let excluded = try await feedback.setIncludeSectionArchive(include: false)
            precondition(excluded.hasSectionArchive && !excluded.includeSectionArchive)
            let included = try await feedback.setIncludeSectionArchive(include: true)
            precondition(included.includeSectionArchive)
            _ = try await feedback.setIncludeSectionArchive(include: false)
            let attached = try await feedback.setEbook(path: fixture, name: URL(fileURLWithPath: fixture).lastPathComponent)
            precondition(attached.ebookLabel != nil)
            let suggestion = try await feedback.edit(kind: "feature", description: "Test feature with an attached book")
            precondition(suggestion.ebookLabel == attached.ebookLabel && !suggestion.includeSectionArchive)
            let withoutEbook = try await feedback.setEbook(path: nil, name: "")
            precondition(withoutEbook.ebookLabel == nil)
            let options = try await core.aiOptions()
            var enabled = options
            enabled.webSearchEnabled = true
            enabled.webSearchMode = "external"
            enabled.webSearchKind = "searxng"
            enabled.webSearchEndpoint = "https://example.invalid/search"
            _ = try await core.saveAiOptions(options: enabled)
            let saved = try await core.aiOptions()
            precondition(saved.webSearchEnabled && saved.webSearchKind == "searxng" &&
                         saved.webSearchEndpoint == enabled.webSearchEndpoint)
            _ = try await core.saveAiOptions(options: options)
            print("Verified feedback attachment choice and web search settings without sending requests")
            precondition(initial.isScroll && !initial.regions.isEmpty && !initial.focusBounds.isEmpty)
            let next = try await reader.turnReadingUnit(forward: true)
            let info = next.info()
            precondition(info.section != initial.section || info.activeTocId != initial.activeTocId)
            let region = try focusedRegion(info)
            try await reader.selectionMode(mode: "paragraph")
            let bounds = region.bounds[0]
            let x = bounds.x + bounds.width / 2, y = bounds.y + bounds.height / 2
            if let selection = try await reader.select(x: x, y: y, endX: x, endY: y) {
                precondition(!selection.text.isEmpty)
                let notes = try await reader.saveAnnotation(note: "iOS smoke note")
                precondition(notes.contains { $0.note == "iOS smoke note" })
            } else { throw SmokeError.selection }
            let original = try await reader.focusThoughtIds()
            precondition(original.count == 1)
            _ = try await reader.setFocusHighlight(enabled: true)
            let marked = try await reader.page().info()
            precondition(!marked.marks.isEmpty && !marked.thoughtMarks.isEmpty)
            _ = try await reader.setFocusHighlight(enabled: false)
            guard let selected = try await reader.selectFocusUnit() else { throw SmokeError.selection }
            precondition(!selected.text.isEmpty)
            _ = try await reader.saveAnnotation(note: "Second thought")
            let overlap = try await reader.focusThoughtIds()
            precondition(overlap.count == 2)
            let touch = try await reader.activate(x: x, y: y)
            precondition(Set(touch.target.split(separator: ",").map(String.init)) == Set(overlap))
            _ = try await reader.deleteAnnotations(ids: overlap.filter { !original.contains($0) })
            let remaining = try await reader.focusThoughtIds()
            precondition(remaining == original)
            print("Verified duplicate import, groups, shelf status, highlights and overlapping thoughts")
            try Data(region.text.utf8).write(to: URL(fileURLWithPath: root + "/expected.txt"))
            // The image must still be readable after the Rust session and its
            // page wrapper release their own references.
            let raster = try await detachedRaster(reader)
            try await reader.shutdown()
            let data = raster.image.dataProvider?.data
            precondition(data.map { CFDataGetLength($0) } == raster.image.width * raster.image.height * 4)
            print("Imported and rendered EPUB, advanced section, saved note, retained pixels after shutdown")
        } else {
            let books = try await core.books()
            precondition(books.count == 1)
            let reader = try await core.openBook(id: books[0].id, viewport: tablet)
            let page = try await reader.focusMode(enabled: true)
            let expected = try String(contentsOfFile: root + "/expected.txt", encoding: .utf8)
            let restored = try focusedRegion(page.info())
            precondition(restored.text == expected, "The source position changed across restart and width")
            let notes = try await reader.annotations()
            precondition(notes.contains { $0.note == "iOS smoke note" })
            let resized = try await reader.resize(viewport: phone)
            let resizedRegion = try focusedRegion(resized.info())
            precondition(resizedRegion.text == expected, "The source position changed during resize")
            try await reader.shutdown()
            print("Restored the same focused text and note in a new process at iPad width; resize preserved it")
            try await verifyFolderImport(core, root: root, fixture: fixture, existing: books[0].id)
        }
    }

    private static func verifyFolderImport(_ core: MobileCore, root: String, fixture: String,
                                           existing: String) async throws {
        let original = try await core.createImportGroup(name: "Original")
        _ = try await core.setBooksGroup(bookIds: [existing], groupId: original.id)
        let target = try await core.createImportGroup(name: "Folder")
        precondition(target.shelf.groups.contains { $0.id == target.id })
        let file = URL(fileURLWithPath: root + "/temporary.txt")
        try Data("A new book from a file provider.".utf8).write(to: file)
        let batch = try await core.beginFolderImport()
        let duplicate = try await batch.stageBook(path: fixture)
        let newBook = try await batch.stageBook(path: file.path)
        precondition(!duplicate && newBook)
        try FileManager.default.removeItem(at: file)
        let destination = ImportDestination.group(id: target.id, name: "Folder")
        let result = try await batch.finish(destination: destination)
        precondition(result.addedIds.count == 1 && !result.groupFailed)
        let shelf = try await core.bookGroups()
        precondition(shelf.assignments[existing] == original.id)
        precondition(shelf.assignments[result.addedIds[0]] == target.id)

        var statusIDs = [String]()
        for status in [ImportDestination.toRead, .finished] {
            let pending = try await core.beginFolderImport()
            let duplicate = try await pending.stageBook(path: fixture)
            precondition(!duplicate)
            try Data("Status book \(statusIDs.count)".utf8).write(to: file)
            _ = try await pending.stageBook(path: file.path)
            let added = try await pending.finish(destination: status)
            precondition(!added.groupFailed && added.addedIds.count == 1)
            statusIDs.append(added.addedIds[0])
        }
        let updated = try await core.bookGroups()
        precondition(updated.assignments[existing] == original.id)
        precondition(updated.toReadIds.contains(existing) == shelf.toReadIds.contains(existing))
        precondition(updated.finishedIds.contains(existing) == shelf.finishedIds.contains(existing))
        precondition(statusIDs.filter(updated.toReadIds.contains) == [statusIDs[0]])
        precondition(statusIDs.filter(updated.finishedIds.contains) == [statusIDs[1]])
        precondition(statusIDs.allSatisfy { updated.assignments[$0] == nil })

        let interrupted = try await core.beginFolderImport()
        try Data("Book imported while its group was deleted.".utf8).write(to: file)
        _ = try await interrupted.stageBook(path: file.path)
        _ = try await core.deleteBookGroup(id: target.id)
        let retained = try await interrupted.finish(destination: destination)
        precondition(retained.groupFailed && retained.addedIds.count == 1)
        let saved = try await core.books()
        precondition(saved.contains { $0.id == retained.addedIds[0] })
        print("Verified folder import into To Read, Finished and custom groups, duplicate preservation and deleted destination recovery")
    }

    private static func verifyUpdateBridge(_ core: MobileCore, root: String) async throws {
        let version = "0.10.0"
        let name = "Torto-\(version)-ios-arm64.ipa"
        let bytes = Data("fixture IPA bytes".utf8)
        let folder = URL(fileURLWithPath: root).appendingPathComponent("cache/updates/\(version)")
        let package = folder.appendingPathComponent(name)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try bytes.write(to: package)
        let token = String(decoding: try JSONSerialization.data(withJSONObject: [
            "version": version, "notes": "", "asset": [
                "name": name,
                "url": "https://github.com/TortoTech/torto/releases/download/v\(version)/\(name)",
                "github_asset_id": 72, "size": bytes.count,
                "sha256": "111c755e4ad459fbe0fb98275430f9ef957a4c3d8102e16a9569c4bc9b7c792a",
            ],
        ]), as: UTF8.self)
        let stopped = ChatRequest()
        stopped.cancel()
        do {
            _ = try await core.downloadUpdate(token: token, abi: "ios-arm64", request: stopped)
            throw SmokeError.expectedCancellation
        } catch is CoreError {
            // A stopped request must not deliver a verified package to Swift.
        }
        let path = try await core.downloadUpdate(token: token, abi: "ios-arm64", request: ChatRequest())
        let verified = try Data(contentsOf: URL(fileURLWithPath: path))
        precondition(path == package.path && verified == bytes)
        print("Cancelled an iOS update and returned the verified IPA through the Swift bridge")
    }

    private static func detachedRaster(_ reader: MobileReader) async throws -> ReaderRaster {
        try ReaderRaster(await reader.page())
    }

    private static func focusedRegion(_ info: PageInfo) throws -> TextRegion {
        guard let first = info.focusBounds.first,
              let region = info.regions.first(where: { r in r.bounds.contains { b in
                  min(b.y + b.height, first.y + first.height) > max(b.y, first.y)
              } }), !region.bounds.isEmpty else { throw SmokeError.focus }
        return region
    }

    enum SmokeError: Error { case focus, selection, expectedCancellation }
}
