// Docker for the checks of the log: containers, their lines and events. It follows daemon/logs.go of moby/moby:
// of the last tail lines it sends those not older than since, and with follow waits for more while the container runs.

import Foundation

final class FakeDocker: @unchecked Sendable {
    private struct Container {
        var project: String
        var running: Bool
        /// Whether it has a log: with the driver none it does not.
        var log: Bool
        /// The time in nanoseconds and the text.
        var lines: [(time: Int, text: String)] = []
        var readers: [Int32] = []
    }

    private let lock = NSRecursiveLock()
    private let door = socket(AF_UNIX, SOCK_STREAM, 0)
    private var containers: [String: Container] = [:]
    private var listeners: [Int32] = []
    private var clock = 1_798_243_951_123_456_789
    /// This many of the next requests for a log will get no answer.
    private var deaf = 0
    /// How many seconds Docker thinks before it sends a log.
    private var pause = 0.0
    private var questions: [String] = []

    /// The requests for logs, as they came.
    var asked: [String] { locked { questions } }
    /// How many connections are waiting for new lines.
    var readers: Int {
        locked { containers.values.flatMap(\.readers).count { var byte: UInt8 = 0; return recv($0, &byte, 1, MSG_PEEK | MSG_DONTWAIT) != 0 } }
    }

    init(_ path: String) {
        unlink(path)
        var place = sockaddr_un()
        place.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutablePointer(to: &place.sun_path) { $0.withMemoryRebound(to: CChar.self, capacity: 104) { _ = strlcpy($0, path, 104) } }
        let bound = withUnsafePointer(to: &place) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(door, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) } }
        precondition(bound == 0 && listen(door, 64) == 0, "no socket \(path)")
        Thread.detachNewThread { [self] in
            while case let client = accept(door, nil, nil), client >= 0 { Thread.detachNewThread { [self] in serve(client) } }
        }
    }

    func add(_ id: String, _ project: String, running: Bool = true, log: Bool = true) {
        locked { containers[id] = Container(project: project, running: running, log: log) }
    }
    func ignore(_ next: Int) { locked { deaf = next } }
    func think(_ seconds: Double) { locked { pause = seconds } }

    /// The container has written a line. `same`: in the same nanosecond as the previous one.
    func say(_ id: String, _ text: String, same: Bool = false) {
        locked {
            if !same { clock += 1_000_000 }
            containers[id]!.lines.append((clock, text))
            containers[id]!.readers.forEach { send($0, frame(clock, text)) }
        }
    }

    /// Whether the container runs. For those who were waiting for its lines, the log ends here.
    func turn(_ id: String, on: Bool) {
        locked {
            containers[id]!.running = on
            hangUp(id)
            listeners.forEach { send($0, Data("{}\n".utf8)) }
        }
    }

    /// Docker has cut the log off, and the container is still running.
    func hangUp(_ id: String) {
        locked {
            containers[id]!.readers.forEach { shutdown($0, SHUT_RDWR) }
            containers[id]!.readers = []
        }
    }

    private func locked<T>(_ work: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return work()
    }

    private func send(_ client: Int32, _ data: Data) { data.withUnsafeBytes { _ = write(client, $0.baseAddress, $0.count) } }

    private func frame(_ time: Int, _ text: String) -> Data {
        let date = Date(timeIntervalSince1970: Double(time / 1_000_000_000)).ISO8601Format().dropLast()
        let line = Data("\(date)\(String(format: ".%09dZ", time % 1_000_000_000)) \(text)\n".utf8)
        return Data([1, 0, 0, 0, 0, 0, UInt8(line.count >> 8), UInt8(line.count & 255)]) + line
    }

    private func serve(_ client: Int32) {
        var on: Int32 = 1, buffer = [UInt8](repeating: 0, count: 4096)
        setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
        let length = recv(client, &buffer, buffer.count, 0)
        let words = String(decoding: buffer[..<max(0, length)], as: UTF8.self).split(separator: " ")
        let place = words.count > 1 ? URLComponents(string: String(words[1])) : nil, parts = place?.path.split(separator: "/").map(String.init) ?? []
        let ask = { (name: String) in place?.queryItems?.first { $0.name == name }?.value }
        let head = { (code: Int) in Data("HTTP/1.0 \(code) -\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\n\r\n".utf8) }
        switch parts.last {
        case "events":
            locked { send(client, head(200)); listeners.append(client) }
            return // this connection lives as long as the check
        case "json":
            let list = locked { containers.sorted { $0.key < $1.key } }.map { id, one in
                #"{"Id":"\#(id)","Names":["/\#(id)"],"State":"\#(one.running ? "running" : "exited")","Status":"Exited (0)","Labels":{"com.docker.compose.project":"\#(one.project)"}}"#
            }
            send(client, head(200) + Data("[\(list.joined(separator: ","))]".utf8))
        case "start", "stop":
            turn(parts[1], on: parts.last == "start")
            send(client, head(204))
        case "logs":
            let (silent, wait) = locked { questions.append(String(words[1])); deaf -= 1; return (deaf >= 0, pause) }
            guard !silent else { break }
            Thread.sleep(forTimeInterval: wait)
            let since = ask("since").map { from in from.split(separator: ".").reduce(0) { $0 * 1_000_000_000 + (Int($1) ?? 0) } } ?? 0
            let stays = locked {
                guard let one = containers[parts[1]], one.log else { send(client, head(501)); return false }
                send(client, one.lines.suffix(Int(ask("tail") ?? "") ?? 0).filter { $0.time >= since }.reduce(head(200)) { $0 + frame($1.time, $1.text) })
                if one.running, ask("follow") == "1" { containers[parts[1]]!.readers.append(client); return true }
                return false
            }
            if stays { return }
        default: break
        }
        close(client)
    }
}
