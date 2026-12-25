import SwiftUI

private enum Demo {
    case paragraph, chapter, split, chat, highlight, note, select

    static let pages: [[Demo]] = [[.paragraph, .chapter, .split], [.chat, .highlight, .note]]
    var title: String {
        switch self {
        case .paragraph: mobileText("切换段落：单指上下滑动", "Switch paragraph with a one-finger vertical swipe")
        case .chapter: mobileText("切换章节：单指左右滑动", "Switch chapter with a one-finger horizontal swipe")
        case .split: mobileText("按句拆段：双指上下滑动", "Split sentences with a two-finger vertical swipe")
        case .chat: mobileText("AI 聊天：双指点击", "Chat with AI using a two-finger tap")
        case .highlight: mobileText("高亮段落：双指左右滑动", "Highlight with a two-finger horizontal swipe")
        case .note: mobileText("添加想法：三指左右滑动", "Add a thought with a three-finger horizontal swipe")
        case .select: mobileText("选择文本：长按并拖拽", "Touch and hold, then drag to select text")
        }
    }

    var hint: String? {
        switch self {
        case .split: mobileText("下滑拆句，上滑还原", "Swipe down to split, up to restore")
        case .highlight: mobileText("右滑高亮，左滑还原", "Swipe right to highlight, left to restore")
        case .note: mobileText("右滑添加，左滑确认删除", "Swipe right to add, left to review deletion")
        default: nil
        }
    }
}

struct GestureGuide: View {
    var body: some View {
        SettingsScroll {
            SectionCaption(title: mobileText("专注浏览", "Focus navigation"))
            MobileGroup { rows(Demo.pages[0]) }
            SectionCaption(title: mobileText("段落操作", "Paragraph actions"))
            MobileGroup { rows(Demo.pages[1]) }
            SectionCaption(title: mobileText("通用手势", "General gestures"))
            MobileGroup { rows([.select]) }
        }
    }

    private func rows(_ items: [Demo]) -> some View {
        ForEach(items, id: \.self) { demo in
            GestureExample(demo: demo).padding(.horizontal, 14).padding(.vertical, 12)
        }
    }
}

struct GestureOnboarding: View {
    let done: () -> Void
    @State private var page = 0
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduced

    var body: some View {
        let palette = MobilePalette(scheme)
        ZStack {
            Color.black.opacity(0.42).ignoresSafeArea()
            VStack(spacing: 14) {
                Text(mobileText("专注模式操作指南", "Focus mode guide"))
                    .font(.system(size: 20, weight: .semibold))
                    .frame(maxWidth: .infinity, alignment: .leading).accessibilityAddTraits(.isHeader)
                TabView(selection: $page) {
                    ForEach(Demo.pages.indices, id: \.self) { index in
                        ScrollView {
                            VStack(spacing: 12) {
                                ForEach(Demo.pages[index], id: \.self) { demo in
                                    GestureExample(demo: demo, visible: page == index)
                                }
                            }
                        }.scrollBounceBehavior(.basedOnSize).tag(index)
                    }
                }.tabViewStyle(.page(indexDisplayMode: .never)).frame(maxHeight: 232)
                HStack(spacing: 6) {
                    ForEach(Demo.pages.indices, id: \.self) { index in
                        Capsule().fill(page == index ? palette.accent : palette.outline)
                            .frame(width: page == index ? 18 : 7, height: 7)
                    }
                }.accessibilityHidden(true)
                Button {
                    if page == 0 { withAnimation(reduced ? nil : .easeInOut(duration: 0.25)) { page = 1 } }
                    else { done() }
                } label: {
                    Text(page == 0 ? mobileText("下一步", "Next") : mobileText("开始阅读", "Start reading"))
                        .font(.body.weight(.semibold)).frame(maxWidth: .infinity, minHeight: 46)
                        .foregroundStyle(palette.dark ? Color.black : .white).background(palette.accent, in: Capsule())
                }
                Text(mobileText("可在「设置 → 快捷手势」中回顾", "Review in Settings → Gesture shortcuts"))
                    .font(.system(size: 11)).foregroundStyle(palette.secondary)
                    .opacity(page == 1 ? 0.75 : 0).accessibilityHidden(page != 1)
            }
            .foregroundStyle(palette.ink).padding(20).frame(maxWidth: 420)
            .background {
                RoundedRectangle(cornerRadius: 24).fill(palette.surface)
                    .shadow(color: .black.opacity(0.18), radius: 12, y: 4)
            }
            .padding(.horizontal, 20).padding(.vertical, 12)
        }
    }
}

private struct GestureExample: View {
    let demo: Demo
    var visible = true
    @Environment(\.accessibilityReduceMotion) private var reduced
    @Environment(\.scenePhase) private var phase
    @Environment(\.colorScheme) private var scheme
    @State private var replay = 0
    @State private var progress: CGFloat = 0

    var body: some View {
        let palette = MobilePalette(scheme)
        let playing = visible && !reduced && phase == .active
        Button { replay += 1 } label: {
            HStack(spacing: 14) {
                GestureStage(demo: demo, progress: playing ? progress : 0.5, palette: palette)
                    .frame(width: 88, height: 64)
                    .background(palette.subtle, in: .rect(cornerRadius: 12))
                    .clipShape(.rect(cornerRadius: 12))
                    .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(palette.outline.opacity(0.55)) }
                VStack(alignment: .leading, spacing: 3) {
                    Text(demo.title).font(.system(size: 15, weight: .medium)).foregroundStyle(palette.ink)
                    if let hint = demo.hint {
                        Text(hint).font(.system(size: 12.5)).foregroundStyle(palette.secondary)
                    }
                }.multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }.contentShape(Rectangle())
        }.buttonStyle(.plain)
            .accessibilityHint(mobileText("轻点重播", "Tap to replay"))
            .task(id: playing ? replay : -1) {
                guard playing else { return }
                progress = 0
                do { try await Task.sleep(for: .milliseconds(80)) } catch { return }
                withAnimation(.linear(duration: 2.4).repeatCount(3, autoreverses: false)) { progress = 1 }
            }
    }
}

private struct GestureStage: View, Animatable {
    let demo: Demo
    var progress: CGFloat
    let palette: MobilePalette
    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }

    var body: some View {
        Canvas { context, _ in
            func bar(_ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ color: Color) {
                context.fill(Path(roundedRect: CGRect(x: x, y: y, width: w, height: h), cornerRadius: min(4, h / 2)), with: .color(color))
            }
            func lines(_ x: CGFloat, _ y: CGFloat, _ ink: Color, spacing: CGFloat = 6) {
                for i in 0..<3 { bar(x, y + CGFloat(i) * spacing, i == 2 ? 40 : 62, 2.5, ink) }
            }
            let t = min(1, max(0, (min(progress, 1 - progress) - 0.08) * 3.5))
            let travel = t * t * (3 - 2 * t)
            let ink = palette.ink.opacity(0.78)
            let dim = palette.ink.opacity(0.18)
            let green = palette.accent
            var fingers = 1
            var x: CGFloat = 21 + travel * 46
            var y: CGFloat = 40
            switch demo {
            case .paragraph:
                for i in -1...2 {
                    let delta = CGFloat(i) - travel
                    lines(12, 25 + delta * 24, palette.ink.opacity(0.78 - 0.6 * min(1, abs(delta))))
                }
                x = 48
                y = 47 - travel * 30
            case .chapter:
                for i in 0...1 {
                    let left = (CGFloat(i) - travel) * 88
                    bar(left + 12, 9, i == 0 ? 24 : 36, 4, ink)
                    lines(left + 12, 21, dim)
                    lines(left + 12, 43, dim)
                }
                x = 67 - travel * 46
            case .split:
                lines(12, 24 - travel * 13, ink, spacing: 6 + travel * 12)
                fingers = 2
                x = 44
                y = 16 + travel * 31
            case .chat:
                lines(12, 18 - travel * 9, ink)
                lines(12, 41 + travel * 16, dim)
                bar(9, 29, 70, 21 * travel, palette.surface)
                bar(14, 38, 34 * travel, 2, dim)
                bar(63, 34, 10 * travel, 10 * travel, green)
                fingers = 2
                x = 44
                y = 24
            case .highlight, .note, .select:
                lines(12, 2, dim)
                lines(12, 48, dim)
                if demo == .highlight {
                    fingers = 2
                    for i in 0..<3 { bar(10, 22 + CGFloat(i) * 6, (i == 2 ? 44 : 66) * travel, 6, Color.orange.opacity(0.36)) }
                } else if demo == .note {
                    fingers = 3
                    bar(10, 39, 44 * travel, 2, green)
                    bar(64, 34, 13 * travel, 9 * travel, green)
                    bar(65, 38, 4 * travel, 8 * travel, green)
                } else {
                    x = 17 + 49 * travel
                    y = 34
                    bar(16, 28, x - 16, 7, green.opacity(0.3))
                    bar(15, 25, 2, 10, green)
                    bar(x, 28, 2, 10, green)
                }
                lines(12, 24, ink)
            }
            for i in 0..<fingers {
                let dx = (CGFloat(i) - CGFloat(fingers - 1) / 2) * 12
                let r: CGFloat = demo == .chat ? 6 - travel * 2 : 4.5
                let circle = Path(ellipseIn: CGRect(x: x + dx - r, y: y - r, width: r * 2, height: r * 2))
                context.fill(circle, with: .color(green))
                context.stroke(circle, with: .color(palette.surface), lineWidth: 1.2)
            }
        }
    }
}
