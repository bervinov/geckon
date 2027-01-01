// The window as text: what the app would show if it were open. The live check
// (app_group in tests/check/app.sh) compares it with docker ps and geckon status.

import AppKit

@MainActor
enum Dump {
    /// Runs this many seconds with the window open, prints what is in it, then four more with it closed: to count needless
    /// requests. A project and an action can follow: --dump 5 shop sleep. Or cover it for a while: --dump 5 shop cover.
    /// --dump 5 geckon use presses the button that sets up the docker command.
    static func run(_ words: [String]) {
        let seconds = words.first.flatMap { Double($0) } ?? 5, store = Store()
        let wait = { RunLoop.main.run(until: Date() + $0) }
        store.begin()
        store.window = .visible
        if words.count > 1 {
            wait(1.5)
            store.pick(words[1])
            let deed = words.count > 2 ? Deed(rawValue: words[2]) : nil
            if let deed, words[1] == "geckon" { store.power(deed == .start, sure: true) } else if let deed, let item = store.item { store.perform(deed, item) }
            if words.last == "use" { store.connect() }
            if words.last == "cover" {
                wait(1.5)
                store.window = .covered
                wait(2)
                print("covered\t\(store.journal.journal.lines.count)")
                store.window = .visible
            }
        }
        wait(seconds)
        print(text(store), terminator: "")
        let open = store.asked
        store.window = .closed
        wait(0.5) // the last answer may still be on its way
        let closed = store.asked
        wait(4)
        print("asked\t\(open)\t\(store.asked - closed)")
    }

    static func text(_ store: Store) -> String {
        var lines = [["geckon", store.sentence, size(store.memory), size(store.back)]]
        for item in store.items {
            lines.append(["project", item.name, item.sentence, size(item.mood == .asleep ? item.onDisk : item.memory), item.sites.joined(separator: " ")])
            for box in item.boxes {
                lines.append(["container", box.name, "\(box.mood)", box.note ?? "", percent(box.cpu), size(box.memory), box.ports.map { "\($0.port):\($0.inner)/\($0.type)" }.joined(separator: " ")])
            }
        }
        lines.append(["lines", "\(store.journal.journal.lines.count)"])
        if let trouble = store.trouble { lines.append(["trouble", trouble]) }
        lines += (store.status?.troubles ?? []).map { ["trouble", $0] }
        if let news = store.news { lines.append(["news", news]) }
        for box in store.item?.boxes ?? [] {
            lines += store.journal.journal.found("", box.short).suffix(3).map { ["log", $0.source, String($0.text)] }
        }
        return lines.map { $0.joined(separator: "\t") + "\n" }.joined()
    }

    /// The menu of the icon, items of a submenu are indented.
    static func text(_ menu: NSMenu, _ indent: String = "") -> String {
        menu.items.map { item in
            if item.isSeparatorItem { return indent + "-\n" }
            let note = [item.badge?.stringValue, item.subtitle].compactMap { $0 }.map { " (\($0))" }.joined()
            return indent + item.title + note + (item.isEnabled ? "" : " *") + "\n" + (item.submenu.map { text($0, indent + "    ") } ?? "")
        }.joined()
    }
}
