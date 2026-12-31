import SwiftUI
import UIKit

@main
struct TortoApp: App {
    @UIApplicationDelegateAdaptor(TortoAppDelegate.self) private var appDelegate
    @StateObject private var library = LibraryModel.shared
    @StateObject private var updates = AppUpdates()
    @AppStorage("interface.theme") private var theme = "system"
    @AppStorage("interface.language") private var language = "system"

    var body: some Scene {
        WindowGroup {
            HomeView(library: library, updates: updates, language: language)
                .environmentObject(updates)
                .preferredColorScheme(theme == "dark" ? .dark : theme == "light" ? .light : nil)
                .tint(MobilePalette.hex(0x078a46))
        }
    }
}

private struct HomeView: View {
    @ObservedObject var library: LibraryModel
    @ObservedObject var updates: AppUpdates
    #if !APP_STORE
    @State private var promptedVersion: String?
    @State private var updatePrompt = false
    #endif
    let language: String
    @Environment(\.scenePhase) private var phase
    @Environment(\.colorScheme) private var scheme
    @State private var selected: BookSummary?
    @State private var shelfImmersive = false
    @State private var importing = false
    @State private var importDestination: ImportDestination?
    @State private var profile = false
    @State private var settings = false
    private struct FeedbackRequest: Identifiable {
        let id = UUID()
        var draft = ""
    }
    @State private var feedback: FeedbackRequest?
    @State private var statistics = false
    @State private var details: BookSummary?
    @State private var openAfterDetails: BookSummary?
    @State private var totals: ReadingStatistics?
    private var palette: MobilePalette { MobilePalette(scheme) }

    #if !APP_STORE
    private var shelfUpdate: String? {
        guard !profile, selected == nil, !settings, feedback == nil, !statistics, details == nil,
              !importing, library.importProblem == nil, !shelfImmersive, !library.working, library.error == nil, phase == .active else { return nil }
        return updates.availableVersion
    }
    #endif

    var body: some View {
        VStack(spacing: 0) {
            if profile {
                HStack {
                    MobileIconButton(icon: "feedback", label: mobileText("反馈问题", "Report an issue")) { feedback = FeedbackRequest() }
                        .disabled(library.core == nil)
                    Spacer()
                    MobileIconButton(icon: "settings", label: mobileText("设置", "Settings")) { settings = true }
                        .disabled(library.core == nil)
                }
                .padding(.horizontal, 4).frame(height: 64)
            }

            Group {
                if profile {
                    ScrollView {
                        MobileGroup {
                            Button { statistics = true } label: {
                                HStack {
                                    VStack(alignment: .leading, spacing: 8) {
                                        Text(mobileText("阅读统计", "Reading statistics")).font(.system(size: 16, weight: .medium))
                                            .padding(.bottom, 4)
                                        VStack(alignment: .leading, spacing: 0) {
                                            Text(totals.map { mobileDuration($0.today) } ?? "—").font(.system(size: 28))
                                            Text(mobileText("今日阅读", "Today")).font(.system(size: 16))
                                        }
                                        if let totals {
                                            Text(mobileText("本周", "This week") + " \(mobileDuration(totals.week)) · " +
                                                 mobileText("{n} 天", "{n} days", "\(totals.days)"))
                                                .font(.system(size: 14))
                                        }
                                    }.frame(maxWidth: .infinity, alignment: .leading)
                                    MobileIcon("next", size: 18)
                                }
                                .padding(20).contentShape(Rectangle())
                            }.buttonStyle(MobileInkButtonStyle()).disabled(library.core == nil)
                        }.padding(.horizontal, 16).padding(.top, 16).padding(.bottom, 24)
                    }
                    .task(id: library.syncRevision) {
                        if let core = library.core { totals = try? await core.statistics() }
                    }
                } else {
                    LibraryShelf(library: library, immersive: $shelfImmersive, selected: $selected, details: $details) { destination in
                        importDestination = destination
                        importing = true
                    }
                }
            }.frame(maxWidth: .infinity, maxHeight: .infinity)

            if profile || !shelfImmersive {
                HStack(spacing: 0) {
                    tab(mobileText("书架", "Library"), icon: "library", selected: !profile) { profile = false }
                    tab(mobileText("我", "Me"), icon: "person", selected: profile) { profile = true }
                }
                .frame(height: 56)
                .background(palette.surface.ignoresSafeArea(edges: .bottom))
                .overlay(alignment: .top) { Rectangle().fill(palette.outline).frame(height: 0.5) }
            }
        }
        .foregroundStyle(palette.ink)
        .background(palette.background.ignoresSafeArea())
        .task {
            await library.refresh()
            if let core = library.core { updates.checkIfNeeded(core) }
            await library.downloadFonts()
        }
        .onChange(of: phase, initial: true) { _, phase in library.cloud.setScene(phase) }
        #if !APP_STORE
        .onChange(of: shelfUpdate, initial: true) { _, version in
            guard let version, version != promptedVersion else { return }
            promptedVersion = version
            updatePrompt = true
        }
        .sheet(isPresented: $updatePrompt) {
            if let core = library.core {
                NavigationStack {
                    ScrollView {
                        VStack(spacing: 14) { AboutUpdates(updates: updates, core: core) }.padding()
                    }
                    .navigationTitle(mobileText("应用更新", "App update"))
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar { Button(mobileText("关闭", "Close")) { updatePrompt = false } }
                }.presentationDetents([.medium, .large])
            }
        }
        #endif
        .accessibilityHidden(importing || library.folderProgress != nil)
        .overlayPreferenceValue(ImportAnchor.self) { anchor in
            ShelfImport(library: library, presented: $importing, destination: $importDestination, anchor: anchor) { draft in
                feedback = FeedbackRequest(draft: draft)
            }
                .foregroundStyle(palette.ink)
        }
        .fullScreenCover(item: $selected, onDismiss: { Task { await library.refresh() } }) { book in
            if let core = library.core { ReaderScreen(core: core, book: book, library: library) }
        }
        .fullScreenCover(isPresented: $settings) {
            if let core = library.core { MobileSettings(core: core, library: library) }
        }
        .fullScreenCover(isPresented: $statistics, onDismiss: openDeferredBook) {
            if let core = library.core {
                ReadingStatisticsSheet(core: core, library: library) { openAfterDetails = $0 }
            }
        }
        .fullScreenCover(item: $feedback) { request in
            if let core = library.core { FeedbackScreen(core: core, initialDescription: request.draft) }
        }
        .fullScreenCover(item: $details, onDismiss: openDeferredBook) { book in
            if let core = library.core {
                BookDetailsScreen(core: core, id: book.id, book: book, coverRevision: library.coverRevision) {
                    openAfterDetails = book
                    details = nil
                }
            }
        }
        .alert("Torto", isPresented: Binding(get: { library.error != nil }, set: { if !$0 { library.error = nil } })) {
            Button("OK", role: .cancel) { library.error = nil }
        } message: { Text(library.error ?? "") }
    }

    private func openDeferredBook() {
        if let openAfterDetails { selected = openAfterDetails; self.openAfterDetails = nil }
    }

    private func tab(_ label: String, icon: String, selected: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            let ink = selected ? palette.active : palette.icon
            VStack(spacing: 2) {
                MobileIcon(icon, tint: ink).frame(width: 44)
                Text(label).font(.system(size: 11)).foregroundStyle(ink)
            }.frame(maxWidth: .infinity, maxHeight: .infinity).contentShape(Rectangle())
        }.buttonStyle(MobileInkButtonStyle()).accessibilityAddTraits(selected ? .isSelected : [])
    }
}

extension BookSummary: Identifiable {}

struct BookCover: View {
    let id: String
    let core: MobileCore?
    var revision = 0
    var placeholderSize: CGFloat = 40
    var shelfStyle = false
    @State private var cover: UIImage?
    private let covers = CoverCache.shared
    @Environment(\.colorScheme) private var scheme
    var body: some View {
        Rectangle().fill(MobilePalette(scheme).cover)
            .aspectRatio(0.7, contentMode: .fit)
            .overlay {
                if let cover {
                    GeometryReader { geometry in
                        Image(uiImage: cover).resizable().scaledToFill()
                            .frame(width: geometry.size.width, height: geometry.size.height).clipped()
                    }
                } else { MobileIcon("book", size: placeholderSize) }
            }
            .clipShape(.rect(cornerRadius: shelfStyle ? 0 : 6))
            .shadow(color: .black.opacity(shelfStyle ? 0 : 0.12), radius: 3, y: 1)
            .accessibilityHidden(true)
            .task(id: "\(id):\(revision)") {
                guard let core else { return }
                let key = "\(id):\(revision)" as NSString
                if let cached = covers.images.object(forKey: key) {
                    cover = cached
                    return
                }
                guard let bytes = try? await core.cover(id: id), !Task.isCancelled else { return }
                let image = await Task.detached(priority: .utility) {
                    UIImage(data: bytes)?.preparingForDisplay()
                }.value
                guard !Task.isCancelled, let image else { return }
                covers.images.setObject(image, forKey: key, cost: (image.cgImage?.bytesPerRow ?? 0) * (image.cgImage?.height ?? 0))
                cover = image
            }
    }
}

@MainActor
private final class CoverCache {
    static let shared = CoverCache()
    let images = NSCache<NSString, UIImage>()

    private init() {
        images.totalCostLimit = 12 * 1024 * 1024
        images.countLimit = 120
    }
}
