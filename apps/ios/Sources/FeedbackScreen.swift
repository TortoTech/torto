import UniformTypeIdentifiers
import PhotosUI
import SwiftUI
import ImageIO
import UIKit

struct FeedbackScreen: View {
    let core: MobileCore
    var reader: MobileReader? = nil
    var initialDescription = ""
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme
    @Environment(\.displayScale) private var scale
    @FocusState private var focused: Bool
    @State private var session: MobileFeedback?
    @State private var report: FeedbackState?
    @State private var kind = "bug"
    @State private var draft = ""
    @State private var choosingPhotos = false
    @State private var choosingEbook = false
    @State private var photos: [PhotosPickerItem] = []
    @State private var busy = false
    @State private var error: String?
    @State private var saveTask: Task<Void, Never>?
    @State private var waiting = false
    @State private var confirmPublication = false
    @State private var previewIndex: UInt32?
    @State private var preview: CGImage?

    var body: some View {
        let palette = MobilePalette(scheme)
        let validation = validateFeedbackDescription(description: draft)
        GeometryReader { geometry in
            VStack(spacing: 0) {
                MobileHeader(title: mobileText("反馈问题", "Report an issue"), backIcon: "expand", back: close).disabled(busy)
                SettingsScroll {
                    if report?.status == "submitted" {
                        Text(mobileText("反馈已提交，感谢你的帮助", "Feedback submitted. Thank you.")).font(.system(size: 16, weight: .semibold))
                        if let url = report?.issueUrl.flatMap(URL.init(string:)), url.scheme == "https" {
                            Link(mobileText("查看反馈", "View issue"), destination: url)
                        }
                    } else if let report {
                        HStack(spacing: 12) {
                            category("bug", mobileText("缺陷", "Bug"))
                            category("feature", mobileText("功能", "Feature"))
                        }.disabled(report.locked || busy)
                        VStack(alignment: .leading, spacing: 4) {
                            let hint = kind == "bug" ? mobileText("发生了什么？如何重现？\n若涉及电子书打开问题、加载问题，请在附件添加电子书，这样问题会被更快解决。", "What happened? How can we reproduce it?\nIf a book won’t open or load, attach it to help us resolve the issue faster.") :
                                mobileText("希望增加什么功能？", "What feature would help?")
                            TextField("", text: $draft, axis: .vertical)
                                .focused($focused).lineLimit(1...12)
                                .overlay(alignment: .topLeading) {
                                    if draft.isEmpty {
                                        Text(hint).foregroundStyle(.placeholder).fixedSize(horizontal: false, vertical: true)
                                            .allowsHitTesting(false)
                                    }
                                }
                                .font(.system(size: 16)).padding(16)
                                .frame(maxWidth: .infinity, minHeight: 180, alignment: .topLeading)
                                .background(palette.surface, in: .rect(cornerRadius: 5))
                                .overlay { RoundedRectangle(cornerRadius: 5).strokeBorder(focused ? palette.accent : palette.controlOutline) }
                                .accessibilityLabel(mobileText("反馈内容", "Feedback description"))
                                .accessibilityHint(draft.isEmpty ? hint : "")
                                .disabled(report.locked || busy)
                            Text(mobileText("至少 10 个非空白字符", "At least 10 non-whitespace characters") + " · \(validation.count)/5000")
                                .font(.system(size: 12)).foregroundStyle(validation.count > 5000 ? .red : palette.secondary)
                                .padding(.horizontal, 16)
                        }
                        if kind == "bug", report.hasSectionArchive || report.includeSectionArchive {
                            MobileToggle(title: report.includesPdfPage ? mobileText("附上当前 PDF 页", "Include current PDF page") : mobileText("附上当前小节内容", "Include current section"),
                                         description: report.includesPdfPage ? mobileText("此页和可见批注会随反馈公开，请确认可以分享。", "This page and visible annotations will be public. Only include content you can share.") : mobileText("小节正文会随反馈提交，请确认可以分享。", "The section text will be sent with your report. Only include content you can share."),
                                         value: Binding(get: { report.includeSectionArchive }, set: { include in
                                perform { try await $0.setIncludeSectionArchive(include: include) }
                            })).disabled(report.locked || busy)
                        }
                        attachments(report)
                    }
                }
                VStack(spacing: 8) {
                    if let error { Text(error).font(.footnote).foregroundStyle(.red) }
                    if waiting { Text(mobileText("请稍后重试", "Please retry later")).font(.footnote) }
                    Button {
                        if report?.status == "submitted" { dismiss() } else { confirmPublication = true }
                    } label: {
                        Text(report?.status == "submitted" ? mobileText("完成", "Done") :
                             busy ? mobileText("处理中…", "Working…") : report?.locked == true ? mobileText("重试", "Retry") : mobileText("提交", "Submit"))
                            .frame(maxWidth: .infinity, minHeight: 28)
                    }.buttonStyle(.borderedProminent)
                        .disabled(report == nil || busy || waiting || report?.status != "submitted" && !validation.valid)
                }.padding(16).background(palette.surface.ignoresSafeArea(edges: .bottom))
            }
            .foregroundStyle(palette.ink)
            .background(palette.background.ignoresSafeArea())
            .accessibilityHidden(preview != nil)
            .task {
                do {
                    let device = UIDevice.current
                    let session = try await core.openFeedback(reader: reader, environment: FeedbackEnvironment(
                        osVersion: "iOS " + device.systemVersion, device: device.model, arch: "arm64",
                        width: UInt32(max(1, geometry.size.width * scale)),
                        height: UInt32(max(1, geometry.size.height * scale)), scale: Float(scale)))
                    var state = try await session.snapshot()
                    if !initialDescription.isEmpty, !state.locked, state.status == "editing",
                       state.description.isEmpty, state.images.isEmpty, state.ebookLabel == nil {
                        state = try await session.edit(kind: "bug", description: initialDescription)
                    }
                    if state.includeSectionArchive && !state.locked {
                        state = try await session.setIncludeSectionArchive(include: false)
                    }
                    guard !Task.isCancelled else { return }
                    kind = state.kind; draft = state.description; report = state; self.session = session
                    focused = !state.locked && state.status != "submitted"
                } catch { if !Task.isCancelled { self.error = message(error) } }
            }
        }
        .overlay {
            if let preview { FullImagePreview(image: preview, close: closePreview).transition(.opacity) }
        }
        .animation(.easeInOut(duration: 0.16), value: preview != nil)
        .statusBarHidden(preview != nil)
        .alert(mobileText("公开发布到 GitHub？", "Post publicly on GitHub?"), isPresented: $confirmPublication) {
            Button(mobileText("取消", "Cancel"), role: .cancel) {}
            Button(mobileText("公开提交", "Post publicly")) { submit() }
        } message: {
            Text(publicationNotice)
        }
        .fileImporter(isPresented: $choosingEbook, allowedContentTypes: [.data]) { result in
            switch result {
            case .success(let url):
                perform { session in
                    let scoped = url.startAccessingSecurityScopedResource()
                    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                    do { return try await session.setEbook(path: url.path, name: url.lastPathComponent) }
                    catch { throw NSError(domain: "Feedback", code: 1, userInfo: [NSLocalizedDescriptionKey: feedbackError("ebook")]) }
                }
            case .failure(let failure):
                if (failure as NSError).code != NSUserCancelledError { error = feedbackError("ebook") }
            }
        }
        .task(id: previewIndex) {
            guard let index = previewIndex, let session else { return }
            do {
                let bytes = try await session.image(index: index)
                let image = await Task.detached(priority: .userInitiated) {
                    guard let source = CGImageSourceCreateWithData(bytes as CFData, nil) else { return nil as CGImage? }
                    return CGImageSourceCreateThumbnailAtIndex(source, 0, [
                        kCGImageSourceCreateThumbnailFromImageAlways: true,
                        kCGImageSourceCreateThumbnailWithTransform: true,
                        kCGImageSourceThumbnailMaxPixelSize: 2048,
                    ] as CFDictionary)
                }.value
                guard !Task.isCancelled, previewIndex == index else { return }
                if let image { focused = false; preview = image }
                else { throw CocoaError(.fileReadCorruptFile) }
            } catch {
                if !Task.isCancelled && previewIndex == index {
                    closePreview()
                    self.error = mobileText("无法打开截图", "Unable to open screenshot")
                }
            }
        }
        .task(id: report?.retryUntil) {
            let remaining = Double(report?.retryUntil ?? 0) / 1000 - Date().timeIntervalSince1970
            waiting = remaining > 0
            if remaining > 0 {
                do { try await Task.sleep(for: .seconds(remaining)) } catch { return }
                waiting = false
            }
        }
        .onChange(of: draft) { _, _ in scheduleDraft() }
        .onChange(of: kind) { _, _ in scheduleDraft() }
        .photosPicker(isPresented: $choosingPhotos, selection: $photos,
                      maxSelectionCount: max(1, 3 - (report?.images.count ?? 0)), matching: .images)
        .onChange(of: photos) { _, chosen in if !chosen.isEmpty { addPhotos(chosen) } }
    }

    private func category(_ id: String, _ title: String) -> some View {
        let palette = MobilePalette(scheme)
        return Button { kind = id } label: {
            Text(title).font(.system(size: 14, weight: .medium)).padding(.horizontal, 12).frame(minHeight: 32)
                .background(kind == id ? palette.selection : Color.clear, in: .rect(cornerRadius: 8))
                .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(kind == id ? .clear : palette.controlOutline) }
                .foregroundStyle(kind == id ? palette.accent : palette.ink)
                .frame(minHeight: 44).contentShape(Rectangle())
        }.buttonStyle(MobileInkButtonStyle()).accessibilityAddTraits(kind == id ? .isSelected : [])
    }

    private func attachments(_ report: FeedbackState) -> some View {
        let palette = MobilePalette(scheme)
        return ScrollView(.horizontal) {
            HStack(spacing: 12) {
                ForEach(report.images, id: \.index) { image in
                    if let bitmap = UIImage(data: image.thumbnail) {
                        VStack {
                            Button { previewIndex = image.index } label: {
                                Image(uiImage: bitmap).resizable().scaledToFit().frame(width: 96, height: 76)
                                    .contentShape(Rectangle())
                            }.buttonStyle(MobileInkButtonStyle())
                                .accessibilityLabel(mobileText("预览截图 \(image.index + 1)", "Preview screenshot \(image.index + 1)"))
                            if !report.locked {
                                Button(mobileText("移除", "Remove")) {
                                    closePreview()
                                    perform { session in try await session.removeImage(index: image.index) }
                                }.font(.system(size: 13))
                            }
                        }
                    }
                }
                if let label = report.ebookLabel {
                    VStack {
                        Text(label)
                        if !report.locked {
                            Button(mobileText("移除电子书", "Remove ebook")) {
                                perform { try await $0.setEbook(path: nil, name: "") }
                            }.font(.system(size: 13))
                        }
                    }
                }
                if !report.locked, report.images.count < 3 || report.ebookLabel == nil {
                    Menu {
                        if report.images.count < 3 {
                            Button(mobileText("图片", "Images")) { focused = false; choosingPhotos = true }
                        }
                        if report.ebookLabel == nil {
                            Button(mobileText("电子书", "Ebook")) { focused = false; choosingEbook = true }
                        }
                    } label: {
                        Text(mobileText("添加附件", "Add attachment")).font(.system(size: 14, weight: .medium))
                            .padding(.horizontal, 14).frame(minHeight: 40)
                            .overlay { Capsule().strokeBorder(palette.controlOutline) }.contentShape(Capsule())
                    }.buttonStyle(MobileInkButtonStyle())
                }
            }
        }.disabled(busy)
    }

    private func scheduleDraft() {
        guard !busy, let session, report?.locked == false,
              report?.description != draft || report?.kind != kind else { return }
        saveTask?.cancel()
        let text = draft, type = kind
        saveTask = Task {
            do { try await Task.sleep(for: .milliseconds(350)) } catch { return }
            do {
                let state = try await session.edit(kind: type, description: text)
                if !Task.isCancelled { report = state }
            } catch { if !Task.isCancelled { self.error = message(error) } }
        }
    }

    private func perform(_ work: @escaping (MobileFeedback) async throws -> FeedbackState, close: Bool = false) {
        guard let session, !busy else { return }
        busy = true
        error = nil
        let task = saveTask
        task?.cancel()
        Task {
            await task?.value
            defer { busy = false }
            do {
                if report?.locked == false { report = try await session.edit(kind: kind, description: draft) }
                report = try await work(session)
                if report?.status == "submitted" { focused = false }
                if let code = report?.error { self.error = feedbackError(code) }
                if close { dismiss() }
            } catch { self.error = message(error) }
        }
    }

    private var publicationNotice: String {
        let details = mobileText(
            "Torto 会公开发布反馈、所选附件、设备和应用信息。阅读页反馈还包含书籍信息和阅读位置。请先移除私人信息。",
            "Torto will publish your report, selected attachments, device and app details. Reader reports also include book details and reading position. Remove private information first."
        )
        guard report?.includeSectionArchive == true, kind == "bug" else { return details }
        if report?.includesPdfPage == true {
            return details + "\n\n" + mobileText("此次提交还包含当前 PDF 页和可见批注。", "This report also includes the current PDF page and visible annotations.")
        }
        return details + "\n\n" + mobileText("此次提交还包含书籍小节正文。", "This report also includes the text of a book section.")
    }

    private func feedbackError(_ code: String) -> String {
        switch code {
        case "network": mobileText("无法连接反馈服务，内容已保留，请检查网络后重试", "Cannot connect. Your report was saved. Check your connection and try again.")
        case "rate_limited": mobileText("提交过于频繁，请稍后重试", "Too many submissions. Please try again later.")
        case "invalid": mobileText("请修改反馈内容后重新提交", "Please check your report and submit it again.")
        case "ebook": mobileText("请选择支持的电子书文件，大小不超过 32 MiB。", "Choose a supported ebook up to 32 MiB.")
        case "image": mobileText("请选择不超过 20 MiB 的有效图片", "Choose a valid image up to 20 MiB.")
        case "limit": mobileText("最多添加三张截图", "Attach up to three screenshots.")
        case "storage": mobileText("无法保存或读取反馈草稿", "Could not save or restore the draft.")
        case "configuration": mobileText("反馈服务地址配置无效", "The feedback service address is invalid.")
        case "conflict": mobileText("反馈编号冲突，请联系维护者", "Submission ID conflict. Contact the maintainer.")
        case "protocol": mobileText("暂时无法确认提交结果，内容已保留", "The result could not be verified. Your report was saved.")
        default: mobileText("反馈服务暂时不可用，请稍后重试", "Feedback is unavailable. Try again later.")
        }
    }

    private func submit() { perform { try await $0.submit() } }
    private func closePreview() { previewIndex = nil; preview = nil }
    private func close() {
        if session == nil || report?.locked == true || report?.status == "submitted" { dismiss() }
        else { perform({ try await $0.snapshot() }, close: true) }
    }

    private func addPhotos(_ chosen: [PhotosPickerItem]) {
        photos = []
        perform { session in
            var result = try await session.snapshot()
            for item in chosen {
                guard let data = try await item.loadTransferable(type: Data.self) else { continue }
                let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
                defer { try? FileManager.default.removeItem(at: url) }
                try await Task.detached(priority: .utility) { try data.write(to: url) }.value
                result = try await session.addImage(path: url.path)
            }
            return result
        }
    }
}
