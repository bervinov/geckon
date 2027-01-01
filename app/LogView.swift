// The log of a project with search. NSTextView shows the text: it can be selected and copied, and is fast with many lines.

import SwiftUI

struct LogView: View {
    @ObservedObject var store: LogStore
    var sources: [String]
    @Binding var source: String?
    @Binding var words: String
    @FocusState private var searching: Bool

    var body: some View {
        let found = store.journal.found(words, source)
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                Text("Log").font(Look.round(13, .semibold)).accessibilityAddTraits(.isHeader)
                if sources.count > 1 {
                    Picker("", selection: $source) {
                        Text("All containers").tag(String?.none)
                        ForEach(sources, id: \.self) { Text($0).tag(String?.some($0)) }
                    }
                    .labelsHidden().foregroundStyle(Color.primary).frame(maxWidth: 200, alignment: .leading).fixedSize(horizontal: sources.allSatisfy { $0.count < 24 }, vertical: true).controlSize(.small)
                    .accessibilityLabel("Whose log")
                }
                Spacer()
                if !words.isEmpty {
                    Text("\(found.count) of \(store.journal.lines.count)")
                        .font(.system(size: 11)).monospacedDigit().foregroundStyle(Look.soft)
                }
                HStack(spacing: 5) {
                    Image(systemName: "magnifyingglass").font(.system(size: 11)).foregroundStyle(Look.soft).accessibilityHidden(true)
                    TextField("Search", text: $words).textFieldStyle(.plain).font(.system(size: 12)).focused($searching)
                        .onExitCommand { words = "" }
                        .accessibilityLabel("Search the log")
                    if !words.isEmpty {
                        Button { words = "" } label: { Image(systemName: "xmark.circle.fill").font(.system(size: 11)).foregroundStyle(Look.soft) }
                            .buttonStyle(.plain).accessibilityLabel("Clear")
                    }
                }
                .padding(.horizontal, 8).padding(.vertical, 4).frame(width: 200)
                .background(RoundedRectangle(cornerRadius: 7).fill(Look.card))
                .overlay(RoundedRectangle(cornerRadius: 7).strokeBorder(searching ? Look.soft : Look.line, lineWidth: 1))
            }
            LogText(lines: found, words: words, sources: sources.count > 1 && source == nil ? sources : [], mark: "\(store.version) \(source ?? "") \(words)")
                .overlay {
                    if found.isEmpty, store.answered {
                        Text(words.isEmpty ? "Nothing here yet" : "Nothing found")
                            .font(.system(size: 12)).foregroundStyle(Color(nsColor: Look.Log.time))
                    }
                }
                .background(Look.Log.back)
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Look.line, lineWidth: 1))
        }
        .frame(minHeight: 108, maxHeight: .infinity)
        // Cmd+F puts the cursor into the search field.
        .background { Button("") { searching = true }.keyboardShortcut("f").opacity(0).accessibilityHidden(true) }
    }
}

struct LogText: NSViewRepresentable {
    var lines: [LogLine]
    var words: String
    /// Whose lines are mixed here. Empty: the log of one container.
    var sources: [String]
    /// Changes together with the content.
    var mark: String

    func makeCoordinator() -> Coordinator { Coordinator() }
    /// What the text already has: the lines and how many characters each one takes with its time and name.
    final class Coordinator {
        var mark = "", look = "", lines: [LogLine] = [], sizes: [Int] = []
    }

    func makeNSView(context: Context) -> LogScroll { LogScroll() }

    /// A log grows at its end and loses its start. We change only that: redoing 5,000 lines four times a second is slow.
    func updateNSView(_ scroll: LogScroll, context: Context) {
        let shown = context.coordinator, look = sources.joined(separator: "/") + " " + words
        guard shown.mark != mark, let store = scroll.text.textStorage else { return }
        let same = shown.look == look, atEnd = !same || scroll.atEnd
        // We remove the beginning in large portions: each time macOS lays out the whole text again.
        var gone = same ? shown.lines.firstIndex { $0 == lines.first } ?? shown.lines.count : shown.lines.count
        if gone > 1000 || gone == shown.lines.count {
            let before = scroll.height
            store.deleteCharacters(in: NSRange(location: 0, length: min(store.length, shown.sizes[..<gone].reduce(gone, +))))
            shown.lines.removeFirst(gone)
            shown.sizes.removeFirst(gone)
            // Whoever has scrolled the log back is reading it: these lines stay in place.
            if !atEnd { scroll.contentView.scroll(to: NSPoint(x: 0, y: max(0, scroll.contentView.bounds.minY - before + scroll.height))) }
            gone = 0
        }
        let kept = zip(shown.lines[gone...], lines).prefix { $0 == $1 }.count
        let end = shown.sizes[..<(gone + kept)].reduce(max(0, gone + kept - 1), +)
        store.deleteCharacters(in: NSRange(location: end, length: store.length - end))
        let (more, sizes) = content(lines[kept...], after: gone + kept > 0)
        store.append(more)
        if atEnd { scroll.text.scrollToEndOfDocument(nil) }
        scroll.reflectScrolledClipView(scroll.contentView)
        (shown.mark, shown.look) = (mark, look)
        shown.lines[(gone + kept)...] = lines[kept...]
        shown.sizes[(gone + kept)...] = sizes[...]
    }

    /// Lines with a line break between them. after: there are others before them already.
    private func content(_ lines: ArraySlice<LogLine>, after: Bool) -> (NSAttributedString, [Int]) {
        let font = NSFont.monospacedSystemFont(ofSize: 11, weight: .regular)
        let style = NSMutableParagraphStyle()
        style.lineSpacing = 2
        // A long line continues under its text, not under the time.
        let width = min(14, sources.reduce(0) { max($0, $1.count) })
        let letter = ("0" as NSString).size(withAttributes: [.font: font]).width
        style.headIndent = CGFloat(10 + (width > 0 ? width + 2 : 0)) * letter
        let base: [NSAttributedString.Key: Any] = [.font: font, .paragraphStyle: style, .foregroundColor: Look.Log.text]
        let dim = base.merging([.foregroundColor: Look.Log.time]) { $1 }
        let whole = NSMutableAttributedString()
        var sizes: [Int] = []
        for line in lines {
            if after || !sizes.isEmpty { whole.append(NSAttributedString(string: "\n", attributes: base)) }
            let begin = whole.length
            whole.append(NSAttributedString(string: clock(line.time) + "  ", attributes: dim))
            if width > 0 {
                let name = line.source.prefix(width).padding(toLength: width + 2, withPad: " ", startingAt: 0)
                whole.append(NSAttributedString(string: name, attributes: base.merging([.foregroundColor: tint(line.source)]) { $1 }))
            }
            let ink = switch line.level { case .plain: Look.Log.text; case .warning: Look.Log.warning; case .error: Look.Log.error }
            let text = NSMutableAttributedString(string: String(line.text), attributes: base.merging([.foregroundColor: ink]) { $1 })
            mark(words, in: text)
            whole.append(text)
            sizes.append(whole.length - begin)
        }
        return (whole, sizes)
    }

    private func mark(_ words: String, in text: NSMutableAttributedString) {
        guard !words.isEmpty else { return }
        let whole = text.string as NSString
        var from = 0
        while case let place = whole.range(of: words, options: .caseInsensitive, range: NSRange(location: from, length: whole.length - from)), place.length > 0 {
            text.addAttribute(.backgroundColor, value: Look.Log.found, range: place)
            from = NSMaxRange(place)
        }
    }

    private func tint(_ name: String) -> NSColor { Look.Log.names[(sources.firstIndex(of: name) ?? 0) % Look.Log.names.count] }
}

/// While the end of the log is in view, it stays in view after new lines and when the window is resized.
final class LogScroll: NSScrollView {
    /// TextKit 1: it knows the exact height of the text. TextKit 2 guesses it, and the end of the log would drift away.
    let text = NSTextView(usingTextLayoutManager: false)

    init() {
        super.init(frame: .zero)
        text.isEditable = false
        text.drawsBackground = false
        text.textContainerInset = NSSize(width: 8, height: 8)
        text.autoresizingMask = .width
        text.isVerticallyResizable = true
        text.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude)
        text.setAccessibilityLabel("Log")
        documentView = text
        hasVerticalScroller = true
        scrollerStyle = .overlay
        drawsBackground = false
        appearance = NSAppearance(named: .darkAqua) // the log is dark in both themes
    }

    required init?(coder: NSCoder) { nil }

    var height: CGFloat {
        guard let manager = text.layoutManager, let container = text.textContainer else { return 0 }
        manager.ensureLayout(for: container)
        return manager.usedRect(for: container).height + 2 * text.textContainerInset.height
    }

    var atEnd: Bool { contentView.bounds.height < 1 || contentView.bounds.maxY >= height - 24 }

    override func setFrameSize(_ size: NSSize) {
        let end = atEnd
        super.setFrameSize(size)
        if end { text.scrollToEndOfDocument(nil) }
    }
}

/// Local time of a log line: 00:12:31.
@MainActor
func clock(_ time: Substring, in zone: TimeZone = .current) -> String {
    let parts = time.split { !$0.isNumber }.prefix(6).compactMap { Int($0) }
    guard parts.count == 6 else { return "        " }
    // The time zone offset is the same within an hour, and finding it for thousands of lines takes a long time.
    if shift.hour != parts[..<4] || shift.zone != zone {
        var utc = Calendar(identifier: .gregorian)
        utc.timeZone = .gmt
        let date = utc.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2], hour: parts[3])) ?? .now
        shift = (parts[..<4], zone, zone.secondsFromGMT(for: date))
    }
    let seconds = parts[3] * 3600 + parts[4] * 60 + parts[5] + shift.seconds
    let day = (seconds % 86400 + 86400) % 86400
    return String(format: "%02d:%02d:%02d", day / 3600, day / 60 % 60, day % 60)
}
@MainActor
private var shift: (hour: ArraySlice<Int>, zone: TimeZone, seconds: Int) = ([], .gmt, 0)
