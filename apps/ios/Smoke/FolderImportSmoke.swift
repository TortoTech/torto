import Foundation

// swiftc apps/ios/{Sources/FolderImport,Smoke/FolderImportSmoke}.swift -o /tmp/import-smoke
@main
struct FolderImportSmoke {
    static func main() throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let sub = root.appendingPathComponent("one/two")
        try files.createDirectory(at: sub, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        for name in ["book.PDF", "one/two/book.ePub", "one/two/story.FB2.ZIP", "one/other.zip", "book.txt"] {
            try Data([1]).write(to: root.appendingPathComponent(name))
        }
        try files.createSymbolicLink(at: sub.appendingPathComponent("loop"), withDestinationURL: root)
        try files.createSymbolicLink(at: root.appendingPathComponent("link.pdf"),
                                     withDestinationURL: root.appendingPathComponent("book.PDF"))
        let package = sub.appendingPathComponent("comic.epub")
        try files.createDirectory(at: package.appendingPathComponent("META-INF"), withIntermediateDirectories: true)
        try Data([1]).write(to: package.appendingPathComponent("META-INF/container.xml"))
        try Data([1]).write(to: package.appendingPathComponent("hidden.txt"))
        let basic = try FolderScan.read(root, groups: BookFormats.selection(nil))
        precondition(basic.unreadable == 0)
        precondition(basic.books.map(\.lastPathComponent).sorted() == ["book.PDF", "book.ePub", "comic.epub"])
        let failures = (1...12).map {
            ImportFailure(sub.appendingPathComponent("private.EPUB"), root: root,
                          reason: "error in /path", stage: .import, index: $0)
        }
        precondition(failures.first?.name == "one/two/private.EPUB")
        let draft = ImportProblem(summary: "12 failed", failures: failures, folder: true).draft("Folder")
        precondition(draft.contains("#8 EPUB · import") && !draft.contains("#9"))
        precondition(!draft.contains("private") && !draft.contains("/path"))
        let custom = try FolderScan.read(root, groups: BookFormats.selection(["FB2/FBZ", "TXT", "removed"]))
        precondition(custom.books.map(\.lastPathComponent).sorted() == ["book.txt", "story.FB2.ZIP"])
    }
}
