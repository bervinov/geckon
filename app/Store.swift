// The state of the app. While the window is not visible, nothing is polled: changes come from Docker (/events) and from
// the geckon folder, where docker.sock appears and vanishes. An open window also needs memory and CPU, so it asks every two
// seconds. This does not wake sleeping projects: geckon status reads only counters of Linux, not the memory of programs.
//
// Everything the window sees is changed on the main thread, and the compiler makes sure of it (@MainActor).
// Other threads wait for the geckon command and for Docker, and come back through DispatchQueue.main.

import AppKit
import Combine

@MainActor
final class Store: ObservableObject {
    /// nil: not asked yet.
    @Published var status: Status?
    @Published var items: [Item] = []
    @Published var picked: String?
    /// What is being done now: to a project or container by its name, "" is geckon itself.
    @Published var doing: [String: Deed] = [:]
    @Published var trouble: String?
    let journal = LogStore()
    /// An action has failed. Without this the user would not learn about it when there is no window.
    var failed: (() -> Void)?
    /// The app has to be moved first (see Home.misplaced), and until then it asks and does nothing.
    let misplaced: Bool

    init(misplaced: Bool = Home.misplaced) { self.misplaced = misplaced }

    /// The window is closed, not visible (minimized, behind another window, on another desktop) or visible.
    enum Window { case closed, covered, visible }
    var window = Window.closed { didSet { if window != oldValue { window == .visible ? refresh() : pause() } } }

    private static let pace = 2.0
    private let queue = DispatchQueue(label: "geckon")
    private var timer: Timer?
    private var asking = false
    /// The last question got no answer, and trouble says so.
    private var deaf = false
    /// How many times geckon was asked. The live check needs it.
    private(set) var asked = 0
    private var again = false
    private var last = Date.distantPast
    private var listed: [Listed] = []
    /// The list of Docker changes only with events, so it is taken only when something has happened.
    private var stale = true
    private var folder: DispatchSourceFileSystemObject?
    private var listening = false
    /// In how many seconds to try Docker again when it does not answer.
    private var patience = 2.0

    var on: Bool { status.map { $0.state != .off } ?? false }
    var asleep: Int { items.count { $0.mood == .asleep } }
    var item: Item? { items.first { $0.id == picked } }
    /// The memory of geckon itself, and how much of it went back to the Mac while projects sleep.
    var memory: Int { status?.memory ?? 0 }
    var back: Int { items.reduce(0) { $0 + $1.onDisk } }

    /// How geckon as a whole is, in two words.
    var sentence: String {
        switch (doing[""], status?.state) {
        case (.stop, _): "shutting down"
        case (.start, .off), (_, .starting): "starting"
        case (_, .preparing): "first start"
        case (_, .running): asleep == 0 ? "running" : "running, \(asleep) asleep"
        case (_, .off): "off"
        case (_, .lost): "needs a restart"
        case (_, nil): misplaced ? "not in Applications" : trouble == nil ? "…" : Home.program() == nil ? "not found" : "not answering"
        }
    }

    static let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""

    /// A newer app was put into the place of the old one, and the old geckon does not stop by itself.
    var news: String? {
        guard on, let status, Self.newer(Self.version, status.version) else { return nil }
        return "Version \(status.version) is still running. Turn it off and on again to switch to \(Self.version)"
    }

    /// 0.10 is newer than 0.9.
    static func newer(_ one: String, _ other: String) -> Bool { one.compare(other, options: .numeric) == .orderedDescending }

    func begin() {
        watchFolder()
        refresh()
    }

    // MARK: questions

    /// Soon, but not more often than every two seconds.
    func soon() {
        guard timer == nil || window != .visible else { return }
        schedule(max(0, Self.pace - Date().timeIntervalSince(last)))
    }

    private func schedule(_ delay: Double) {
        timer?.invalidate()
        timer = Timer(timeInterval: delay, repeats: false) { [weak self] _ in MainActor.assumeIsolated { self?.refresh() } }
        timer!.tolerance = delay / 5
        RunLoop.main.add(timer!, forMode: .common)
    }

    private func pause() {
        timer?.invalidate()
        timer = nil
        follow()
    }

    /// A closed window needs no log. One that is not visible needs what is already written, and new lines can wait.
    private func follow() {
        let open = window != .closed
        journal.follow(open ? picked : nil, open ? item?.boxes ?? [] : [], live: window == .visible)
    }

    func refresh() {
        guard !misplaced else { return }
        guard !asking else { return again = true }
        (asking, again, last, asked) = (true, false, Date(), asked + 1)
        let needList = stale
        stale = false
        queue.async { [self] in
            let answer = Result { try Geckon.status() }
            var list: [Listed]?, failed: Error?
            if case .success(let status) = answer, status.state == .running, needList {
                do { list = try Docker.list() } catch { failed = error }
            }
            DispatchQueue.main.async { self.took(answer, list, failed) }
        }
    }

    private func took(_ answer: Result<Status, Error>, _ list: [Listed]?, _ failed: Error?) {
        asking = false
        if failed != nil { stale = true }
        switch answer {
        case .success(let new):
            if deaf { (deaf, trouble) = (false, nil) }
            if let list { listed = list }
            if new.state != .running { (listed, stale) = ([], true) }
            let fresh = geckonItems(new, before: status, listed)
            if fresh != items { items = fresh }
            if new != status { status = new }
            if new.state != .off && new.state != .lost { listen() }
        case .failure(let error):
            (deaf, stale) = (true, true) // this time the list of containers was not taken from Docker
            tell(error)
        }
        // While Docker is silent or off, no projects are seen, but the choice of the user and the log wait for them.
        let whole = failed == nil && status?.state == .running
        if picked == nil || whole && item == nil { picked = items.first { $0.mood == .running }?.id ?? items.first?.id }
        if list != nil { journal.changed() }
        if whole { follow() }
        if window == .visible {
            schedule(again ? 0 : Self.pace)
        } else {
            timer = nil
            if again { soon() }
        }
    }

    func pick(_ id: String?) {
        guard picked != id else { return }
        picked = id
        follow()
    }

    func tell(_ error: Error) {
        trouble = (error as? Failure)?.text ?? error.localizedDescription
    }

    // MARK: events

    /// The geckon folder tells about a start or stop from a terminal. Before the first start there is none, we learn on opening.
    private func watchFolder() {
        guard folder == nil else { return }
        let descriptor = open(Home.folder, O_EVTONLY)
        guard descriptor >= 0 else { return }
        let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: descriptor, eventMask: [.write, .delete, .rename], queue: .main)
        source.setEventHandler { [weak self, unowned source] in
            if !source.data.isDisjoint(with: [.delete, .rename]) {
                source.cancel()
                self?.folder = nil
            }
            self?.soon()
        }
        source.setCancelHandler { close(descriptor) }
        source.resume()
        folder = source
    }

    /// Listens to Docker while geckon is on. Waiting for an event costs nothing: the thread sleeps.
    private func listen() {
        watchFolder()
        guard !listening else { return }
        listening = true
        Thread.detachNewThread { [weak self] in
            while let wire = try? Docker.events() {
                DispatchQueue.main.async {
                    self?.patience = 2
                    self?.happened() // Docker has just answered, but before that it may still have been starting
                }
                while wire.body() != nil { DispatchQueue.main.async { self?.happened() } }
            }
            // Docker is still starting, or geckon is being stopped. In the second case the folder tells about it too.
            DispatchQueue.main.async {
                guard let self else { return }
                DispatchQueue.main.asyncAfter(deadline: .now() + self.patience) {
                    self.listening = false
                    self.soon()
                }
                self.patience = min(2 * self.patience, 30)
            }
        }
    }

    private func happened() {
        stale = true
        soon()
    }

    // MARK: actions

    func power(_ on: Bool, sure: Bool = false) {
        guard on || sure || mayStop() else { return }
        perform("", on ? .start : .stop) {
            try Geckon.command(on ? ["start"] : ["stop"])
        }
    }

    /// Turning geckon off stops all containers, so if there are any, we ask the user first.
    private func mayStop() -> Bool {
        let working = items.flatMap(\.boxes).count { $0.mood != .stopped }
        guard working > 0 else { return true }
        let alert = NSAlert()
        alert.messageText = "Turn geckon off?"
        alert.informativeText = Self.warning(working)
        alert.addButton(withTitle: "Turn off")
        alert.addButton(withTitle: "Cancel")
        NSApp.activate()
        // Without a window the question was all we had open: give the keyboard back to the program that had it.
        defer { if window == .closed { NSApp.hide(nil) } }
        return alert.runModal() == .alertFirstButtonReturn
    }

    static func warning(_ working: Int) -> String {
        "\(count(working, "container")) will stop. Images and data stay."
    }

    func perform(_ deed: Deed, _ item: Item) {
        perform(item.id, deed) {
            switch deed {
            case .sleep, .wake: try Geckon.command([deed.rawValue, item.name])
            case .start: try inOrder(item.boxes.filter { $0.mood == .stopped }).forEach { try Docker.ask("POST", "/containers/\($0.id)/start") }
            case .stop: try inOrder(item.boxes.filter { $0.mood != .stopped }).reversed().forEach { try Docker.ask("POST", "/containers/\($0.id)/stop") }
            }
        }
    }

    func perform(_ deed: Deed, _ box: Box) {
        perform(box.id, deed) { try Docker.ask("POST", "/containers/\(box.id)/\(deed.rawValue)") }
    }

    func autostart(_ on: Bool) {
        perform("autostart", on ? .start : .stop) { try Geckon.command(["autostart", on ? "on" : "off"]) }
    }

    /// The docker command works with us from now on. If this Mac has none, it is downloaded.
    func connect() {
        perform(Self.command, .start) { try Geckon.command(["use", "--path"]) }
    }
    static let command = "the docker command" // no project has such a name

    func sleepAfter(_ seconds: Int) {
        do {
            try Home.set("sleep_after", String(seconds))
            status?.sleepAfter = seconds
        } catch { tell(error) }
        refresh()
    }

    private func perform(_ id: String, _ deed: Deed, _ work: @escaping @Sendable () throws -> Void) {
        guard doing[id] == nil, !misplaced else { return }
        (doing[id], trouble) = (deed, nil)
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            let done = Result(catching: work)
            DispatchQueue.main.async { [self] in
                doing[id] = nil
                if case .failure(let error) = done {
                    deaf = false // now trouble is not about the silence of geckon, and its answer will not erase this
                    tell(error)
                    failed?()
                }
                stale = true
                refresh()
            }
        }
        // geckon start takes a while, and the window shows what is going on.
        if id.isEmpty { soon() }
    }
}

/// The geckon command.
enum Geckon {
    /// geckon status itself waits for the background process no longer than ten seconds, so this means it is broken.
    static func status(within limit: Double = 20) throws -> Status {
        let (code, answer, said) = try run(["status", "--json"], within: limit)
        if let status = Status.read(answer) { return status }
        // A program older than the app does not know this option and prints its help.
        throw Failure(text: code == 2 ? "This geckon is too old for the app, please update it"
            : !said.isEmpty ? said : "The app and geckon are of different versions, please update both")
    }

    static func command(_ arguments: [String]) throws {
        let (code, _, said) = try run(arguments)
        guard code != 0 else { return }
        let words = "geckon " + arguments.joined(separator: " ")
        throw Failure(text: said.isEmpty ? "\(words) failed with code \(code)" : said)
    }

    /// Only questions have a limit: the first start downloads Docker for minutes, a stop waits for databases to save.
    private static func run(_ arguments: [String], within limit: Double? = nil) throws -> (code: Int32, answer: Data, said: String) {
        guard let program = Home.program() else {
            throw Failure(text: "The geckon program is not found. If it is not in ~/.local or Homebrew, start it in Terminal: geckon start")
        }
        let process = Process(), answer = Pipe(), said = Pipe()
        process.executableURL = URL(fileURLWithPath: program)
        process.arguments = arguments // we add no variables: geckon keeps its own in the autostart service and compares them
        (process.standardInput, process.standardOutput, process.standardError) = (FileHandle.nullDevice, answer, said)
        try process.run()
        let id = process.processIdentifier, alarm = DispatchWorkItem { kill(id, SIGTERM) }
        if let limit { DispatchQueue.global().asyncAfter(deadline: .now() + limit, execute: alarm) }
        // We read both outputs at once: a command that has no room to write to one of them would never end.
        let errors = Reading(said.fileHandleForReading)
        let text = answer.fileHandleForReading.readDataToEndOfFile()
        let clean = String(decoding: errors.wait(), as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        alarm.cancel() // another process may get this number later
        process.waitUntilExit()
        if limit != nil, process.terminationReason == .uncaughtSignal {
            throw Failure(text: "geckon does not answer. If this does not pass, run in Terminal: geckon stop, then geckon start")
        }
        let name = "geckon: "
        return (process.terminationStatus, text, clean.hasPrefix(name) ? String(clean.dropFirst(name.count)) : clean)
    }
}

/// Reads to the end in a thread of its own.
private final class Reading: @unchecked Sendable {
    private var data = Data()
    private let done = DispatchSemaphore(value: 0)

    init(_ file: FileHandle) {
        Thread.detachNewThread { [self] in
            data = file.readDataToEndOfFile()
            done.signal()
        }
    }

    func wait() -> Data {
        done.wait()
        return data
    }
}
