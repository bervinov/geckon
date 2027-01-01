// Pictures of the window for the README, and the app icon. The window is drawn into a picture, not on the screen: --shot FOLDER, --icon FOLDER DRAWING FACE.

import SwiftUI

/// A switch as macOS draws it in an active window. In a picture the window is not on screen, a real one would be gray.
private struct StillSwitch: ToggleStyle {
    func makeBody(configuration: Configuration) -> some View {
        Capsule().fill(configuration.isOn ? Look.lamp : Look.line).frame(width: 36, height: 16)
            .overlay(alignment: configuration.isOn ? .trailing : .leading) {
                Capsule().fill(.white).shadow(color: .black.opacity(0.18), radius: 1, y: 0.5).frame(width: 21).padding(1.5)
            }
    }
}

@MainActor
enum Shot {
    /// A lifelike example: geckon's answer and Docker's list the way they really look.
    static let status = #"""
    {"version": "0.3.0", "state": "running", "autostart": true, "sleep_after": 900, "memory": 1331691520, "cpu_ms": 61000, "at_ms": 100000, "troubles": [], "projects": [
      {"name": "analytics", "compose": true, "asleep_for": 10800, "sleeps_in": null, "stays_awake": null, "containers": [
        {"id": "c1", "name": "analytics-metabase-1", "memory": 9437184, "on_disk": 1153433600, "cpu_ms": 90000, "ports": [{"port": 3030, "inner": 3000, "type": "tcp", "url": "http://localhost:3030"}], "sites": ["http://metabase.analytics.localhost", "http://analytics.localhost"]},
        {"id": "c2", "name": "analytics-postgres-1", "memory": 8388608, "on_disk": 146800640, "cpu_ms": 8000, "ports": [], "sites": []}]},
      {"name": "blog", "compose": true, "asleep_for": 2520, "sleeps_in": null, "stays_awake": null, "containers": [
        {"id": "b1", "name": "blog-ghost-1", "memory": 8388608, "on_disk": 188743680, "cpu_ms": 15000, "ports": [{"port": 2368, "inner": 2368, "type": "tcp", "url": "http://localhost:2368"}], "sites": ["http://ghost.blog.localhost", "http://blog.localhost"]},
        {"id": "b2", "name": "blog-mysql-1", "memory": 8388608, "on_disk": 429916160, "cpu_ms": 9000, "ports": [], "sites": []}]},
      {"name": "shop", "compose": true, "asleep_for": null, "sleeps_in": 560, "stays_awake": null, "containers": [
        {"id": "a1", "name": "shop-web-1", "memory": 222298112, "on_disk": 0, "cpu_ms": 41024, "ports": [{"port": 3000, "inner": 3000, "type": "tcp", "url": "http://localhost:3000"}], "sites": ["http://web.shop.localhost", "http://shop.localhost"]},
        {"id": "a2", "name": "shop-api-1", "memory": 134217728, "on_disk": 0, "cpu_ms": 12018, "ports": [{"port": 8000, "inner": 8000, "type": "tcp", "url": "http://localhost:8000"}], "sites": ["http://api.shop.localhost"]},
        {"id": "a3", "name": "shop-db-1", "memory": 97517568, "on_disk": 0, "cpu_ms": 7008, "ports": [{"port": 5432, "inner": 5432, "type": "tcp"}], "sites": []},
        {"id": "a4", "name": "shop-cache-1", "memory": 12582912, "on_disk": 0, "cpu_ms": 3004, "ports": [], "sites": []}]},
      {"name": "mailpit", "compose": false, "asleep_for": null, "sleeps_in": 840, "stays_awake": null, "containers": [
        {"id": "e1", "name": "mailpit", "memory": 19922944, "on_disk": 0, "cpu_ms": 501, "ports": [{"port": 8025, "inner": 8025, "type": "tcp", "url": "http://localhost:8025"}], "sites": ["http://mailpit.localhost"]}]}]}
    """#
    static let list: [(id: String, name: String, project: String?, service: String?, image: String, state: String, status: String)] = [
        ("a1", "shop-web-1", "shop", "web", "node:22-alpine", "running", "Up 2 hours"),
        ("a2", "shop-api-1", "shop", "api", "python:3.13-slim", "running", "Up 2 hours (healthy)"),
        ("a3", "shop-db-1", "shop", "db", "postgres:17-alpine", "running", "Up 2 hours (healthy)"),
        ("a4", "shop-cache-1", "shop", "cache", "redis:7-alpine", "running", "Up 2 hours"),
        ("b1", "blog-ghost-1", "blog", "ghost", "ghost:5-alpine", "paused", "Up 3 hours (Paused)"),
        ("b2", "blog-mysql-1", "blog", "mysql", "mysql:8", "paused", "Up 3 hours (Paused)"),
        ("c1", "analytics-metabase-1", "analytics", "metabase", "metabase/metabase", "paused", "Up 5 hours (Paused)"),
        ("c2", "analytics-postgres-1", "analytics", "postgres", "postgres:16", "paused", "Up 5 hours (Paused)"),
        ("d1", "wiki-app-1", "wiki", "app", "outline:latest", "exited", "Exited (0) 2 days ago"),
        ("d2", "wiki-db-1", "wiki", "db", "postgres:16", "exited", "Exited (0) 2 days ago"),
        ("e1", "mailpit", nil, nil, "axllent/mailpit", "running", "Up 2 hours"),
    ]
    static let shop = """
    21:58:41.030 web  GET /products 200 in 48ms
    21:58:41.077 api INFO:     172.18.0.5:51122 - "GET /products?page=1 HTTP/1.1" 200 OK
    21:58:46.402 web  GET /products/oak-table 200 in 31ms
    21:58:46.431 api INFO:     172.18.0.5:51124 - "GET /products/oak-table HTTP/1.1" 200 OK
    21:58:52.019 web  POST /cart 200 in 27ms
    21:58:52.040 api INFO:     172.18.0.5:51130 - "POST /cart HTTP/1.1" 201 Created
    21:59:02.114 cache 1:M * 100 changes in 300 seconds. Saving...
    21:59:02.131 cache 1:M * Background saving terminated with success
    21:59:20.512 web  GET /checkout 200 in 64ms
    21:59:31.806 api WARNING:  payment sandbox answered in 1.9 s, retrying
    21:59:33.081 db LOG:  duration: 312.114 ms  statement: INSERT INTO orders ...
    21:59:33.120 api INFO:     172.18.0.5:51142 - "POST /orders HTTP/1.1" 201 Created
    21:59:33.166 web  POST /checkout 303 in 1420ms
    21:59:33.240 web  GET /orders/1042 200 in 39ms
    """
    static let analytics = """
    18:41:10.204 postgres LOG:  database system is ready to accept connections
    18:41:12.870 metabase INFO metabase.core :: Starting Metabase version v0.58.2
    18:41:31.415 metabase INFO metabase.core :: Metabase Initialization COMPLETE in 18.5 s
    18:52:07.332 metabase INFO metabase.server :: GET /api/dashboard/4 200 86.1 ms (12 DB calls)
    18:52:07.918 metabase INFO metabase.server :: POST /api/dataset 202 412.7 ms (9 DB calls)
    18:56:10.340 postgres LOG:  checkpoint starting: time
    18:56:14.551 postgres LOG:  checkpoint complete: wrote 41 buffers (0.3%)
    """

    static func fill(_ store: Store, _ answer: String? = nil, list: Bool = true) {
        let answer = answer ?? status
        let listed: [Listed] = !list ? [] : Self.list.map { one in
            var labels: [String: String] = [:]
            if let project = one.project { labels = ["com.docker.compose.project": project, "com.docker.compose.service": one.service!] }
            return Listed(Id: one.id, Names: ["/" + one.name], Image: one.image, State: one.state, Status: one.status, Labels: labels)
        }
        guard var status = Status.read(Data(answer.utf8)) else { fatalError("cannot read the example") }
        status.version = Store.version
        // CPU use is calculated from two answers: in the previous one every counter was lower.
        var before = status
        before.atMs -= 2000
        before.projects = before.projects?.map { project in
            var project = project
            project.containers = project.containers.map { var box = $0; box.cpuMs -= box.cpuMs % 1000; return box }
            return project
        }
        (store.status, store.items) = (status, geckonItems(status, before: before, listed))
    }

    static func lines(_ log: String) -> [LogLine] {
        log.split(separator: "\n").map { line in
            let words = line.split(separator: " ", maxSplits: 2, omittingEmptySubsequences: false)
            let text = words[2].drop { $0 == " " }
            return LogLine(time: "2026-12-25T\(words[0])Z", source: String(words[1]), text: text, level: .init(of: text))
        }
    }

    static func take(_ folder: String) throws {
        try FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true)
        try menuBar(folder + "/menubar.png")
        for dark in [false, true] {
            let theme = dark ? "dark" : "light"
            let store = Store()
            fill(store)
            store.picked = "shop"
            store.journal.show(lines(shop))
            try save(store, dark, "\(folder)/window-\(theme).png")
            store.picked = "analytics"
            store.journal.show(lines(analytics))
            try save(store, dark, "\(folder)/asleep-\(theme).png")
            fill(store, #"{"state": "running", "version": "0.3.0", "autostart": false, "sleep_after": 900, "memory": 545259520, "cpu_ms": 1, "at_ms": 1, "troubles": [], "projects": []}"#, list: false)
            try save(store, dark, "\(folder)/empty-\(theme).png")
            store.status?.used = false
            try save(store, dark, "\(folder)/docker-\(theme).png")
            fill(store, #"{"state": "off", "version": "0.3.0", "autostart": false, "sleep_after": 900, "memory": 0, "cpu_ms": 0, "at_ms": 1, "troubles": []}"#, list: false)
            try save(store, dark, "\(folder)/off-\(theme).png")
            store.status?.fresh = true
            try save(store, dark, "\(folder)/fresh-\(theme).png")
            try save(Store(misplaced: true), dark, "\(folder)/move-\(theme).png")
        }
    }

    /// The icon in the menu bar: off, running, two asleep, each on a light and on a dark bar.
    private static func menuBar(_ path: String) throws {
        let size = NSSize(width: 150, height: 48)
        guard let image = bitmap(size, scale: 4) else { return }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: image)
        for dark in [false, true] {
            let ink = dark ? NSColor.white : .black, bottom = dark ? 0.0 : 24
            (dark ? NSColor(white: 0.16, alpha: 1) : NSColor(white: 0.93, alpha: 1)).setFill()
            NSRect(x: 0, y: bottom, width: size.width, height: 24).fill()
            for (at, (on, asleep)) in [(false, false), (true, false), (true, true)].enumerated() {
                let place = NSRect(x: 16 + 44 * Double(at), y: bottom + 3, width: 18, height: 18)
                let icon = NSImage(size: place.size, flipped: false) { rect in
                    menuIcon(on: on, asleep: asleep).draw(in: rect)
                    ink.set()
                    rect.fill(using: .sourceIn)
                    return true
                }
                icon.draw(in: place)
                if asleep { ("2" as NSString).draw(at: NSPoint(x: place.maxX + 3, y: bottom + 4), withAttributes: [.font: NSFont.menuBarFont(ofSize: 0), .foregroundColor: ink]) }
            }
        }
        NSGraphicsContext.restoreGraphicsState()
        try image.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: path))
        print(path)
    }

    /// A window that takes itself for the main one, though nobody sees it: otherwise everything in it would be gray.
    private final class Still: NSWindow {
        override var isKeyWindow: Bool { true }
        override var isMainWindow: Bool { true }
    }

    private static func save(_ store: Store, _ dark: Bool, _ path: String) throws {
        let window = makeWindow(store, Still.self, toggles: StillSwitch())
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        guard let frame = window.contentView?.superview else { return }
        frame.layoutSubtreeIfNeeded()
        let margin = 44.0, size = NSSize(width: frame.bounds.width + 2 * margin, height: frame.bounds.height + 2 * margin)
        guard let inside = bitmap(frame.bounds.size), let whole = bitmap(size) else { return }
        frame.cacheDisplay(in: frame.bounds, to: inside)
        // macOS gives a window its corners and shadow only on the screen.
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: whole)
        let place = NSRect(origin: NSPoint(x: margin, y: margin + 6), size: frame.bounds.size)
        let shape = NSBezierPath(roundedRect: place, xRadius: 14, yRadius: 14)
        let shadow = NSShadow()
        (shadow.shadowBlurRadius, shadow.shadowOffset, shadow.shadowColor) = (30, NSSize(width: 0, height: -12), .black.withAlphaComponent(dark ? 0.55 : 0.28))
        NSGraphicsContext.saveGraphicsState()
        shadow.set()
        NSColor.black.setFill()
        shape.fill()
        NSGraphicsContext.restoreGraphicsState()
        NSGraphicsContext.saveGraphicsState()
        shape.addClip()
        inside.draw(in: place)
        NSGraphicsContext.restoreGraphicsState()
        // A window that is not on the screen has gray buttons.
        let lights: [(NSWindow.ButtonType, NSColor)] = [(.closeButton, NSColor(srgbRed: 1, green: 0.37, blue: 0.34, alpha: 1)),
            (.miniaturizeButton, NSColor(srgbRed: 1, green: 0.74, blue: 0.18, alpha: 1)), (.zoomButton, NSColor(srgbRed: 0.16, green: 0.78, blue: 0.25, alpha: 1))]
        for (kind, color) in lights {
            guard let button = window.standardWindowButton(kind) else { continue }
            color.setFill()
            NSBezierPath(ovalIn: frame.convert(button.bounds, from: button).offsetBy(dx: place.minX, dy: place.minY)).fill()
        }
        (dark ? NSColor.white.withAlphaComponent(0.16) : NSColor.black.withAlphaComponent(0.12)).setStroke()
        let edge = NSBezierPath(roundedRect: place.insetBy(dx: 0.25, dy: 0.25), xRadius: 14, yRadius: 14)
        edge.lineWidth = 0.5
        edge.stroke()
        NSGraphicsContext.restoreGraphicsState()
        try whole.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: path))
        print(path)
    }

    /// Two pixels per point, as on a Retina screen.
    static func bitmap(_ size: NSSize, scale: Double = 2) -> NSBitmapImageRep? {
        let image = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * scale), pixelsHigh: Int(size.height * scale), bitsPerSample: 8,
                                     samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
        image?.size = size
        return image
    }

    /// The .iconset folder, from which iconutil makes the icon. The drawings are square SVG files: the whole gecko, and only its face for the smallest pictures.
    /// The margins, the corners and the shadow are those of Apple's template, and the colors have the usual 8 bits. Then macOS 27 takes the icon
    /// for a proper one and gives it the same light edge as to its neighbors. With 16 bits (this is what ImageRenderer draws) it lies on a gray tile.
    static func icon(_ folder: String, _ whole: String, _ face: String) throws {
        guard let whole = NSImage(contentsOfFile: whole), let face = NSImage(contentsOfFile: face) else { throw Failure(text: "no \(whole) or \(face)") }
        try FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true)
        for (points, scale) in [(16, 1), (16, 2), (32, 1), (32, 2), (128, 1), (128, 2), (256, 1), (256, 2), (512, 1), (512, 2)] {
            let side = points * scale, unit = Double(side) / 1024
            guard let colors = CGColorSpace(name: CGColorSpace.sRGB),
                  let page = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0, space: colors,
                                       bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
            else { throw Failure(text: "the icon was not drawn") }
            let tile = CGRect(x: 100 * unit, y: 100 * unit, width: 824 * unit, height: 824 * unit)
            let shape = CGPath(roundedRect: tile, cornerWidth: 185.4 * unit, cornerHeight: 185.4 * unit, transform: nil)
            page.saveGState()
            page.setShadow(offset: CGSize(width: 0, height: -12 * unit), blur: 28 * unit, color: CGColor(gray: 0, alpha: 0.5))
            page.addPath(shape)
            page.fillPath()
            page.restoreGState()
            page.addPath(shape)
            page.clip()
            NSGraphicsContext.current = NSGraphicsContext(cgContext: page, flipped: false)
            (side < 64 ? face : whole).draw(in: tile)
            let data = page.makeImage().flatMap { NSBitmapImageRep(cgImage: $0).representation(using: .png, properties: [:]) }
            try data?.write(to: URL(fileURLWithPath: "\(folder)/icon_\(points)x\(points)\(scale == 2 ? "@2x" : "").png"))
        }
    }
}
