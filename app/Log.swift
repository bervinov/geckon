// The log: parses what Docker sends and keeps the lines in order.

import Foundation

struct LogLine: Equatable {
    /// Time the way Docker writes it: 2026-12-26T00:12:31.123456789Z. Such strings can be compared as they are.
    var time: Substring
    var source: String
    var text: Substring
    var level = Level.plain

    /// How serious a line is, by its own words. stderr says nothing: Postgres, nginx and Python write everything to it.
    enum Level {
        case plain, warning, error

        private static let words: [(Level, NSRegularExpression)] = [
            (.error, #"\b(ERROR|FATAL|PANIC|CRITICAL|EMERG)\b|\[(error|fatal|crit|alert|emerg)\]|level"?[=:] ?"?(error|fatal|panic)|^(fatal|panic|error|\w*Error):"#),
            (.warning, #"\b(WARN|WARNING)\b|\[(warn|warning)\]|level"?[=:] ?"?warn|^warning:"#),
        ].map { ($0, try! NSRegularExpression(pattern: $1)) }

        /// The word is near the start of the line, we do not look further than a hundred letters.
        init(of text: Substring) {
            let begin = String(text.prefix(100)), whole = NSRange(begin.startIndex..., in: begin)
            self = Self.words.first { $0.1.firstMatch(in: begin, range: whole) != nil }?.0 ?? .plain
        }
    }
}

/// Docker sends frames: a byte with the stream, three zeros, length, data. A container with a tty sends plain text.
struct LogReader {
    var framed: Bool
    private var bytes = Data()
    /// The start of a line whose end has not come yet, separate for stdout and stderr.
    private var open = [Data(), Data()]

    init(framed: Bool) { self.framed = framed }

    mutating func read(_ more: Data, from source: String) -> [LogLine] {
        guard framed else { return lines(more, 0, source) }
        bytes += more
        var found: [LogLine] = [], rest = bytes[...]
        while rest.count >= 8 {
            let head = [UInt8](rest.prefix(8))
            let size = head[4...].reduce(0) { $0 << 8 | Int($1) }
            guard rest.count >= 8 + size else { break }
            found += lines(rest.dropFirst(8).prefix(size), head[0] == 2 ? 1 : 0, source)
            rest = rest.dropFirst(8 + size)
        }
        bytes = Data(rest) // once for everything that has come: it may hold hundreds of frames
        return found
    }

    private mutating func lines(_ data: Data, _ stream: Int, _ source: String) -> [LogLine] {
        open[stream] += data
        guard let end = open[stream].lastIndex(of: 10) else { return [] }
        let whole = open[stream][..<end]
        open[stream] = Data(open[stream][(end + 1)...])
        return whole.split(separator: 10, omittingEmptySubsequences: false).map { line in
            let text = plain(String(decoding: line, as: UTF8.self))
            let space = text.firstIndex(of: " ") ?? text.endIndex
            let words = text[space...].dropFirst()
            return LogLine(time: text[..<space], source: source, text: words, level: .init(of: words))
        }
    }
}

/// Without colors and other commands for a terminal: ESC [ numbers letter.
func plain(_ text: String) -> String {
    guard text.contains(where: { $0 == "\u{1b}" || $0 == "\r" || $0 == "\r\n" }) else { return text }
    var clean = "", escape = false
    for letter in text.unicodeScalars {
        if escape {
            escape = letter == "[" || !letter.properties.isAlphabetic
        } else if letter == "\u{1b}" {
            escape = true
        } else if letter != "\r" {
            clean.unicodeScalars.append(letter)
        }
    }
    return clean
}

/// Lines of several containers in order of time. Keeps the last `limit` of them.
struct Journal {
    static let limit = 5000
    private(set) var lines: [LogLine] = []

    /// Logs of containers arrive one after another, and their lines interleave. When the order is almost right, sorting
    /// costs nothing, and it leaves lines with the same time as they were.
    mutating func add(_ new: [LogLine]) {
        lines += new
        lines.sort { $0.time < $1.time }
        lines.removeFirst(max(0, lines.count - Self.limit))
    }

    func found(_ words: String, _ source: String?) -> [LogLine] {
        lines.filter { (source == nil || $0.source == source) && (words.isEmpty || $0.text.localizedCaseInsensitiveContains(words)) }
    }
}
