// Checks of the logic: geckon.app/Contents/MacOS/geckon-app --selftest. They need no geckon, no Docker and no screen.

import SwiftUI

@MainActor
enum Selftest {
    private static var bad = 0

    static func run() -> Bool {
        let tests: [(String, () throws -> Void)] = [
            ("the answer of geckon", answer), ("projects and containers", merging), ("CPU use from two answers", load), ("states of containers", states),
            ("the order of starting", order), ("numbers and words", words), ("the settings file", config), ("the command geckon", command), ("errors", troubles),
            ("frames of a log", frames), ("lines of a log", journal), ("a log on the screen", scrolling), ("the log while the window is not visible", unseen),
            ("a log with interruptions", patchy), ("the menu of the icon", menu), ("the app without its window", life), ("the About panel", about), ("the icon of the app", icon),
            ("the window for VoiceOver", window), ("the first steps of a new user", steps), ("a newer app over a running geckon", outdated),
            ("long names, 30 containers, a small window", tight),
        ]
        for (name, test) in tests {
            let before = bad
            do { try test() } catch { same("\(error)", "no errors") }
            print(bad == before ? "ok    \(name)" : "FAIL  \(name)")
        }
        try? FileManager.default.removeItem(atPath: Home.folder)
        return bad == 0
    }

    /// A folder of our own, and a macOS in Russian: what it adds to our menu and panels has to be in English anyway.
    static func prepare() {
        setenv("GECKON_HOME", NSTemporaryDirectory() + "geckon-app-\(getpid())", 1)
        UserDefaults.standard.setVolatileDomain(["AppleLanguages": ["ru"]], forName: UserDefaults.argumentDomain)
        try? FileManager.default.createDirectory(atPath: Home.folder, withIntermediateDirectories: true)
        // No window comes to the screen, a person is working there. The place of the real window in the settings stays as it is.
        let nothing: @convention(block) (AnyObject) -> Bool = { _ in false }
        for name in ["orderFront:", "makeKeyAndOrderFront:", "orderFrontRegardless", "setFrameAutosaveName:"] {
            class_getInstanceMethod(NSWindow.self, Selector((name))).map { _ = method_setImplementation($0, imp_implementationWithBlock(nothing)) }
        }
    }

    private static func same<T: Equatable>(_ got: T, _ want: T, line: Int = #line) {
        guard got != want else { return }
        bad += 1
        print("      line \(line): got \(got), expected \(want)")
    }

    /// Runs the main loop until this comes true, but no longer than five seconds.
    private static func wait(_ until: () -> Bool) {
        let begin = Date()
        while !until(), Date().timeIntervalSince(begin) < 5 { RunLoop.main.run(until: Date() + 0.01) }
    }

    /// Instead of geckon, a script that answers the way we need.
    private static func pretend(_ script: String, _ test: () throws -> Void) throws {
        let file = NSTemporaryDirectory() + "geckon-app-\(getpid()).sh", was = ProcessInfo.processInfo.environment["GECKON_BIN"]
        try ("#!/bin/sh\n" + script).write(toFile: file, atomically: true, encoding: .utf8)
        chmod(file, 0o700)
        setenv("GECKON_BIN", file, 1)
        defer {
            if let was { setenv("GECKON_BIN", was, 1) } else { unsetenv("GECKON_BIN") }
            try? FileManager.default.removeItem(atPath: file)
        }
        try test()
    }

    private static func said(_ work: () throws -> Void) -> String {
        do { try work() } catch { return (error as? Failure)?.text ?? "\(error)" }
        return "no errors"
    }

    private static func read(_ text: String) throws -> Status {
        guard let status = Status.read(Data(text.utf8)) else { throw Failure(text: "cannot read the answer") }
        return status
    }

    private static func sample() -> Store {
        let store = Store()
        Shot.fill(store)
        store.picked = "shop"
        return store
    }

    private static func answer() throws {
        let status = try read(Shot.status)
        same(status.state, .running)
        same(status.projects?.map(\.name), ["analytics", "blog", "shop", "mailpit"])
        same(status.projects?[2].containers[0].ports, [Status.Port(port: 3000, inner: 3000, type: "tcp", url: "http://localhost:3000")])
        same(status.projects?[0].asleepFor, 10800)
        // geckon that is off, and a field that the app does not know yet.
        let off = try read(#"{"version":"9","state":"off","autostart":false,"sleep_after":0,"memory":0,"cpu_ms":0,"at_ms":5,"prepared":null,"troubles":[],"projects":[],"new":{"a":1}}"#)
        same([off.state == .off, off.sleepAfter == 0, off.projects == []], [true, true, true])
        same(Status.read(Data("geckon is not running\n".utf8)), nil)
        same(Status.read(Data()), nil)
    }

    private static func merging() throws {
        let store = sample()
        same(store.items.map(\.name), ["analytics", "blog", "shop", "wiki", "mailpit"])
        same(store.items.map(\.mood), [.asleep, .asleep, .running, .stopped, .running])
        same(store.items.map(\.compose), [true, true, true, true, false])
        same(store.item?.boxes.map(\.short), ["api", "cache", "db", "web"])
        same(store.item?.sites, ["http://shop.localhost", "http://api.shop.localhost", "http://web.shop.localhost"])
        same(store.back, [1153433600, 146800640, 188743680, 429916160].reduce(0, +))
        same(store.asleep, 2)

        let listed = [
            #"{"Id":"1","Names":["/a-web-1"],"State":"exited","Status":"Exited (1) 3 minutes ago","Labels":{"com.docker.compose.project":"a","com.docker.compose.service":"web"}}"#,
            #"{"Id":"2","Names":["/a-web-2"],"State":"exited","Status":"Exited (0) 1 hour ago","Labels":{"com.docker.compose.project":"a","com.docker.compose.service":"web","com.docker.compose.container-number":"2"}}"#,
            #"{"Id":"3","Names":["/a-run-x"],"State":"exited","Status":"Exited (0) 1 hour ago","Labels":{"com.docker.compose.project":"a","com.docker.compose.oneoff":"True"}}"#,
            #"{"Id":"4","Names":["/alone"],"Image":"nginx@sha256:12","State":"created","Status":"Created","Labels":{}}"#,
        ]
        let list = Listed.read(Data("[\(listed.joined(separator: ","))]".utf8)) ?? []
        same(list.count, 4)
        let linked = try read(#"{"version":"1","state":"running","autostart":false,"sleep_after":900,"memory":1,"cpu_ms":0,"at_ms":1,"troubles":[],"projects":[{"name":"a+b","compose":true,"containers":[{"id":"9","name":"b-db-1","memory":5,"on_disk":0,"cpu_ms":0,"ports":[],"sites":[]}]}]}"#)
        let items = geckonItems(linked, before: nil, list)
        same(items.map(\.name), ["a+b", "alone"]) // the stopped web went to its own project, though that shares a network
        same(items[0].boxes.map(\.short), ["b-db-1", "web", "web 2"])
        same(items[0].boxes.map(\.mood), [.running, .stopped, .stopped])
        same(items[1].boxes[0].image, "nginx")
    }

    private static func load() throws {
        let answer = { (ms: Int, at: Int) in
            try read(#"{"version":"1","state":"running","autostart":false,"sleep_after":900,"memory":1,"cpu_ms":0,"at_ms":\#(at),"troubles":[],"projects":[{"name":"a","compose":false,"containers":[{"id":"1","name":"a","memory":5,"on_disk":0,"cpu_ms":\#(ms),"ports":[],"sites":[]}]}]}"#)
        }
        let first = try answer(1000, 10_000)
        same(geckonItems(first, before: nil, [])[0].cpu, nil)
        same(geckonItems(try answer(1500, 12_000), before: first, [])[0].cpu, 0.25)
        same(geckonItems(try answer(20, 12_000), before: first, [])[0].cpu, nil) // restarted
        same(geckonItems(first, before: first, [])[0].cpu, nil)
    }

    private static func states() {
        let item = { (state: String, status: String) -> Item? in
            let list = Listed.read(Data(#"[{"Id":"1","Names":["/a"],"State":"\#(state)","Status":"\#(status)"}]"#.utf8)) ?? []
            return geckonItems(Status(), before: nil, list).first
        }
        let look = { (state: String, status: String) -> String in
            let box = item(state, status)?.boxes.first
            return "\(box?.note ?? "") \(box?.bad == true)"
        }
        same(look("exited", "Exited (0) 2 days ago"), " false")
        same(look("exited", "Exited (137) 2 days ago"), " false")
        same(look("exited", "Exited (2) 2 days ago"), "exit code 2 true")
        same(look("restarting", "Restarting (1) 5 seconds ago"), "restarting true")
        same(look("running", "Up 1 hour (unhealthy)"), "unhealthy true")
        same(look("running", "Up 5 seconds (health: starting)"), "starting false")
        // Docker has already told about it, and geckon has not yet.
        same(["running", "restarting", "exited", "created"].map { item($0, "")?.mood }, [.running, .running, .stopped, .stopped])
        same(["running", "paused"].map { item($0, "Up 3 hours (Paused)")?.mood }, [.asleep, .asleep])
    }

    private static func order() {
        let box = { (name: String, needs: [String]) in Box(id: name, name: name, short: name, image: "", mood: .stopped, needs: needs) }
        same(inOrder([box("web", ["api"]), box("api", ["db", "cache"]), box("cache", []), box("db", [])]).map(\.short), ["cache", "db", "api", "web"])
        same(inOrder([box("a", ["b"]), box("b", ["a"]), box("c", ["gone"])]).map(\.short), ["c", "a", "b"]) // a cycle, one missing
    }

    private static func words() {
        let names = [1, 2, 5, 11, 21, 22, 25, 111, 0].map { count($0, "container") }
        same(names, ["1 container", "2 containers", "5 containers", "11 containers", "21 containers", "22 containers", "25 containers", "111 containers", "0 containers"])
        same([0, 512 << 20, 999 << 20, 1331691520].map(size), ["0 MB", "512 MB", "999 MB", "1.2 GB"])
        same([5, 300, 7199, 7200, 172800].map(span), ["less than a minute", "5 min", "119 min", "2 h", "2 days"])
        same([nil, 0.012, 2.5].map(percent), ["–", "1.2%", "250%"])
        same([1, 4, 5, 21].map { Store.warning($0).components(separatedBy: ".")[0] }, [
            "1 container will stop", "4 containers will stop",
            "5 containers will stop", "21 containers will stop",
        ])
        same(clock("2026-12-25T21:58:41.030Z", in: TimeZone(secondsFromGMT: 7200)!), "23:58:41")
        same(clock("2026-12-25T21:58:41.030Z", in: TimeZone(secondsFromGMT: -34200)!), "12:28:41")
        same(clock("2026-12-25T23:58:41.030Z", in: TimeZone(secondsFromGMT: 7200)!), "01:58:41")
        same(clock("not a time"), "        ")
    }

    private static func config() {
        let old = "# my settings\nsleep_after = 900 # a quarter of an hour\nmemory=4096"
        same(Home.setting("sleep_after", to: "0", in: old), "# my settings\nsleep_after=0 # a quarter of an hour\nmemory=4096")
        same(Home.setting("cpus", to: "4", in: old), old + "\ncpus=4\n")
        same(Home.setting("cpus", to: "4", in: ""), "cpus=4\n")
        same([Home.value("sleep_after", in: old), Home.value("memory", in: old), Home.value("cpus", in: old)], ["900", "4096", nil])
        same(Home.value("a", in: "#a=1\na=b=c"), "b=c")
    }

    private static let off = #"{"version":"9","state":"off","autostart":false,"sleep_after":0,"memory":0,"cpu_ms":0,"at_ms":5,"prepared":null,"troubles":[],"projects":[]}"#

    private static func command() throws {
        // 300 KB in stderr do not fit into a pipe: they have to be read while we wait for the answer.
        try pretend("head -c 300000 /dev/zero | tr '\\0' x >&2; echo '\(off)'; exit 1") { same(try Geckon.status().state, .off) }
        let begin = Date()
        try pretend("exec sleep 30") { same(said { _ = try Geckon.status(within: 0.3) }.hasPrefix("geckon does not answer"), true) }
        same(Date().timeIntervalSince(begin) < 10, true)
        try pretend("echo usage; exit 2") { same(said { _ = try Geckon.status() }.contains("too old"), true) }
        try pretend("echo '{}'") { same(said { _ = try Geckon.status() }.contains("different versions"), true) }
        try pretend("echo 'geckon: the disk is busy' >&2; exit 1") { same(said { try Geckon.command(["start"]) }, "the disk is busy") }
        try pretend("exit 9") { same(said { try Geckon.command(["sleep", "shop"]) }, "geckon sleep shop failed with code 9") }
    }

    /// The silence of geckon is trouble only until it answers, but the user needs time to read about a failed action.
    private static func troubles() throws {
        try pretend("[ $1 = status ] || { echo 'geckon: the disk is busy' >&2; exit 1; }; [ -e $0.ok ] || { echo broken >&2; exit 1; }; echo '\(off)'; exit 1") {
            let store = Store(), ready = (ProcessInfo.processInfo.environment["GECKON_BIN"] ?? "") + ".ok"
            var failed = 0
            store.failed = { failed += 1 }
            store.refresh()
            wait { store.trouble != nil }
            same([store.trouble, store.sentence, "\(failed)"], ["broken", "not answering", "0"])
            FileManager.default.createFile(atPath: ready, contents: nil)
            defer { try? FileManager.default.removeItem(atPath: ready) }
            store.refresh()
            wait { store.trouble == nil }
            same([store.trouble, store.sentence], [nil, "off"])
            store.power(true)
            wait { failed > 0 }
            let asked = store.asked
            store.refresh()
            wait { store.asked > asked && store.doing.isEmpty }
            RunLoop.main.run(until: Date() + 0.3)
            same([store.trouble, "\(failed)"], ["the disk is busy", "1"])
            // The same if geckon was silent before this.
            try? FileManager.default.removeItem(atPath: ready)
            store.refresh()
            wait { store.trouble == "broken" }
            FileManager.default.createFile(atPath: ready, contents: nil)
            store.power(true)
            wait { failed > 1 }
            let before = store.asked
            store.refresh()
            wait { store.asked > before && store.doing.isEmpty }
            RunLoop.main.run(until: Date() + 0.3)
            same([store.trouble, "\(failed)"], ["the disk is busy", "2"])
        }
    }

    private static func frames() {
        let frame = { (stream: UInt8, text: String) in Data([stream, 0, 0, 0, 0, 0, UInt8(text.utf8.count >> 8), UInt8(text.utf8.count & 255)]) + Data(text.utf8) }
        let whole = frame(1, "T1 été\nT2 t") + frame(2, "T3 trouble\n") + frame(1, "wo\n") + frame(1, "T4 \u{1b}[31mred\u{1b}[0m\r\n")
        let want = ["T1 été", "T3 trouble", "T2 two", "T4 red"]
        // Docker cuts the answer anywhere, also in the middle of a letter or a frame header.
        for step in [1, 3, 7, whole.count] {
            var reader = LogReader(framed: true), got: [String] = []
            for from in stride(from: 0, to: whole.count, by: step) {
                got += reader.read(whole[from..<min(from + step, whole.count)], from: "a").map { "\($0.time) \($0.text)" }
            }
            same(got, want)
        }
        var plain = LogReader(framed: false)
        same(plain.read(Data("T1 a b\r\nT2".utf8), from: "a").map { String($0.text) }, ["a b"])
        same(plain.read(Data(" c\n".utf8), from: "a").map { "\($0.time) \($0.text)" }, ["T2 c"])
    }

    private static func journal() {
        for (level, lines) in [
            LogLine.Level.error: ["2026-12-26 00:12:31 UTC [1] FATAL:  role \"x\" does not exist", "2026/12/26 00:12:31 [error] 29#29: *1 open() failed", #"{"level":"error","msg":"x"}"#,
                                  "time=\"2026\" level=fatal msg=x", "ERROR in app: beda", "TypeError: x is not a function"],
            .warning: ["WARNING:  retrying", "[warn] slow", "1:M 26 Dec # WARNING overcommit_memory", "level=warning msg=x"],
            .plain: ["GET /error 200", "LOG:  database system is ready", "0 errors, 0 warnings", "Terror: a film", ""],
        ] {
            same(lines.filter { LogLine.Level(of: $0[...]) != level }, [])
        }
        let line = { (time: Int, source: String, text: String) in LogLine(time: Substring(String(format: "%05d", time)), source: source, text: text[...]) }
        var journal = Journal()
        journal.add([line(1, "a", "one"), line(3, "a", "École")])
        journal.add([line(2, "b", "two"), line(3, "b", "école")])
        same(journal.lines.map { String($0.text) }, ["one", "two", "École", "école"])
        same(journal.found("ÉCOLE", nil).count, 2)
        same(journal.found("", "b").map { String($0.text) }, ["two", "école"])
        journal.add((10..<10 + Journal.limit).map { line($0, "a", "") })
        same([journal.lines.count, Int(journal.lines[0].time)], [Journal.limit, 10])
        // Logs of thirty containers arrive one after another, and their lines interleave. The window must not freeze meanwhile.
        let logs = (0..<30).map { box in (0..<300).map { line($0 * 30 + box, "a", "") } }
        var mixed = Journal()
        let begin = Date()
        logs.forEach { mixed.add($0) }
        same(Date().timeIntervalSince(begin) < 0.1, true)
        same(mixed.lines.map { Int($0.time) }, Array(4000..<9000))
        same(Docker.moment("2026-12-26T00:12:31.023456789Z"), "1798243951.023456789")
        same(Docker.moment("Error"), nil)
    }

    /// A window with a fake Docker: shop runs, blog is stopped, empty is silent, mute has no log. The file answer speaks for geckon.
    private static func live(_ test: (Store, FakeDocker, () -> [String]) throws -> Void) throws {
        let docker = FakeDocker(Home.docker)
        for (id, project) in [("db", "shop"), ("web", "shop"), ("quiet", "empty")] { docker.add(id, project) }
        docker.add("api", "blog", running: false)
        docker.add("mute", "mute", log: false)
        docker.say("db", "first")
        docker.say("web", "second")
        try say(on)
        try pretend("cat '\(Home.folder)/answer'") {
            let store = Store()
            store.picked = "shop"
            try test(store, docker) { store.journal.journal.lines.map { String($0.text) } }
            store.window = .closed
        }
    }

    private static let on = off.replacingOccurrences(of: #""state":"off""#, with: #""state":"running""#)
    private static func say(_ answer: String) throws { try answer.write(toFile: Home.folder + "/answer", atomically: true, encoding: .utf8) }
    private static func pass(_ seconds: Double) { RunLoop.main.run(until: Date() + seconds) }

    private static func unseen() throws {
        try live { store, docker, shown in
            store.window = .visible
            wait { shown().count == 2 && docker.readers == 2 }
            same(shown(), ["first", "second"])

            // Another window has covered ours: the lines are still there, and Docker sends no more of them.
            let version = store.journal.version
            store.window = .covered
            wait { docker.readers == 0 }
            docker.say("web", "right after", same: true)
            docker.say("db", "first")
            pass(0.5)
            same(shown(), ["first", "second"])
            same([store.journal.version - version, docker.readers], [0, 0])

            // The window is visible again: everything we missed has come, and nothing came twice.
            store.window = .visible
            wait { shown().count > 3 && docker.readers == 2 }
            docker.say("db", "more")
            wait { shown().count > 4 }
            pass(0.3)
            same(shown(), ["first", "second", "right after", "first", "more"])

            // The window is covered again, and another project was chosen and started in it.
            store.window = .covered
            store.pick("blog")
            same(shown(), [])
            store.item.map { store.perform(.start, $0) }
            wait { store.item?.mood == .running }
            docker.say("api", "listening on 3000")
            wait { shown().count > 0 }
            same(shown(), ["listening on 3000"])
            store.window = .visible
            wait { docker.readers == 1 }
            docker.say("api", "ready")
            wait { shown().count > 1 }
            same(shown(), ["listening on 3000", "ready"])

            // A closed window needs no log.
            store.window = .closed
            wait { docker.readers == 0 }
            let asked = docker.asked.count
            store.refresh()
            pass(0.5)
            same([shown().count, docker.readers, docker.asked.count - asked], [0, 0, 0])
        }
    }

    /// Docker does not answer, cuts a log off, restarts a container or is off: the window asks again and goes on from there.
    private static func patchy() throws {
        try live { store, docker, shown in
            docker.ignore(2)
            store.window = .visible
            wait { docker.asked.count == 2 }
            pass(0.4)
            same([shown().isEmpty, store.journal.answered], [true, false])
            store.refresh()
            wait { shown().count == 2 && docker.readers == 2 }
            same(shown(), ["first", "second"])
            same(store.journal.answered, true)

            docker.hangUp("db")
            docker.say("db", "no connection")
            pass(0.1) // the thread that was reading learns about it
            store.refresh()
            wait { shown().count > 2 && docker.readers == 2 }
            docker.turn("web", on: false)
            pass(0.1)
            store.refresh()
            wait { store.item?.boxes.contains { $0.mood == .stopped } == true }
            docker.turn("web", on: true)
            docker.say("web", "again")
            store.refresh()
            wait { shown().count > 3 && docker.readers == 2 }
            same(shown(), ["first", "second", "no connection", "again"])

            // While geckon is off, the window has no projects. When it is on again, the same one is chosen and its lines are there.
            store.pick("empty")
            store.pick("shop")
            wait { shown().count == 4 && docker.readers == 2 }
            try say(off)
            store.refresh()
            wait { store.items.isEmpty }
            docker.say("db", "after turning on")
            try say(on)
            store.refresh()
            wait { shown().count > 4 }
            same(store.picked, "shop")
            same(shown(), ["first", "second", "no connection", "again", "after turning on"])

            // A stopped container started, wrote its lines and finished while the window did not look.
            store.pick("blog")
            wait { store.journal.answered }
            pass(0.3)
            docker.turn("api", on: true)
            docker.say("api", "a one-off job")
            docker.turn("api", on: false)
            wait { shown().count > 0 }
            same(shown(), ["a one-off job"])

            // The container has no log: we have learned it and do not ask again.
            store.pick("mute")
            wait { store.journal.answered }
            let asked = docker.asked.count
            store.refresh()
            pass(0.5)
            same([store.journal.answered ? 1 : 0, docker.asked.count - asked], [1, 0])

            // Empty only when Docker has confirmed it.
            docker.think(1)
            store.pick("empty")
            pass(0.3)
            same(store.journal.answered, false)
            wait { store.journal.answered }
            same([store.journal.answered, shown().isEmpty], [true, true])
        }
    }

    /// The text changes only where the log has changed, and its end stays in view until somebody scrolls back.
    private static func scrolling() throws {
        let lines = (0..<9000).map { number -> LogLine in
            let time = String(format: "2026-12-26T00:%02d:%02d.%03dZ", number / 600 % 60, number / 10 % 60, number % 10)
            let text = "line \(number) " + String(repeating: "word ", count: number % 40)
            return LogLine(time: time[...], source: number % 3 == 0 ? "db" : "web", text: text[...])
        }
        let store = LogStore(), view = NSHostingView(rootView: Scrolling(store: store))
        view.frame = NSRect(x: 0, y: 0, width: 600, height: 300)
        func scroll(_ view: NSView) -> LogScroll? { view as? LogScroll ?? view.subviews.lazy.compactMap { scroll($0) }.first }
        func shown() -> LogScroll? {
            RunLoop.main.run(until: Date() + 0.02)
            view.layoutSubtreeIfNeeded()
            return scroll(view)
        }
        /// What should be in the text. It keeps the beginning longer than the log does.
        func check(_ range: Range<Int>, line: Int = #line) {
            let text = shown()?.text.string.components(separatedBy: "\n") ?? []
            let got = text.map { String($0.dropFirst(15)) }, want = lines[range].map { String($0.text) } // 15: the time and a name
            same(Array(got.suffix(range.count)), want, line: line)
            same(got.count <= range.count + 1000, true, line: line)
        }
        store.show(Array(lines[0..<300]))
        check(0..<300)
        same(shown()?.atEnd, true)
        store.show(Array(lines[0..<900]))
        check(0..<900)
        same(shown()?.atEnd, true)
        view.frame.size = NSSize(width: 420, height: 200)
        same(shown()?.atEnd, true)
        // Scrolled back: the line being read stays in place, both when new ones come and when the beginning is removed.
        store.show(Array(lines[0..<5000]))
        guard let place = shown(), let manager = place.text.layoutManager, let container = place.text.textContainer else { return same("there is no log", "") }
        func top() -> CGFloat {
            let at = (place.text.string as NSString).range(of: "line 3000 ")
            return manager.boundingRect(forGlyphRange: manager.glyphRange(forCharacterRange: at, actualCharacterRange: nil), in: container).minY - place.contentView.bounds.minY
        }
        place.contentView.scroll(to: NSPoint(x: 0, y: top() + place.contentView.bounds.minY))
        let was = top()
        same(place.atEnd, false)
        for range in [500..<5500, 1700..<6700] {
            store.show(Array(lines[range]))
            check(range)
            same([place.atEnd, abs(top() - was) < 1], [false, true])
        }
        // A line was late and got into the middle, another log, an empty log.
        store.show(Array(lines[1700..<6000] + lines[6010..<6700]))
        _ = shown()
        store.show(Array(lines[1700..<6700]))
        check(1700..<6700)
        store.show(Array(lines[8000..<8100]))
        check(8000..<8100)
        store.show([])
        same(shown()?.text.string, "")
        store.show(Array(lines[8990..<9000]))
        check(8990..<9000)
    }

    private struct Scrolling: View {
        @ObservedObject var store: LogStore
        var body: some View { LogText(lines: store.journal.lines, words: "", sources: ["db", "web"], mark: "\(store.version)") }
    }

    private static func menu() {
        let menu = NSMenu(), store = sample()
        menu.autoenablesItems = false
        Tray.fill(menu, store) { _ in }
        let text = Dump.text(menu)
        let begin = """
        geckon: running, 2 asleep (1.2 GB in use, 1.7 GB went back to the Mac) *
        -
        analytics (asleep for 3 h)
            analytics.localhost
            metabase.analytics.localhost
            -
            Wake up
            Stop
            -
            Containers and log

        """
        same(String(text.prefix(begin.count)), begin)
        same(text.split(separator: "\n").suffix(4).joined(separator: "|"), "Open the window|Turn geckon off|-|Quit the app (geckon keeps running)")
        store.status?.state = .off
        store.items = []
        Tray.fill(menu, store) { _ in }
        same(Dump.text(menu), "geckon: off *\n-\nOpen the window\nTurn geckon on\n-\nQuit the app\n")
    }

    /// The red button closes the window and not the app: it stays in the Dock, and from there or from the menu the window comes back.
    private static func life() throws {
        var places: Set<Int> = []
        let note: @convention(block) (AnyObject, Int) -> Bool = { _, place in places.insert(place).inserted }
        let method = class_getInstanceMethod(NSApplication.self, #selector(NSApplication.setActivationPolicy))!
        let was = method_setImplementation(method, imp_implementationWithBlock(note))
        defer { method_setImplementation(method, was) }
        try pretend("echo '\(off)'") {
            let delegate = Delegate(), windows = { NSApp.windows.filter { $0.delegate === delegate } }
            let click = { _ = delegate.applicationShouldHandleReopen(NSApp, hasVisibleWindows: false) }
            for open in [click, { press(mainMenu(click).items.last?.submenu?.items.first) }] {
                open()
                guard windows().count == 1, let window = windows().first else { return same(windows().count, 1) }
                window.close()
                wait { window.contentView == nil }
                same([windows().count, window.contentView == nil ? 0 : 1], [0, 0])
            }
            same(places, [NSApplication.ActivationPolicy.regular.rawValue])
        }
    }

    private static func press(_ item: NSMenuItem?) {
        guard let item, let action = item.action else { return same("there is no item", "") }
        NSApp.sendAction(action, to: item.target, from: item)
    }

    /// macOS draws this panel.
    private static func about() {
        press(mainMenu {}.items.first?.submenu?.items.first)
        func texts(_ view: NSView) -> [String] { ((view as? NSTextField).map { [$0.stringValue] } ?? []) + view.subviews.flatMap(texts) }
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "?"
        same(NSApp.windows.compactMap(\.contentView).flatMap(texts).filter { $0.contains(version) }, ["Version \(version)"])
    }

    /// An icon that macOS does not recognize lies on a gray tile, see Shot.icon. Ours is black up to the edge.
    private static func icon() {
        let place = NSRect(x: 0, y: 0, width: 100, height: 100)
        guard let picture = Shot.bitmap(place.size, scale: 1) else { return same("no picture", "") }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: picture)
        NSWorkspace.shared.icon(forFile: Bundle.main.bundlePath).draw(in: place)
        NSGraphicsContext.restoreGraphicsState()
        let edge = picture.colorAt(x: 12, y: 50)
        same(edge.map { $0.brightnessComponent < 0.3 }, true)
    }

    private struct Spot {
        var role: String
        var name: String
        var said: [String]
        var place: NSRect
        /// The scroll area that it lies in.
        var inside: NSRect?
        var press: () -> Void
    }

    /// Walks through the window the way VoiceOver does.
    private static func spots(_ window: NSWindow) -> [Spot] {
        // Without this SwiftUI does not describe the window: no program is asking about it.
        NSApp.perform(NSSelectorFromString("accessibilitySetValue:forAttribute:"), with: true, with: "AXEnhancedUserInterface")
        window.layoutIfNeeded()
        RunLoop.main.run(until: Date() + 0.3)
        var found: [Spot] = []
        func walk(_ element: Any, _ inside: NSRect?) {
            guard let element = element as? NSObject else { return }
            let ask = { (what: String) -> Any? in element.responds(to: Selector((what))) ? element.perform(Selector((what)))?.takeUnretainedValue() : nil }
            let role = ask("accessibilityRole") as? String ?? "", said = ["Label", "Title", "Value", "Help"].map { ask("accessibility" + $0) as? String ?? "" }
            let place = (element.value(forKey: "accessibilityFrame") as? NSValue)?.rectValue ?? .zero
            let children = ask("accessibilityChildren") as? [Any] ?? []
            if children.isEmpty || !said[0].isEmpty {
                let press = { _ = element.perform(NSSelectorFromString("accessibilityPerformPress")) }
                found.append(Spot(role: role, name: said[0].isEmpty ? said[1] : said[0], said: said, place: place, inside: inside, press: press))
            }
            children.forEach { walk($0, role == "AXScrollArea" ? place : inside) }
        }
        window.contentView.map { walk($0, nil) }
        return found
    }

    /// Everything that can be pressed has a name, and no word came from a macOS in Russian (see prepare).
    private static func window() {
        NSApp.setActivationPolicy(.prohibited)
        let found = spots(makeWindow(sample()))
        let controls = found.filter { ["AXButton", "AXLink", "AXPopUpButton", "AXCheckBox", "AXTextField"].contains($0.role) }
        same(controls.filter(\.name.isEmpty).map(\.role), [])
        same(controls.count > 20, true)
        same(controls.contains { $0.name.contains("shop, sleeps in 9 min, 445 MB") }, true)
        same(found.flatMap(\.said).filter { $0.unicodeScalars.contains { (0x400...0x4FF).contains($0.value) } }, [])
        // The window says that a log is empty only after Docker has answered.
        let empty = { (store: Store) in spots(makeWindow(store)).flatMap(\.said).contains("Nothing here yet") }
        let store = sample()
        let before = empty(store)
        store.journal.show([])
        same([before, empty(store)], [false, true])
    }

    /// From the disk image to the docker command, each time with the one button that is needed now.
    private static func steps() throws {
        NSApp.setActivationPolicy(.prohibited)
        let script = """
        [ $1 = status ] || echo "$@" >>$0.did
        state=off fresh=true used=false
        ! grep -qs start $0.did || state=running fresh=false
        ! grep -qs 'use --path' $0.did || used=true
        echo '\(off)' | sed 's/"off",/"'$state'","fresh":'$fresh',"used":'$used',/'
        """
        try withExtendedLifetime(FakeDocker(Home.docker)) { try pretend(script) {
            let did = (ProcessInfo.processInfo.environment["GECKON_BIN"] ?? "") + ".did"
            defer { try? FileManager.default.removeItem(atPath: did) }
            let seen = { (store: Store) -> (words: [String], buttons: [Spot]) in
                let found = spots(makeWindow(store))
                return (found.flatMap(\.said), found.filter { $0.role == "AXButton" && !$0.name.hasPrefix("Copy") })
            }
            let lost = Store(misplaced: true)
            lost.begin()
            lost.power(true)
            same([seen(lost).words.contains("Move the app to Applications"), seen(lost).buttons.isEmpty, lost.asked == 0, lost.doing.isEmpty], [true, true, true, true])
            same([lost, Store()].map { Delegate($0).applicationShouldTerminateAfterLastWindowClosed(NSApp) }, [true, false])

            let store = Store()
            store.begin()
            wait { store.status != nil }
            for (title, button) in [("Ready to start", "Start"), ("One step left", "Set up docker")] {
                let now = seen(store)
                same([now.words.contains(title) ? title : "\(now.words)"] + now.buttons.map(\.name), [title, button])
                let before = store.status
                now.buttons.first?.press()
                wait { store.status != before && store.doing.isEmpty }
            }
            let last = seen(store)
            same([last.words.contains("No containers yet"), last.words.contains("docker run -d --name hello nginx"), last.buttons.isEmpty], [true, true, true])
            same(try String(contentsOfFile: did, encoding: .utf8), "start\nuse --path\n")
            let off = Store() // this one does not ask the program, so its state stays
            off.status = store.status
            off.status?.state = .off
            let end = seen(off)
            same([end.words.contains("Turned off") ? "Turned off" : "\(end.words)"] + end.buttons.map(\.name), ["Turned off", "Turn on"])
        } }
    }

    private static func outdated() throws {
        let store = Store(), ours = Store.version
        let seen = { (state: Status.State, version: String) in
            var status = Status()
            (status.state, status.version, status.projects) = (state, version, [])
            store.status = status
            return spots(makeWindow(store)).flatMap(\.said).filter { $0.contains("still running") }
        }
        NSApp.setActivationPolicy(.prohibited)
        same(seen(.running, "0.0.9"), ["Version 0.0.9 is still running. Turn it off and on again to switch to \(ours)"])
        same(seen(.running, ours) + seen(.running, "99.0.0") + seen(.off, "0.0.9"), [])
        same([("0.10.0", "0.9.9"), ("0.9.9", "0.10.0")].map(Store.newer), [true, false])
    }

    /// Nothing sticks out of the window or covers its neighbor. SwiftUI itself cuts long text with an ellipsis if it gets no extra room.
    private static func tight() {
        NSApp.setActivationPolicy(.prohibited)
        let long = "warehouse-management-system-for-the-shop"
        for (boxes, size) in [(30, NSSize(width: 820, height: 520)), (3, NSSize(width: 820, height: 520)), (30, NSSize(width: 960, height: 660))] {
            for mood in [Mood.running, .asleep, .stopped] {
                let store = sample()
                var item = Item(name: long, compose: true, mood: mood, asleepFor: 10800, sleepsIn: nil, staysAwake: "container \(long)-gateway-1 watches Docker",
                                sites: (1...boxes).map { "http://\(long)-service-\($0).\(long).localhost" }, boxes: [])
                item.boxes = (1...boxes).map { at in
                    let ports = (0..<at % 5).map { Status.Port(port: 20000 + 10 * at + $0, inner: 8080, type: "tcp", url: "http://localhost") }
                    return Box(id: "x\(at)", name: "\(long)-\(at)", short: at == 1 ? long : "service-\(at)", image: "registry.example.com/\(long)/service:2026.12.26", mood: mood,
                               note: at % 2 == 0 ? "restarting" : nil, bad: at % 2 == 0, memory: 1023 << 20, onDisk: 999 << 20, cpu: 13.999, ports: ports)
                }
                store.items.append(item)
                store.picked = long
                store.journal.show([])
                store.trouble = "Port 5432 is taken by another program"
                let window = makeWindow(store)
                window.setFrame(NSRect(origin: .zero, size: size), display: false)
                let found = spots(window).filter { !$0.name.isEmpty || !$0.said[2].isEmpty }, edge = window.frame.insetBy(dx: -1, dy: -1)
                let what = "\(boxes) \(mood) \(Int(size.width)) "
                same(window.frame.size, size)
                same(found.count > 15, true)
                same(found.filter { spot in
                    guard let inside = spot.inside else { return !edge.contains(spot.place) }
                    return spot.place.minX < inside.minX - 1 || spot.place.maxX > inside.maxX + 1 || !edge.contains(inside)
                }.map { what + $0.name + " \($0.place)" }, [])
                let leaves = found.filter { spot in !["AXGroup", "AXScrollArea", "AXTextArea"].contains(spot.role) }
                var over: [String] = []
                for (at, one) in leaves.enumerated() {
                    for two in leaves[(at + 1)...] where one.inside == two.inside {
                        let shared = one.place.intersection(two.place)
                        if shared.width > 1, shared.height > 1 { over.append(what + "\(one.name) \(one.place) | \(two.name) \(two.place)") }
                    }
                }
                same(over, [])
            }
        }
    }
}
