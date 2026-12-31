import SwiftUI
import UniformTypeIdentifiers

struct ImportAnchor: PreferenceKey {
    static let defaultValue: Anchor<CGRect>? = nil
    static func reduce(value: inout Anchor<CGRect>?, nextValue: () -> Anchor<CGRect>?) {
        value = nextValue() ?? value
    }
}

private struct MenuTip: Shape {
    let center: CGFloat
    func path(in rect: CGRect) -> Path {
        var path = Path()
        path.move(to: CGPoint(x: center - 7, y: 7))
        path.addLine(to: CGPoint(x: center, y: 0))
        path.addLine(to: CGPoint(x: center + 7, y: 7))
        path.closeSubpath()
        return path
    }
}

private struct ImportScroll<Content: View>: View {
    @ViewBuilder var content: () -> Content

    var body: some View {
        ViewThatFits(in: .vertical) {
            content().fixedSize(horizontal: false, vertical: true)
            ScrollView { content() }
        }
    }
}

extension ImportDestination {
    var importLabel: String {
        switch self {
        case .toRead: mobileText("待读", "To Read")
        case .finished: mobileText("已读完", "Finished")
        case let .group(_, name): name
        }
    }
}

struct ShelfImport: View {
    @ObservedObject var library: LibraryModel
    @Binding var presented: Bool
    @Binding var destination: ImportDestination?
    let anchor: Anchor<CGRect>?
    let report: (String) -> Void
    @Environment(\.colorScheme) private var scheme
    @State private var choosingFolder = false
    @State private var picking = false
    @State private var folder: URL?
    @State private var formats = Set<String>()
    @State private var naming = false
    @State private var groupName = ""
    private var palette: MobilePalette { MobilePalette(scheme) }

    var body: some View {
        GeometryReader { proxy in
            if presented || library.folderProgress != nil || library.importProblem != nil {
                ZStack {
                    Color.black.opacity(0.5).ignoresSafeArea().onTapGesture {
                        if library.folderProgress == nil { presented = false; library.importProblem = nil }
                    }
                    if let progress = library.folderProgress {
                        progressCard(progress)
                    } else if let problem = library.importProblem {
                        resultCard(problem)
                    } else if choosingFolder {
                        folderCard()
                    } else {
                        menu(in: proxy)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .accessibilityElement(children: .contain)
                .accessibilityAddTraits(.isModal)
            } else if let message = library.importNotice {
                Text(message).font(.subheadline).foregroundStyle(palette.inverseInk)
                    .padding(.horizontal, 16).padding(.vertical, 12)
                    .background(palette.inverse, in: RoundedRectangle(cornerRadius: 12))
                    .padding(.horizontal, 18).padding(.bottom, 72)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                    .allowsHitTesting(false)
                    .task(id: message) {
                        try? await Task.sleep(for: .seconds(4))
                        if !Task.isCancelled { library.importNotice = nil }
                    }
            }
        }
        .onChange(of: presented) { _, open in
            if open {
                choosingFolder = false
                folder = nil
                library.importNotice = nil
                formats = BookFormats.selection(UserDefaults.standard.stringArray(forKey: BookFormats.preference))
            }
        }
        .onChange(of: library.shelf.groups) { _, groups in
            if presented, case let .group(id, _)? = destination {
                destination = groups.first { $0.id == id }.map { .group(id: $0.id, name: $0.name) }
            }
        }
        .shelfGroupNameAlert(isPresented: $naming, name: $groupName) { name in
            Task {
                if let id = await library.createImportGroup(name),
                   let group = library.shelf.groups.first(where: { $0.id == id }) {
                    destination = .group(id: id, name: group.name)
                }
            }
        }
        .fileImporter(isPresented: $picking, allowedContentTypes: choosingFolder ? [.folder] :
            LibraryModel.extensions.sorted().compactMap { UTType(filenameExtension: $0) } +
                ["org.idpf.epub-folder", "com.apple.ibooks.epub"].compactMap { UTType($0) },
            allowsMultipleSelection: !choosingFolder) { result in
                switch result {
                case .success(let urls):
                    if choosingFolder { folder = urls.first }
                    else { Task { await library.importBooks(urls) } }
                case .failure(let error): library.error = message(error)
                }
            }
    }

    private func menu(in proxy: GeometryProxy) -> some View {
        let button = anchor.map { proxy[$0] }
        let width = min(420, max(0, proxy.size.width - 36))
        let center = button?.midX ?? proxy.size.width / 2
        let left = min(max(18, center - width / 2), proxy.size.width - width - 18)
        let top = (button?.maxY ?? 0) + 6
        let anchored = button != nil && top + 240 <= proxy.size.height
        return VStack(spacing: 0) {
            if anchored {
                MenuTip(center: min(max(20, center - left), width - 20)).fill(palette.surface).frame(height: 7)
            }
            ImportScroll {
                VStack(alignment: .leading, spacing: 0) {
                    Text(mobileText("导入书籍", "Import books")).font(.system(size: 18, weight: .semibold))
                    Text(mobileText("支持 ", "Supports ") + BookFormats.groups.flatMap { $0 == "Markdown" ? ["md", "markdown", "mdz", "zip"] : $0.split(separator: "/").map(String.init) }.joined(separator: " / ").lowercased())
                        .font(.system(size: 13)).foregroundStyle(palette.secondary)
                        .fixedSize(horizontal: false, vertical: true).padding(.top, 8)
                    Rectangle().fill(palette.outline).frame(height: 0.5).padding(.top, 18).padding(.bottom, 6)
                    entry("file", mobileText("从本地文件导入", "Import from files")) {
                        presented = false
                        picking = true
                    }
                    entry("folder", mobileText("从文件夹导入", "Import from folder")) { choosingFolder = true }
                }.padding(.horizontal, 18).padding(.top, 22).padding(.bottom, 10)
            }

            .background(palette.surface, in: RoundedRectangle(cornerRadius: 16))
        }
        .frame(width: width)
        .padding(.top, anchored ? top : 18)
        .padding(.bottom, 18)
        .padding(.leading, left)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: anchored ? .topLeading : .leading)
    }

    private func entry(_ icon: String, _ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                MobileIcon(icon, size: 22, tint: palette.ink)
                Text(title).font(.system(size: 16, weight: .medium))
            }.frame(maxWidth: .infinity, minHeight: 52, alignment: .leading).contentShape(Rectangle())
        }.buttonStyle(MobileInkButtonStyle())
    }

    private func folderCard() -> some View {
        let canImport = !library.working && folder != nil && !formats.isEmpty
        return VStack(alignment: .leading, spacing: 16) {
            Text(mobileText("从文件夹导入", "Import from folder")).font(.system(size: 18, weight: .semibold))
            ImportScroll {
                VStack(alignment: .leading, spacing: 6) {
                    Text(mobileText("文件夹", "Folder")).font(.subheadline).foregroundStyle(palette.secondary)
                    Button { picking = true } label: {
                        HStack(spacing: 8) {
                            MobileIcon("folder", size: 20)
                            Text(folder?.lastPathComponent ?? mobileText("选择一个文件夹", "Choose a folder"))
                                .foregroundStyle(folder == nil ? palette.secondary : palette.ink).lineLimit(1)
                        }.padding(.horizontal, 12).frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
                            .background(palette.subtle, in: RoundedRectangle(cornerRadius: 10))
                    }.buttonStyle(MobileInkButtonStyle())
                    Text(mobileText("文件格式", "File formats")).font(.subheadline).foregroundStyle(palette.secondary)
                        .padding(.top, 10)
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 136), spacing: 8, alignment: .leading)], spacing: 0) {
                        ForEach(BookFormats.groups, id: \.self) { label in
                            let checked = formats.contains(label)
                            Button {
                                if checked { formats.remove(label) } else { formats.insert(label) }
                            } label: {
                                HStack(spacing: 7) {
                                    Image(systemName: checked ? "checkmark.square.fill" : "square")
                                        .font(.system(size: 19)).foregroundStyle(checked ? palette.accent : palette.secondary)
                                    Text(label).font(.system(size: 14)).lineLimit(1).minimumScaleFactor(0.88)
                                }.frame(maxWidth: .infinity, minHeight: 46, alignment: .leading).contentShape(Rectangle())
                            }.buttonStyle(MobileInkButtonStyle()).accessibilityAddTraits(checked ? .isSelected : [])
                        }
                    }
                    groupSelector.padding(.vertical, 6)
                    Text(mobileText("将扫描所选文件夹及其所有子文件夹，导入所有符合所选格式的书籍。",
                                    "Books in the selected formats will be imported from this folder and all its subfolders."))
                        .font(.footnote).foregroundStyle(palette.secondary).fixedSize(horizontal: false, vertical: true)
                }
            }
            actionRow {
                Button(role: .cancel) { presented = false } label: {
                    actionLabel(mobileText("取消", "Cancel")).fontWeight(.semibold)
                }
                Rectangle().fill(palette.outline).frame(width: 0.5, height: 48)
                Button {
                    guard let folder else { return }
                    presented = false
                    Task { [formats, destination] in
                        await library.importFolder(folder, formats: formats, destination: destination)
                    }
                } label: {
                    actionLabel(mobileText("导入", "Import"))
                }
                .accessibilityIdentifier("folder-import-confirm")
                .disabled(!canImport)
            }
        }
        .padding(.horizontal, 20).padding(.top, 20).frame(maxWidth: 420)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 16)).padding(18)
    }

    private var groupSelector: some View {
        let none = mobileText("不分组", "No group")
        return HStack(spacing: 12) {
            Text(mobileText("导入分组", "Import into group")).font(.subheadline).foregroundStyle(palette.secondary)
            Spacer(minLength: 0)
            Menu {
                Picker(mobileText("导入分组", "Import into group"), selection: $destination) {
                    Text(none).tag(ImportDestination?.none)
                    Text(ImportDestination.toRead.importLabel).tag(Optional(ImportDestination.toRead))
                    Text(ImportDestination.finished.importLabel).tag(Optional(ImportDestination.finished))
                    if !library.shelf.groups.isEmpty { Divider() }
                    ForEach(library.shelf.groups, id: \.id) { group in
                        Text(group.name).tag(Optional(ImportDestination.group(id: group.id, name: group.name)))
                    }
                }.pickerStyle(.inline)
                Divider()
                Button {
                    groupName = ""
                    naming = true
                } label: {
                    Label(mobileText("新建分组", "New group"), systemImage: "plus")
                }
            } label: {
                HStack(spacing: 8) {
                    Text(destination?.importLabel ?? none).lineLimit(1)
                    Image(systemName: "chevron.down").font(.caption).foregroundStyle(palette.secondary)
                }
                .font(.subheadline).foregroundStyle(palette.ink)
                .padding(.horizontal, 12).frame(minHeight: 42)
                .overlay(RoundedRectangle(cornerRadius: 10).stroke(palette.outline))
            }
            .menuOrder(.fixed)
            .frame(maxWidth: 160, alignment: .trailing)
            .disabled(library.working)
            .accessibilityIdentifier("folder-import-group")
        }
    }

    private func actionRow<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        VStack(spacing: 0) {
            Rectangle().fill(palette.outline).frame(height: 0.5)
            HStack(spacing: 0, content: content)
                .buttonStyle(MobileInkButtonStyle()).foregroundStyle(palette.accent)
        }.padding(.horizontal, -20)
    }

    private func actionLabel(_ title: String) -> some View {
        Text(title).frame(maxWidth: .infinity, minHeight: 48).contentShape(Rectangle())
    }

    private func failureReason(_ item: ImportFailure) -> String {
        switch item.category {
        case .invalidEpub: mobileText("无法解压 EPUB 文件，请检查文件是否完整。", "Could not unpack the EPUB. Check that the file is complete.")
        case .parserPanic: mobileText("解析书籍时发生异常，已跳过这本书。", "Unexpected parser error. This book was skipped.")
        default: item.reason.isEmpty ? mobileText("无法读取", "Unable to read") : item.reason
        }
    }

    private func failureRows(_ problem: ImportProblem) -> some View {
        ForEach(problem.failures.indices, id: \.self) { index in
            let item = problem.failures[index]
            VStack(alignment: .leading, spacing: 4) {
                Text(item.name.isEmpty ? mobileText("导入任务", "Import task") : item.name)
                    .font(.subheadline.weight(.medium))
                Text(failureReason(item)).font(.footnote).foregroundStyle(palette.secondary)
            }
        }
    }

    private func resultCard(_ problem: ImportProblem) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(mobileText("导入结果", "Import results")).font(.headline)
            Text(problem.summary).font(.subheadline)
            ViewThatFits(in: .vertical) {
                if problem.failures.count <= 3 {
                    VStack(alignment: .leading, spacing: 12) { failureRows(problem) }
                        .fixedSize(horizontal: false, vertical: true)
                }
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 12) { failureRows(problem) }
                }.frame(maxHeight: 280)
            }
            actionRow {
                Button(role: .cancel) { library.importProblem = nil } label: {
                    actionLabel(mobileText("关闭", "Close"))
                }
                Rectangle().fill(palette.outline).frame(width: 0.5, height: 48)
                Button {
                    let prefix = problem.folder ? mobileText("从文件夹导入书籍时出错。", "Error importing books from a folder.")
                        : mobileText("导入本地书籍时出错。", "Error importing local books.")
                    library.importProblem = nil
                    report(problem.draft(prefix))
                } label: {
                    actionLabel(mobileText("上报错误日志", "Report error log")).fontWeight(.semibold)
                }
            }
        }
        .padding(.horizontal, 20).padding(.top, 20).frame(maxWidth: 420)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 16)).padding(18)
    }

    private func progressCard(_ progress: FolderProgress) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(mobileText("正在导入书籍", "Importing books")).font(.headline)
            if progress.saving { Text(mobileText("正在保存…", "Saving…")) }
            else if progress.stopping { Text(mobileText("正在取消…", "Cancelling…")) }
            else if progress.total == 0 { Text(mobileText("正在扫描文件夹…", "Scanning folder…")) }
            else {
                ProgressView(value: Double(progress.done), total: Double(progress.total))
                Text("\(progress.done) / \(progress.total)")
                Text(progress.current).lineLimit(1).foregroundStyle(palette.secondary)
            }
            actionRow {
                Button(role: .cancel) { library.cancelImport() } label: {
                    actionLabel(mobileText("取消", "Cancel"))
                }.disabled(progress.stopping || progress.saving)
            }
        }.padding(.horizontal, 20).padding(.top, 20).frame(maxWidth: 360)
            .background(palette.surface, in: RoundedRectangle(cornerRadius: 16)).padding(.horizontal, 18)
    }
}
