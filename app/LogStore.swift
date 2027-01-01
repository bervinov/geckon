// The log of the chosen project: one connection to Docker for each of its containers.

import Combine
import Foundation

@MainActor
final class LogStore: ObservableObject {
    @Published private(set) var journal = Journal()
    /// Docker has answered about each container. Before that, there may be no lines just because they are on the way.
    @Published private(set) var answered = false
    /// Grows with each change: comparing thousands of lines costs more.
    private(set) var version = 0

    /// How we read the log of one container.
    private struct Tail {
        /// The number of this reading, nil: not reading now. A reading can be given up before it is answered.
        var turn: Int?
        var wire: Wire?
        /// We also wait for what the container writes later.
        var live = false
        /// Docker has already sent everything that was written.
        var heard = false
        /// No new lines to wait for: the container is stopped or has no log. True until something happens in Docker.
        var done = false
        /// The time of the last line, we will go on from it.
        var last: Substring?

        mutating func stop() {
            wire?.stop()
            (turn, wire) = (nil, nil)
        }
    }

    private var owner: String?
    private var tails: [String: Tail] = [:]
    private var live = false
    private var turn = 0
    private var waiting: [LogLine] = []
    private var due = false
    private var flood = false

    /// Ready lines, for screenshots and checks.
    func show(_ lines: [LogLine]) {
        clear()
        journal.add(lines)
        answered = true
    }

    private func clear() {
        (journal, waiting, answered, version) = (Journal(), [], false, version + 1)
    }

    /// Whose log to show: a project and its containers. Lines are erased only when another project is chosen, else we go on
    /// from the last one. If the window is not visible (live is false), we read what is written and keep no connections.
    func follow(_ owner: String?, _ boxes: [Box], live: Bool) {
        if owner != self.owner { clear() }
        for (id, tail) in tails where owner != self.owner || !boxes.contains(where: { $0.id == id }) {
            tail.wire?.stop()
            tails[id] = nil
        }
        (self.owner, self.live) = (owner, live)
        for box in boxes {
            let tail = tails[box.id] ?? Tail()
            if tail.turn == nil, !tail.done {
                read(box, first: boxes.count > 1 ? 300 : 1000)
            } else if tail.live, !live {
                tails[box.id]?.stop()
            }
        }
    }

    /// Something happened in Docker. A stopped container could start, write its lines and finish while we did not look.
    func changed() {
        tails.keys.forEach { tails[$0]?.done = false }
    }

    /// First we take what is already written: such an answer ends, so we know that this is all. Then we wait for more.
    private func read(_ box: Box, first: Int) {
        turn += 1
        var tail = tails[box.id] ?? Tail()
        tail.turn = turn
        tail.live = live && tail.heard && box.mood != .stopped
        tails[box.id] = tail
        let (mine, since, follow) = (turn, tail.last, tail.live)
        // Docker sends lines from the given time inclusive, so the last line comes once more.
        let known = [journal.lines, waiting].joined().filter { $0.source == box.short && $0.time >= since ?? "" }
        Thread.detachNewThread { [weak self] in
            var old = known, done: Bool?
            do {
                let log = try Docker.logs(box.id, last: since == nil ? first : Journal.limit, since: since, follow: follow)
                if let (wire, start) = log {
                    DispatchQueue.main.async { self?.keep(wire, box.id, mine) }
                    var reader = start
                    while let more = wire.body(within: follow ? nil : 10) {
                        let lines = reader.read(more, from: box.short).filter { line in
                            guard let at = old.firstIndex(of: line) else { return true }
                            old.remove(at: at)
                            return false
                        }
                        if !lines.isEmpty { DispatchQueue.main.async { self?.add(lines, box.id, mine) } }
                    }
                }
                done = log == nil || box.mood == .stopped
            } catch {} // Docker is still starting, we will ask again together with the projects
            DispatchQueue.main.async { [done] in self?.ended(box, mine, done) }
        }
    }

    private func keep(_ wire: Wire, _ id: String, _ whose: Int) {
        if tails[id]?.turn == whose { tails[id]?.wire = wire } else { wire.stop() }
    }

    private func add(_ lines: [LogLine], _ id: String, _ whose: Int) {
        guard tails[id]?.turn == whose else { return }
        // An error message of Docker comes without a time.
        if let line = lines.last(where: { Docker.moment($0.time) != nil }) { tails[id]?.last = line.time }
        waiting += lines
        if waiting.count > 2 * Journal.limit {
            waiting.sort { $0.time < $1.time }
            waiting.removeFirst(waiting.count - Journal.limit)
        }
        update()
    }

    /// `done`: no new lines to wait for, nil: Docker has not answered.
    private func ended(_ box: Box, _ whose: Int, _ done: Bool?) {
        guard var tail = tails[box.id], tail.turn == whose else { return }
        tail.stop()
        if let done { (tail.heard, tail.done) = (true, done) }
        tails[box.id] = tail
        update()
        if live, done == false, !tail.live { read(box, first: Journal.limit) }
    }

    /// A program can write thousands of lines a second. Four updates are enough for the window, one in such a flood.
    private func update() {
        guard !due else { return }
        due = true
        DispatchQueue.main.asyncAfter(deadline: .now() + (flood ? 1 : 0.25)) { [self] in
            (due, flood) = (false, waiting.count > 1000)
            if !waiting.isEmpty {
                journal.add(waiting)
                (waiting, version) = ([], version + 1)
            }
            let all = !tails.isEmpty && tails.values.allSatisfy(\.heard)
            if answered != all { answered = all }
        }
    }
}
