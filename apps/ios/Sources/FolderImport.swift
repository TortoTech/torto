import Foundation

enum BookFormats {
    static let groups = ["EPUB", "PDF", "MOBI/AZW/AZW3", "FB2/FBZ", "CBZ", "TXT", "CHM", "LIT"]
    static let preference = "shelf.importFormats"
    static func selection(_ saved: [String]?) -> Set<String> {
        let valid = Set(groups).intersection(saved ?? [])
        return valid.isEmpty ? Set(groups.prefix(2)) : valid
    }

    static func extensions(_ selected: Set<String>) -> Set<String> {
        Set(selected.flatMap { $0.lowercased().split(separator: "/").map(String.init) })
    }

    static func isEpubDirectory(_ url: URL) -> Bool {
        url.pathExtension.lowercased() == "epub" &&
            FileManager.default.fileExists(atPath: url.appendingPathComponent("META-INF/container.xml").path)
    }

    static func matches(_ url: URL, extensions: Set<String>) -> Bool {
        extensions.contains(url.pathExtension.lowercased()) ||
            (extensions.contains("fbz") && url.lastPathComponent.lowercased().hasSuffix(".fb2.zip"))
    }
}

struct FolderProgress {
    var done = 0
    var total = 0
    var current = ""
    var stopping = false
}

struct FolderScan {
    var books: [URL] = []
    var unreadable = 0

    // Enumerate metadata only. File coordination and staging happen one book at a time.
    static func read(_ root: URL, groups: Set<String>) throws -> FolderScan {
        let extensions = BookFormats.extensions(groups)
        let keys: Set<URLResourceKey> = [.isRegularFileKey, .isSymbolicLinkKey, .isDirectoryKey]
        var result = FolderScan()
        var pending = [root]
        while let directory = pending.popLast() {
            try Task.checkCancellation()
            if BookFormats.isEpubDirectory(directory) {
                if extensions.contains("epub") { result.books.append(directory) }
                continue
            }
            do {
                let items = try FileManager.default.contentsOfDirectory(
                    at: directory, includingPropertiesForKeys: Array(keys))
                for url in items {
                    try Task.checkCancellation()
                    do {
                        let values = try url.resourceValues(forKeys: keys)
                        if values.isSymbolicLink == true { continue }
                        if values.isDirectory == true {
                            pending.append(url)
                        } else if values.isRegularFile == true && BookFormats.matches(url, extensions: extensions) {
                            result.books.append(url)
                        }
                    } catch { result.unreadable += 1 }
                }
            } catch {
                if directory == root || error is CancellationError { throw error }
                result.unreadable += 1
            }
        }
        return result
    }
}
