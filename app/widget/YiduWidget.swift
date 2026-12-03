// 译读 · macOS 桌面小组件(WidgetKit,issue #12)
// 「生词复习」:待复习数 + 轮换展示一个生词(词形 / 音标 / 释义),点击打开译读。
//
// 数据:主应用(Rust,src-tauri/src/widget.rs)把快照写到 App Group 容器的 widget.json;
// 小组件是沙盒进程,只读这份 JSON,不碰 SQLite。主应用无法直接通知 WidgetKit 刷新,
// 因此快照里带了未来 24h 的到期时间点,小组件在时间线的每个条目上自己算「此刻待复习数」,
// 时间线走完(约 2 小时)后系统再来要新时间线时会重读快照。
//
// 构建:scripts/build-widget.mjs 用 swiftc 直接编译(不需要 Xcode 工程),嵌入 Contents/PlugIns。
import SwiftUI
import WidgetKit

/// 与 src-tauri/Entitlements.plist、widget/YiduWidget.entitlements、src-tauri/src/widget.rs 保持一致
let appGroup = "2VS7ZAN44A.com.yidu.desktop"

// MARK: - 快照(widget.rs 的 Snapshot 结构)

struct Snapshot: Decodable {
    struct Word: Decodable {
        let lemma: String
        let phonetic: String
        let definition: String
    }

    let generatedAt: Double
    /// 生成时刻的待复习数(与托盘「复习生词(N 个待复习)」同口径)
    let dueNow: Int
    /// 生成时刻已到期但未引入的新词数、今日剩余新词额度 —— 用于推算后续时刻的待复习数
    let newDueNow: Int
    let newQuota: Int
    /// 未来 24h 内到期的旧词 / 新词时间点(unix 秒,升序)
    let upcomingOld: [Double]
    let upcomingNew: [Double]
    /// 生词本总词数
    let total: Int
    /// 展示用生词;wordsAreDue = 它们来自复习队列(否则是最近加入的生词)
    let words: [Word]
    let wordsAreDue: Bool

    enum CodingKeys: String, CodingKey {
        case generatedAt = "generated_at", dueNow = "due_now", newDueNow = "new_due_now", newQuota = "new_quota"
        case upcomingOld = "upcoming_old", upcomingNew = "upcoming_new", total, words, wordsAreDue = "words_are_due"
    }

    /// 推算某时刻的待复习数:旧词全算,新词受额度限制(额度随时间回升忽略不计,下次快照会校正)
    func due(at date: Date) -> Int {
        let t = date.timeIntervalSince1970
        let oldNow = dueNow - min(newDueNow, newQuota)
        let oldLater = upcomingOld.prefix { $0 <= t }.count
        let newLater = upcomingNew.prefix { $0 <= t }.count
        return max(0, oldNow + oldLater + min(newDueNow + newLater, newQuota))
    }

    static func load() -> Snapshot? {
        guard let dir = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: appGroup),
              let data = try? Data(contentsOf: dir.appendingPathComponent("widget.json"))
        else { return nil }
        return try? JSONDecoder().decode(Snapshot.self, from: data)
    }

    static let sample = Snapshot(
        generatedAt: Date().timeIntervalSince1970, dueNow: 12, newDueNow: 0, newQuota: 20,
        upcomingOld: [], upcomingNew: [], total: 86,
        words: [Word(lemma: "serendipity", phonetic: "ˌserənˈdɪpəti", definition: "n. 意外发现珍奇事物的本领; 机缘凑巧")],
        wordsAreDue: true
    )
}

// MARK: - 时间线

struct Entry: TimelineEntry {
    let date: Date
    /// nil = 还没有快照(主应用未运行过 / 未同步)
    let snapshot: Snapshot?
    let due: Int
    let word: Snapshot.Word?
}

struct Provider: TimelineProvider {
    /// 每 30 分钟一个条目、共 2 小时:换一个生词 + 重算待复习数
    static let step: TimeInterval = 30 * 60
    static let count = 4

    func placeholder(in context: Context) -> Entry {
        Entry(date: Date(), snapshot: .sample, due: 12, word: Snapshot.sample.words.first)
    }

    func getSnapshot(in context: Context, completion: @escaping (Entry) -> Void) {
        // 小组件库预览:有真实数据用真实数据,否则用示例
        let snap = Snapshot.load() ?? (context.isPreview ? .sample : nil)
        completion(entry(snap, at: Date(), index: 0))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<Entry>) -> Void) {
        let now = Date()
        guard let snap = Snapshot.load() else {
            // 未同步:短间隔重试(主应用启动后会写快照)
            let e = entry(nil, at: now, index: 0)
            completion(Timeline(entries: [e], policy: .after(now.addingTimeInterval(10 * 60))))
            return
        }
        // 以「当前小时内的半小时槽」为起点轮换,系统重建时间线时不会总从第一个词开始
        let slot = Int(now.timeIntervalSince1970 / Self.step)
        let entries = (0..<Self.count).map { i in
            entry(snap, at: now.addingTimeInterval(Double(i) * Self.step), index: slot + i)
        }
        completion(Timeline(entries: entries, policy: .atEnd))
    }

    private func entry(_ snap: Snapshot?, at date: Date, index: Int) -> Entry {
        guard let snap else { return Entry(date: date, snapshot: nil, due: 0, word: nil) }
        let word = snap.words.isEmpty ? nil : snap.words[index % snap.words.count]
        return Entry(date: date, snapshot: snap, due: snap.due(at: date), word: word)
    }
}

// MARK: - 视图

extension View {
    /// macOS 14+ 必须声明 containerBackground,否则系统显示「请采用 containerBackground API」
    @ViewBuilder func widgetBackground() -> some View {
        if #available(macOS 14.0, *) {
            containerBackground(.fill.tertiary, for: .widget)
        } else {
            padding().background(Color(nsColor: .windowBackgroundColor))
        }
    }
}

private let accent = Color(red: 0.22, green: 0.45, blue: 0.95)

private func phoneticText(_ p: String) -> String {
    let t = p.trimmingCharacters(in: .whitespaces)
    if t.isEmpty || t.hasPrefix("/") || t.hasPrefix("[") { return t }
    return "/\(t)/"
}

struct DueBadge: View {
    let due: Int
    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: due > 0 ? "rectangle.stack.badge.play" : "checkmark.circle")
            Text(due > 0 ? "\(due) 待复习" : "已复习完")
        }
        .font(.system(size: 11, weight: .semibold))
        .foregroundStyle(due > 0 ? accent : .secondary)
    }
}

struct WordBlock: View {
    let word: Snapshot.Word
    let definitionLines: Int
    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(word.lemma)
                .font(.system(size: 22, weight: .bold, design: .serif))
                .lineLimit(1)
                .minimumScaleFactor(0.6)
            if !word.phonetic.isEmpty {
                Text(phoneticText(word.phonetic))
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Text(word.definition)
                .font(.system(size: 12))
                .foregroundStyle(.primary.opacity(0.85))
                .lineLimit(definitionLines)
                .padding(.top, 2)
        }
    }
}

struct EmptyState: View {
    let synced: Bool
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Image(systemName: synced ? "text.book.closed" : "arrow.triangle.2.circlepath")
                .font(.system(size: 20))
                .foregroundStyle(accent)
            Text(synced ? "生词本还是空的" : "打开译读以同步生词")
                .font(.system(size: 13, weight: .semibold))
            Text(synced ? "阅读时点词即可加入生词本" : "同步后这里会显示待复习的生词")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
    }
}

struct SmallView: View {
    let entry: Entry
    var body: some View {
        if let word = entry.word {
            VStack(alignment: .leading, spacing: 0) {
                DueBadge(due: entry.due)
                Spacer(minLength: 6)
                WordBlock(word: word, definitionLines: 2)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else {
            EmptyState(synced: entry.snapshot != nil)
        }
    }
}

struct MediumView: View {
    let entry: Entry
    var body: some View {
        if let word = entry.word, let snap = entry.snapshot {
            HStack(alignment: .top, spacing: 14) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("\(entry.due)")
                        .font(.system(size: 40, weight: .bold, design: .rounded))
                        .foregroundStyle(entry.due > 0 ? accent : .secondary)
                        .minimumScaleFactor(0.5)
                        .lineLimit(1)
                    Text(entry.due > 0 ? "个待复习" : "今天已复习完")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 0)
                    Text("生词本 \(snap.total) 词")
                        .font(.system(size: 10))
                        .foregroundStyle(.tertiary)
                }
                .frame(width: 84, alignment: .leading)
                Divider()
                VStack(alignment: .leading, spacing: 4) {
                    Text(snap.wordsAreDue ? "待复习" : "最近加入")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(.secondary)
                    WordBlock(word: word, definitionLines: 3)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
        } else {
            EmptyState(synced: entry.snapshot != nil)
        }
    }
}

struct YiduWidgetView: View {
    @Environment(\.widgetFamily) var family
    let entry: Entry
    var body: some View {
        Group {
            switch family {
            case .systemMedium: MediumView(entry: entry)
            default: SmallView(entry: entry)
            }
        }
        .widgetBackground()
    }
}

// MARK: - 入口

struct VocabWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: "com.yidu.desktop.widget.vocab", provider: Provider()) { entry in
            YiduWidgetView(entry: entry)
        }
        .configurationDisplayName("生词复习")
        .description("待复习生词数,并轮换展示生词本里的单词。")
        .supportedFamilies([.systemSmall, .systemMedium])
    }
}

@main
struct YiduWidgets: WidgetBundle {
    var body: some Widget {
        VocabWidget()
    }
}
