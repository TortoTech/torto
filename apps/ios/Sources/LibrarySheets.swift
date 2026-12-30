import SwiftUI

struct ReadingCompletionSummary: View {
    let statistics: BookStatistics?
    let failed: Bool
    let retry: () -> Void
    @Environment(\.colorScheme) private var scheme
    private var palette: MobilePalette { MobilePalette(scheme) }

    var body: some View {
        MobileGroup {
            VStack(alignment: .leading, spacing: 22) {
                HStack(alignment: .top, spacing: 16) {
                    metric(mobileText("累计时长", "Total reading time"), statistics.map { mobileDuration($0.total) },
                           caption: statistics?.started.map { dateCaption($0, started: true) })
                    metric(mobileText("阅读天数", "Reading days"), statistics.map { $0.days.formatted() },
                           caption: statistics?.last.map { dateCaption($0, started: false) })
                }
                HStack(alignment: .top, spacing: 16) {
                    metric(mobileText("想法笔记", "Notes and highlights"), statistics.map { $0.highlights.formatted() },
                           caption: statistics.map {
                        let highlights = $0.highlights >= $0.notes ? $0.highlights - $0.notes : 0
                        let highlightCount = highlights == 1 ? "1 highlight" : "\(highlights) highlights"
                        let commentCount = $0.notes == 1 ? "1 comment" : "\($0.notes) comments"
                        return mobileText("{n} 处高亮 · {n} 条批注", "{n} highlights · {n} comments", "\(highlights)", "\($0.notes)")
                    })
                    VStack(alignment: .leading, spacing: 8) {
                        label(mobileText("阅读明细", "Reading history"))
                        let recent = (statistics?.distribution ?? []).filter { $0.milliseconds > 0 }
                            .sorted { $0.day > $1.day }.prefix(2)
                        if let longest = recent.map(\.milliseconds).max() {
                            ForEach(recent, id: \.day) { day in
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(day.day).font(.system(size: 10)).foregroundStyle(palette.secondary)
                                    GeometryReader { geometry in
                                        let fraction = CGFloat(Double(day.milliseconds) / Double(longest))
                                        Capsule().fill(palette.selection).overlay(alignment: .leading) {
                                            Capsule().fill(palette.accent).frame(width: geometry.size.width * fraction)
                                        }
                                    }.frame(height: 5)
                                }.accessibilityElement(children: .combine)
                                    .accessibilityValue(mobileDuration(day.milliseconds))
                            }
                        } else if statistics != nil {
                            Text(mobileText("暂无阅读明细", "No reading history yet")).font(.caption).foregroundStyle(palette.secondary)
                        } else { value(nil) }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
                if failed {
                    label(mobileText("暂时无法加载统计", "Unable to load statistics"))
                    Button(mobileText("重新加载统计", "Reload statistics"), action: retry)
                }
            }.padding(18)
        }
    }

    private func label(_ title: String) -> some View {
        Text(title).font(.system(size: 13)).foregroundStyle(palette.secondary)
    }

    private func value(_ text: String?) -> some View {
        Text(text ?? "—").font(.system(size: 22, weight: .semibold)).minimumScaleFactor(0.75)
    }

    private func metric(_ title: String, _ text: String?, caption: String?) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            label(title)
            value(text)
            if let caption { Text(caption).font(.system(size: 12)).foregroundStyle(palette.secondary) }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func dateCaption(_ milliseconds: UInt64, started: Bool) -> String {
        let date = Date(timeIntervalSince1970: Double(milliseconds) / 1_000).formatted(date: .abbreviated, time: .omitted)
        return started ? mobileText("{n}开始阅读", "Started {n}", "\(date)") : mobileText("最近阅读：{n}", "Last read: {n}", "\(date)")
    }
}
