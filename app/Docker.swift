// Talks to Docker over its socket, with just as much HTTP as needed. With HTTP/1.0 there are no chunked answers.

import Foundation

struct Failure: Error { var text: String }

/// One connection. It can be closed from another thread, and then reading ends.
final class Wire: @unchecked Sendable {
    private let socket: Int32
    private var rest = Data()

    init(_ path: String) throws {
        socket = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        var place = sockaddr_un()
        place.sun_family = sa_family_t(AF_UNIX)
        let room = MemoryLayout.size(ofValue: place.sun_path)
        let fits = withUnsafeMutablePointer(to: &place.sun_path) { $0.withMemoryRebound(to: CChar.self, capacity: room) { strlcpy($0, path, room) < room } }
        let size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let connected = fits && withUnsafePointer(to: &place) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(socket, $0, size) == 0 } }
        guard connected else { throw Failure(text: "Docker does not answer") }
        var on: Int32 = 1
        setsockopt(socket, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
    }

    deinit { Darwin.close(socket) }

    func stop() { shutdown(socket, SHUT_RDWR) }

    func send(_ request: String) throws {
        var data = Data(request.utf8)
        while !data.isEmpty {
            let sent = data.withUnsafeBytes { write(socket, $0.baseAddress, $0.count) }
            guard sent > 0 else { throw Failure(text: "Docker does not answer") }
            data = data.dropFirst(sent)
        }
    }

    /// The next piece, nil at the end. If the other side closes the connection at the very moment when we
    /// fall asleep in read(), macOS 27 may never wake us. poll() does not have this bug (see src/http.rs).
    func more(within seconds: Int? = nil) -> Data? {
        var buffer = [UInt8](repeating: 0, count: 64 << 10)
        while true {
            let length = recv(socket, &buffer, buffer.count, MSG_DONTWAIT)
            if length > 0 { return Data(buffer[..<length]) }
            guard length < 0, errno == EAGAIN || errno == EINTR else { return nil }
            var event = pollfd(fd: socket, events: Int16(POLLIN), revents: 0)
            if poll(&event, 1, seconds.map { Int32($0 * 1000) } ?? -1) == 0 { return nil }
        }
    }

    /// The headers of the answer. If the start of the body came with them, body returns it.
    func head(within seconds: Int?) throws -> (code: Int, text: String) {
        let end = Data("\r\n\r\n".utf8)
        while true {
            if let found = rest.range(of: end) {
                let head = String(decoding: rest[..<found.lowerBound], as: UTF8.self)
                rest = Data(rest[found.upperBound...])
                return (head.split(separator: " ").dropFirst().first.flatMap { Int($0) } ?? 0, head)
            }
            guard let more = more(within: seconds) else { throw Failure(text: "Docker does not answer") }
            rest += more
        }
    }

    func body(within seconds: Int? = nil) -> Data? {
        defer { rest = Data() }
        return rest.isEmpty ? more(within: seconds) : rest
    }
}

enum Docker {
    /// A request with a short answer. Stopping a container waits for its program, so this needs a lot of patience.
    @discardableResult
    static func ask(_ method: String, _ path: String, within seconds: Int = 90) throws -> Data {
        let wire = try Wire(Home.docker)
        try wire.send("\(method) \(path) HTTP/1.0\r\nContent-Length: 0\r\n\r\n")
        let (code, _) = try wire.head(within: seconds)
        var answer = Data()
        while let more = wire.body(within: seconds) { answer += more }
        // 304: the container is already started or stopped, and that is what we wanted.
        guard 200..<300 ~= code || code == 304 else {
            let said = (try? JSONSerialization.jsonObject(with: answer) as? [String: String])?["message"]
            throw Failure(text: said ?? "Docker answered with an error \(code)")
        }
        return answer
    }

    static func list() throws -> [Listed] {
        guard let list = Listed.read(try ask("GET", "/containers/json?all=1", within: 10)) else {
            throw Failure(text: "Docker sent a list this app does not understand")
        }
        return list
    }

    /// The connection on which Docker reports changes: a container was started, stopped, put to sleep or woken.
    static func events() throws -> Wire {
        let filter = #"{"type":["container"],"event":["create","start","die","destroy","pause","unpause","rename","health_status"]}"#
        let wire = try Wire(Home.docker)
        try wire.send("GET /events?filters=\(filter.addingPercentEncoding(withAllowedCharacters: .alphanumerics)!) HTTP/1.0\r\n\r\n")
        guard try wire.head(within: 10).code == 200 else { throw Failure(text: "Docker does not answer") }
        return wire
    }

    /// The log of a container: at most `last` of its last lines, from the time `since` on. With `follow`, also
    /// everything it writes later. This does not wake the project. nil: the container has no log.
    static func logs(_ id: String, last: Int, since: Substring?, follow: Bool) throws -> (Wire, LogReader)? {
        let wire = try Wire(Home.docker), from = since.flatMap(moment).map { "&since=" + $0 } ?? ""
        try wire.send("GET /containers/\(id)/logs?stdout=1&stderr=1&timestamps=1&follow=\(follow ? 1 : 0)&tail=\(last)\(from) HTTP/1.0\r\n\r\n")
        let (code, head) = try wire.head(within: 10)
        return code == 200 ? (wire, LogReader(framed: head.contains("multiplexed-stream"))) : nil
    }

    /// 2026-12-26T00:12:31.123456789Z -> 1798243951.123456789, this is how Docker understands since. nil: not a time.
    static func moment(_ time: Substring) -> String? {
        var parts = tm()
        guard time.utf8.count == 30, strptime(String(time), "%Y-%m-%dT%H:%M:%S", &parts) != nil else { return nil }
        return "\(timegm(&parts))" + time.dropFirst(19).dropLast()
    }
}
