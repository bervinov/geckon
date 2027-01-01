// geckon.app: an icon in the menu bar and a window. geckon itself does all the work, the app only asks (see Store.swift).
//
// Options for the build and the checks, they show no windows on the screen:
//   --selftest        checks of the logic
//   --shot FOLDER     pictures of the window for the README
//   --icon FOLDER DRAWING FACE    the app icon from icon.svg and face.svg, iconutil makes .icns from this folder
//   --dump SECONDS [PROJECT [start|stop|sleep|wake|cover|use]]    live with an open window and print what would be in it.
//                     The project geckon is geckon itself: start turns it on, stop turns it off, use sets up the docker command.
//                     cover hides the window for a while

// Tests and screenshots are in the program itself: without Xcode there is no XCTest, and this checks what users get.

import AppKit

@MainActor
func begin() throws {
    let words = Array(CommandLine.arguments.dropFirst()), folder = words.dropFirst().first ?? ""
    unsetenv("MallocSpaceEfficient") // it is for the app alone (see Info.plist): geckon, if started from here, needs the usual fast memory
    if words.first == "--selftest" { Selftest.prepare() }
    let app = NSApplication.shared
    if words.first?.hasPrefix("--") == true { app.setActivationPolicy(.prohibited) }
    switch words.first {
    case "--selftest":
        exit(Selftest.run() ? 0 : 1)
    case "--shot":
        try Shot.take(folder)
    case "--icon":
        guard words.count == 4 else { throw Failure(text: "--icon FOLDER DRAWING FACE") }
        try Shot.icon(folder, words[2], words[3])
    case "--dump":
        Dump.run(Array(words.dropFirst()))
    default:
        let delegate = Delegate()
        app.delegate = delegate
        withExtendedLifetime(delegate) { app.run() } // the app itself does not hold it
    }
}

try MainActor.assumeIsolated(begin)
