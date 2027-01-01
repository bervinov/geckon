// The icon in the menu bar with a short list, and ordinary menus that are seen while the window is open.

import AppKit
import Combine

/// A menu item that remembers what to do.
@MainActor
private final class Action: NSObject {
    let run: () -> Void
    init(_ run: @escaping () -> Void) { self.run = run }
    @objc func fire() { run() }
}

@MainActor
private func entry(_ title: String, symbol: String? = nil, _ run: (() -> Void)? = nil) -> NSMenuItem {
    let item = NSMenuItem(title: title, action: run.map { _ in #selector(Action.fire) }, keyEquivalent: "")
    if let run {
        let action = Action(run)
        (item.target, item.representedObject) = (action, action) // target does not keep a reference
    }
    item.image = symbol.flatMap { NSImage(systemSymbolName: $0, accessibilityDescription: nil) }
    return item
}

@MainActor
final class Tray: NSObject, NSMenuDelegate {
    private let store: Store
    /// Open the window, at this project if one is given.
    private let show: (String?) -> Void
    private let place = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private var changes: AnyCancellable?

    init(_ store: Store, show: @escaping (String?) -> Void) {
        (self.store, self.show) = (store, show)
        super.init()
        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false
        place.menu = menu
        place.button?.imagePosition = .imageLeading
        // A change is announced before it happens, so we look one step later. An open menu is updated on the spot.
        changes = store.objectWillChange.receive(on: DispatchQueue.main).sink { [weak self] in self?.draw() }
        draw()
    }

    private func draw() {
        place.button?.image = menuIcon(on: store.on, asleep: store.asleep > 0)
        place.button?.title = store.asleep > 0 ? String(store.asleep) : ""
        place.button?.toolTip = "geckon: " + store.sentence
        place.button?.setAccessibilityLabel("geckon: " + store.sentence)
        if let menu = place.menu, open { Self.fill(menu, store, show) }
    }

    private var open = false

    func menuWillOpen(_ menu: NSMenu) {
        open = true
        Self.fill(menu, store, show)
        store.refresh() // without a window the numbers in the menu are stale
    }

    func menuDidClose(_ menu: NSMenu) { open = false }

    /// The short list takes no more projects than this: the window is there for the rest.
    private static let limit = 9

    static func fill(_ menu: NSMenu, _ store: Store, _ show: @escaping (String?) -> Void) {
        menu.removeAllItems()
        let state = entry("geckon: " + store.sentence)
        state.isEnabled = false
        if store.on { state.subtitle = "\(size(store.memory)) in use, \(size(store.back)) went back to the Mac" }
        menu.addItem(state)
        let items = store.items.filter { $0.mood != .stopped } + store.items.filter { $0.mood == .stopped }
        if !items.isEmpty { menu.addItem(.separator()) }
        for item in items.prefix(limit) { menu.addItem(line(item, store, show)) }
        if items.count > limit { menu.addItem(entry("\(items.count - limit) more…") { show(nil) }) }
        menu.addItem(.separator())
        menu.addItem(entry("Open the window", symbol: "macwindow") { show(nil) })
        let power = entry(store.on ? "Turn geckon off" : "Turn geckon on", symbol: "power") { store.power(!store.on) }
        power.isEnabled = store.doing[""] == nil && store.status != nil
        menu.addItem(power)
        menu.addItem(.separator())
        let quit = entry("Quit the app") { NSApp.terminate(nil) }
        if store.on { quit.subtitle = "geckon keeps running" }
        menu.addItem(quit)
    }

    private static func line(_ item: Item, _ store: Store, _ show: @escaping (String?) -> Void) -> NSMenuItem {
        let line = entry(item.name), menu = NSMenu(), busy = store.doing[item.id] != nil
        line.badge = NSMenuItemBadge(string: item.sentence)
        line.image = signIcon(item.mood)
        line.setAccessibilityLabel("\(item.name), \(item.sentence)")
        menu.autoenablesItems = false
        for site in item.sites.prefix(5) {
            guard let url = URL(string: site) else { continue }
            menu.addItem(entry(url.host() ?? site, symbol: "globe") { NSWorkspace.shared.open(url) })
        }
        if !item.sites.isEmpty { menu.addItem(.separator()) }
        for deed in item.deeds {
            let action = entry(deed.name, symbol: deed.symbol) { store.perform(deed, item) }
            action.isEnabled = !busy
            menu.addItem(action)
        }
        menu.addItem(.separator())
        menu.addItem(entry("Containers and log", symbol: "text.alignleft") { show(item.id) })
        line.submenu = menu
        return line
    }

}

/// The menu of the program. Without it Cmd+C, Cmd+W and Cmd+Q would not work.
@MainActor
func mainMenu(_ show: @escaping () -> Void) -> NSMenu {
    let whole = NSMenu()
    let add = { (title: String, lines: [(String, Selector, String)?]) -> NSMenu in
        let menu = NSMenu(title: title), place = NSMenuItem()
        for line in lines {
            guard let (name, action, key) = line else { menu.addItem(.separator()); continue }
            menu.addItem(withTitle: name, action: action, keyEquivalent: key)
        }
        place.submenu = menu
        whole.addItem(place)
        return menu
    }
    let own = add("geckon", [
        nil,
        ("Hide geckon", #selector(NSApplication.hide), "h"),
        ("Hide Others", #selector(NSApplication.hideOtherApplications), "h"),
        ("Show All", #selector(NSApplication.unhideAllApplications), ""), nil,
        ("Quit the app", #selector(NSApplication.terminate), "q"),
    ])
    // Our build number is the same as the version, and macOS would write it once more in brackets.
    own.insertItem(entry("About geckon") { NSApp.orderFrontStandardAboutPanel(options: [.version: ""]) }, at: 0)
    own.items[3].keyEquivalentModifierMask = [.command, .option]
    _ = add("Edit", [
        ("Undo", Selector(("undo:")), "z"), ("Redo", Selector(("redo:")), "Z"), nil,
        ("Cut", #selector(NSText.cut), "x"), ("Copy", #selector(NSText.copy), "c"),
        ("Paste", #selector(NSText.paste), "v"), ("Select All", #selector(NSText.selectAll), "a"),
    ])
    let windows = add("Window", [
        ("Minimize", #selector(NSWindow.performMiniaturize), "m"),
        ("Zoom", #selector(NSWindow.performZoom), ""),
        ("Close", #selector(NSWindow.performClose), "w"),
    ])
    // After Close the menu is still here, so it needs a way back.
    windows.insertItem(entry("Open the window", show), at: 0)
    windows.items[0].keyEquivalent = "0"
    NSApp.windowsMenu = windows
    return whole
}
