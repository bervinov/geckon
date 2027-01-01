// The life of the app: its icon is in the menu bar all the time, and in the Dock from the first window on.

import SwiftUI

@MainActor
func makeWindow(_ store: Store, _ kind: NSWindow.Type = NSWindow.self, toggles: some ToggleStyle = .switch) -> NSWindow {
    let window = kind.init(contentRect: NSRect(x: 0, y: 0, width: 960, height: 660), styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                           backing: .buffered, defer: false)
    window.title = "geckon"
    window.titleVisibility = .hidden
    window.titlebarAppearsTransparent = true
    window.isMovableByWindowBackground = true
    window.isReleasedWhenClosed = false
    window.minSize = NSSize(width: 820, height: 520)
    let view = NSHostingView(rootView: WindowView(store: store).toggleStyle(toggles))
    view.sizingOptions = [] // the size of the window is up to the user, not to its current content
    window.contentView = view
    return window
}

@MainActor
final class Delegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let store: Store
    private var tray: Tray?
    private var window: NSWindow?

    init(_ store: Store? = nil) { self.store = store ?? Store() }

    func applicationDidFinishLaunching(_ note: Notification) {
        NSApp.mainMenu = mainMenu { [weak self] in self?.show(nil) }
        tray = Tray(store) { [weak self] in self?.show($0) }
        store.failed = { [weak self] in if self?.store.window != .visible { self?.show(nil) } }
        store.begin()
        // macOS itself has started the app, at login (System Settings, Login Items): the icon is enough.
        let why = NSAppleEventManager.shared().currentAppleEvent?.paramDescriptor(forKeyword: AEKeyword(keyAEPropData))?.enumCodeValue
        if why != keyAELaunchedAsLogInItem { show(nil) }
    }

    /// The app was opened once more, or its icon in the Dock was clicked.
    func applicationShouldHandleReopen(_ app: NSApplication, hasVisibleWindows: Bool) -> Bool {
        show(nil)
        return false
    }

    /// The app that the user has to move first: while it runs, the disk image cannot be ejected.
    func applicationShouldTerminateAfterLastWindowClosed(_ app: NSApplication) -> Bool { store.misplaced }

    private func show(_ id: String?) {
        if let id { store.pick(id) }
        let window = window ?? makeWindow(store)
        if self.window == nil {
            window.delegate = self
            if !window.setFrameUsingName("geckon") { window.center() }
            window.setFrameAutosaveName("geckon")
            self.window = window
        }
        NSApp.setActivationPolicy(.regular) // from now on the app has a place in the Dock and a menu of its own
        NSApp.unhideWithoutActivation()
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
        window.orderFrontRegardless() // and above other apps' windows, even if macOS does not give us the keyboard
        store.window = .visible
        // Right after a change of the policy macOS does not let the app come to the front yet.
        DispatchQueue.main.async { NSApp.activate() }
    }

    /// The window is minimized, covered by another one or left on another desktop: there is no need to ask geckon.
    func windowDidChangeOcclusionState(_ note: Notification) {
        if let window { store.window = window.occlusionState.contains(.visible) ? .visible : .covered }
    }

    /// The app stays in the Dock, and a click there opens the window again. Meanwhile it only listens to Docker.
    func windowWillClose(_ note: Notification) {
        store.window = .closed
        window?.delegate = nil
        window?.animationBehavior = .none // otherwise it fades away slowly, already empty
        let closed = window
        window = nil
        DispatchQueue.main.async { closed?.contentView = nil } // the memory of the window's picture is freed together with it
    }
}
