import Foundation

enum BookFormats {
    static let groups = ["EPUB", "PDF", "MOBI/AZW/AZW3", "FB2/FBZ", "CBZ", "TXT", "Markdown", "CHM", "LIT"]
    static let preference = "shelf.importFormats"
    static func selection(_ saved: [String]?) -> Set<String> {
        let valid = Set(groups).intersection(saved ?? [])
        return valid.isEmpty ? Set(groups.prefix(2)) : valid
    }

    static func extensions(_ selected: Set<String>) -> Set<String> {
        Set(selected.flatMap { $0 == "Markdown" ? ["md", "markdown", "mdz", "zip"] : $0.lowercased().split(separator: "/").map(String.init) })
    }

    static func isEpubDirectory(_ url: URL) -> Bool {
        url.pathExtension.lowercased() == "epub" &&
            FileManager.default.fileExists(atPath: url.appendingPathComponent("META-INF/container.xml").path)
    }

    static func matches(_ url: URL, extensions: Set<String>) -> Bool {
        if url.lastPathComponent.lowercased().hasSuffix(".fb2.zip") { return extensions.contains("fbz") }
        return extensions.contains(url.pathExtension.lowercased())
    }
}

struct FolderProgress {
    var done = 0
    var total = 0
    var current = ""
    var stopping = false
    var saving = false
}

struct ImportFailure {
    enum Stage: String { case scan, read, `import`, batch, invalidEpub = "invalid_epub", parserPanic = "parser_panic" }
    let name: String
    let reason: String
    let diagnostic: String
    let category: Stage

    init(_ url: URL?, root: URL?, reason: String, stage: Stage, index: Int = 0) {
        self.reason = String(reason.prefix(512))
        if reason.hasPrefix("EPUB parsing failed: invalid EPUB archive") { category = .invalidEpub }
        else if reason == "Book parser encountered an unexpected error" { category = .parserPanic }
        else { category = stage }
        if let root, let url, url.pathComponents.starts(with: root.pathComponents), url != root {
            name = url.pathComponents.dropFirst(root.pathComponents.count).joined(separator: "/")
        } else {
            name = url?.lastPathComponent ?? ""
        }
        // Never include paths, provider messages or unrecognised extensions in feedback.
        if let url, index > 0 {
            let file = url.lastPathComponent.lowercased()
            let ext = ["fb2.zip", "md.zip", "markdown.zip"].first { file.hasSuffix("." + $0) } ?? url.pathExtension.lowercased()
            let format = Self.formats.contains(ext) ? ext.uppercased() : "unknown"
            diagnostic = "#\(index) \(format) · \(category.rawValue)"
        } else {
            diagnostic = stage.rawValue
        }
    }

    private static let formats = BookFormats.extensions(Set(BookFormats.groups)).union(["fb2.zip", "md.zip", "markdown.zip"])
}

struct ImportProblem {
    let summary: String
    let failures: [ImportFailure]
    let folder: Bool

    func draft(_ prefix: String) -> String {
        ([prefix, summary] + failures.prefix(8).map(\.diagnostic)).joined(separator: "\n")
    }
}

struct FolderScan {
    var books: [URL] = []
    var failures: [ImportFailure] = []
    var unreadable: Int { failures.count }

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
                            let name = url.lastPathComponent.lowercased()
                            if name.hasSuffix(".zip") && !name.hasSuffix(".fb2.zip") &&
                                !name.hasSuffix(".md.zip") && !name.hasSuffix(".markdown.zip") { continue }
                            result.books.append(url)
                        }
                    } catch {
                        result.failures.append(ImportFailure(url, root: root, reason: error.localizedDescription, stage: .scan))
                    }
                }
            } catch {
                if directory == root || error is CancellationError { throw error }
                result.failures.append(ImportFailure(directory, root: root, reason: error.localizedDescription, stage: .scan))
            }
        }
        return result
    }
}
