import SwiftUI

struct ParagraphLayout: Equatable {
    var input: CGFloat = 44
    var messages: CGFloat = 0
    var pull: CGFloat = 0

    func height(available: CGFloat, hasMessages: Bool) -> CGFloat {
        // Reserve the composer, handle and gutters before fitting the conversation.
        let fixed = input + 16 + 12 + 18
        let space = max(0, min(available - fixed, available * 0.68))
        let body = hasMessages ? min(messages > 0 ? messages : 96, space) : 0
        return min(available, fixed + max(0, body - pull))
    }
}

struct ParagraphGap: Equatable, Identifiable {
    let id: String
    let anchor: CGFloat
    var top: CGFloat
    let height: CGFloat

    @MainActor
    static func layout(frame: ReadingFrame, model: ReaderModel, size: CGSize, topInset: CGFloat,
                       available: CGFloat, chat: ParagraphLayout) -> [Self] {
        let info = frame.info
        var badges = info.focusChatBadges
        if let key = info.focusChatKey, !badges.contains(where: { $0.key == key }),
           let rect = info.focusBounds.max(by: { $0.y + $0.height < $1.y + $1.height }) {
            badges.append(FocusChatBadge(key: key, rect: rect, count: 0))
        }
        let scale = size.height / CGFloat(frame.viewport.height)
        var gaps: [Self] = []
        var extra: CGFloat = 0
        var shift: CGFloat = 0
        for badge in badges.sorted(by: { $0.rect.y + $0.rect.height < $1.rect.y + $1.rect.height }) {
            let key = badge.key
            let expanded = model.focusKey == key
            let sending = model.focusWorkingKey == key
            let count = model.focusCounts[key] ?? Int(badge.count)
            guard expanded || count > 0 || sending || model.focusDrafts[key] != nil else { continue }
            let anchor = CGFloat(badge.rect.y + badge.rect.height) * scale + 2
            guard expanded || (anchor >= 0 && anchor < size.height) else { continue }
            let hasMessages = !model.focusMessages.isEmpty || sending || model.focusError != nil
            let height = expanded ? chat.height(available: max(1, available), hasMessages: hasMessages) : 66
            let top = anchor + extra
            if expanded {
                shift = top - max(topInset, min(top, topInset + available - height))
            }
            gaps.append(Self(id: key, anchor: anchor, top: top, height: height))
            extra += height
        }
        for index in gaps.indices { gaps[index].top -= shift }
        return gaps
    }
}

struct ParagraphBadges: View {
    @ObservedObject var model: ReaderModel
    let gaps: [ParagraphGap]
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let palette = MobilePalette(scheme)
        ForEach(gaps) { gap in
            if gap.id != model.focusKey {
                Button { model.openFocusChat(gap.id) } label: {
                    Group {
                        if model.focusWorkingKey == gap.id { ProgressView() }
                        else { MobileIcon("focus_chat", size: 28, tint: palette.accent) }
                    }.frame(width: 50, height: 50)
                        .background(palette.surface, in: .rect(cornerRadius: 14))
                        .overlay { RoundedRectangle(cornerRadius: 14).strokeBorder(palette.outline.opacity(0.55)) }
                }
                .position(x: 41, y: gap.top + gap.height / 2)
                .accessibilityLabel(mobileText("段落问书", "Paragraph chat"))
            }
        }
    }
}

struct ParagraphChat: View {
    @ObservedObject var model: ReaderModel
    let key: String
    @Binding var layout: ParagraphLayout
    @State private var atTop = true
    @State private var dragOrigin: CGFloat?
    @Environment(\.accessibilityReduceMotion) private var reduced
    @FocusState private var typing: Bool
    @State private var confirmClear = false
    @State private var assets = AssistantFormulaCache()
    @Environment(\.colorScheme) private var scheme
    private var stream: ReaderModel.ChatStream? { model.focusWorkingKey == key ? model.focusStream : nil }

    var body: some View {
        let palette = MobilePalette(scheme)
        let hasMessages = !model.focusMessages.isEmpty || stream != nil || model.focusError != nil
        let canSend = model.focusWorkingKey == nil && !model.working &&
            !(model.focusDrafts[key] ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        VStack(spacing: 0) {
            Button(action: model.closeFocusChat) {
                Capsule().fill(palette.secondary.opacity(0.38)).frame(width: 36, height: 4)
                    .frame(maxWidth: .infinity).frame(height: 18).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(mobileText("收起", "Collapse"))
            .simultaneousGesture(pullDown(fromMessages: false))
            if hasMessages {
                ScrollViewReader { proxy in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(model.focusMessages, id: \.id) { entry in
                                if entry.user { question(entry.content) }
                                else {
                                    AssistantMarkup(source: entry.content, streaming: false, assets: assets, follow: follow)
                                    if entry.stopped { Text(mobileText("已停止", "Stopped")).font(.caption) }
                                }
                            }
                            if let stream {
                                question(stream.question)
                                if !stream.content.isEmpty {
                                    AssistantMarkup(source: stream.content, streaming: true, assets: assets, follow: { _ in })
                                } else {
                                    Text(stream.activity.isEmpty ? mobileText("思考中…", "Thinking…") : stream.activity)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            if let error = model.focusError { Text(error).font(.footnote).foregroundStyle(.red) }
                            Color.clear.frame(height: 1).id("bottom")
                        }.frame(maxWidth: .infinity, alignment: .leading)
                        .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { layout.messages = $0 }
                    }
                    .defaultScrollAnchor(.bottom, for: .initialOffset)
                    .scrollDismissesKeyboard(.interactively)
                    .onScrollGeometryChange(for: Bool.self) { $0.contentOffset.y <= -$0.contentInsets.top + 1 } action: { _, top in
                        atTop = top
                    }
                    .simultaneousGesture(pullDown(fromMessages: true))
                    .onScrollGeometryChange(for: CGFloat.self) { $0.contentSize.height } action: { _, _ in
                        proxy.scrollTo("bottom", anchor: .bottom)
                    }
                }
            }
            HStack(spacing: 8) {
                if !model.focusMessages.isEmpty {
                    MobileIconButton(icon: "clear", label: mobileText("清空", "Clear"), size: 20) { confirmClear = true }
                        .disabled(model.focusWorkingKey != nil || model.working)
                }
                TextField(mobileText("针对当前段落提问…", "Ask about this paragraph…"), text: Binding(
                    get: { model.focusDrafts[key] ?? "" }, set: { model.editFocusDraft($0, key: key) }
                ), axis: .vertical)
                    .focused($typing).lineLimit(1...3).font(.system(size: 14)).padding(.vertical, 3)
                Button {
                    if stream != nil { model.stopFocusChat() } else { model.sendFocusChat() }
                } label: {
                    Group {
                        if stream != nil { MobileIcon("stop", size: 20, tint: .red) }
                        else { Text("↑").font(.system(size: 20, weight: .bold)).foregroundStyle(canSend ? .white : palette.secondary) }
                    }
                    .frame(width: 38, height: 38)
                    .background(stream != nil ? Color.red.opacity(0.12) : canSend ? palette.accent : palette.raised, in: Circle())
                    .frame(width: 44, height: 44)
                }
                .disabled(stream == nil && !canSend)
                .accessibilityLabel(stream == nil ? mobileText("发送", "Send") : mobileText("停止", "Stop"))
            }
            .fixedSize(horizontal: false, vertical: true)
            .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { layout.input = $0 }
        }.padding(.horizontal, 12).padding(.vertical, 6)
            .background(palette.surface, in: .rect(cornerRadius: 16))
            .overlay { RoundedRectangle(cornerRadius: 16).strokeBorder(palette.outline) }
            .assistantTypography(model)
            .task { typing = model.focusMessages.isEmpty && stream == nil }
            .alert(mobileText("清空本段对话？", "Clear this paragraph’s conversation?"), isPresented: $confirmClear) {
                Button(mobileText("清空", "Clear"), role: .destructive, action: model.clearFocusChat)
                Button(mobileText("取消", "Cancel"), role: .cancel) {}
            }
    }

    private func pullDown(fromMessages: Bool) -> some Gesture {
        DragGesture(minimumDistance: 5, coordinateSpace: .global).onChanged { drag in
            guard !fromMessages || atTop || dragOrigin != nil else { return }
            if dragOrigin == nil { dragOrigin = fromMessages ? drag.translation.height : 0 }
            layout.pull = max(0, drag.translation.height - (dragOrigin ?? 0))
        }.onEnded { drag in
            defer { dragOrigin = nil }
            if layout.pull > 64 || layout.pull > 8 && drag.velocity.height > 600 {
                model.closeFocusChat()
            } else {
                withAnimation(reduced ? nil : .easeOut(duration: 0.18)) { layout.pull = 0 }
            }
        }
    }

    private func question(_ value: String) -> some View {
        Text(value).padding(8).background(MobilePalette(scheme).selection, in: .rect(cornerRadius: 10))
            .frame(maxWidth: .infinity, alignment: .trailing)
    }

    private func follow(_ locator: String) {
        model.closeFocusChat()
        model.followCitation(locator)
    }
}
