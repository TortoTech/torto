import CoreGraphics
import Foundation

/// Must run on iOS. The macOS bridge smoke uses a different emoji bitmap format.
@main
struct EmojiSmoke {
    static func main() async throws {
        let root = CommandLine.arguments[1]
        try initializeIosCredentialStorage(path: root + "/config/credentials.json")
        let core = try MobileCore(dataDirectory: root)
        let text = "A🎉B"
        let file = URL(fileURLWithPath: root + "/sample.txt")
        try text.write(to: file, atomically: true, encoding: .utf8)
        let books = try await core.importBook(path: file.path)
        let reader = try await core.openBook(id: books[0].id, viewport: Viewport(width: 390, height: 720, scale: 3))
        let hits = try await reader.search(query: text)
        precondition(!hits.isEmpty)
        for mode in [PageTurnMode.horizontal, .vertical, .focus] {
            _ = try await reader.pageTurnMode(mode: mode)
            _ = try await reader.configure(fontSize: mode == .horizontal ? 20 : 32, unified: true, dark: mode != .horizontal)
            let page = try await reader.goToSource(source: hits[0].source)
            precondition(page.info().regions.contains { $0.text == text })
            let raster = try ReaderRaster(page)
            let images = raster.tiles.isEmpty ? [raster.image] : raster.tiles.map(\.image)
            precondition(images.contains(where: hasColor), "Missing color emoji in \(mode)")
            if mode == .focus {
                let selection = try await reader.selectFocusUnit()
                precondition(selection?.text == text)
            }
        }
        try await reader.shutdown()
        print("iOS emoji rendering, search and selection passed")
    }

    // Only the party popper has saturated pixels. A missing glyph, a monochrome
    // box or a blank advance must fail even if search can still find the text.
    private static func hasColor(_ image: CGImage) -> Bool {
        guard let data = image.dataProvider?.data, let pixels = CFDataGetBytePtr(data) else { return false }
        var count = 0
        for i in stride(from: 0, to: CFDataGetLength(data), by: 4) {
            let r = pixels[i], g = pixels[i + 1], b = pixels[i + 2]
            if max(r, g, b) - min(r, g, b) > 80 {
                count += 1
                if count >= 64 { return true }
            }
        }
        return false
    }
}
