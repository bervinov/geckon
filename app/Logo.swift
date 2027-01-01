// The gecko of geckon in the menu bar. Eyes open: running. Eyes closed: asleep. Pale: off.
// The whole gecko is on the icon of the app, see icon.svg. The window has none: its icon is in the Dock anyway.

import AppKit

/// The head of the gecko, 18 by 18 points, the y axis goes down: at this size there is no room for the rest.
/// It is the head from icon.svg with one even line. macOS itself colors it for the light and dark theme.
func menuIcon(on: Bool, asleep: Bool) -> NSImage {
    let image = NSImage(size: NSSize(width: 18, height: 18), flipped: true) { _ in
        NSColor.black.withAlphaComponent(on ? 1 : 0.4).set()
        draw("""
            7.15 2.38 8.23 2.35 8.68 3.26 9.62 3.44 10.64 3.68 11.61 2.59 12.9 3.08 15.5 4.07 14.86 5.43 15.62 7.12\
             15.92 7.78 16.7 8.05 16.94 8.74 18.27 12.39 13.63 14.32 11 15.26 9.05 15.98 7.06 15.38 5.25 14.44\
             2.44 13.02 -0.81 11.88 1.75 7.78 2.08 7.27 2.59 6.96 2.89 6.51 3.89 4.98 3.71 2.44 7.15 2.38
            """, width: 1.35, closed: true)
        if on, asleep {
            draw("4.27 7.94 5.17 8.94 6.07 8.94 6.97 7.94", width: 1.1)
            draw("10.63 7.99 11.53 8.99 12.43 8.99 13.33 7.99", width: 1.1)
            draw("7.25 11.29 8.34 12.46 9.44 12.38 10.53 11.05", width: 1.1)
        } else {
            NSBezierPath(ovalIn: NSRect(x: 4.92, y: 7.13, width: 2.1, height: 2.42)).fill()
            NSBezierPath(ovalIn: NSRect(x: 10.58, y: 7.18, width: 2.1, height: 2.42)).fill()
            draw("7.25 10.93 8.34 12.1 9.44 12.02 10.53 10.69", width: 1.1)
        }
        return true
    }
    image.isTemplate = true
    return image
}

/// A line of curves: the first point, then three points for each curve, as SVG writes them.
private func draw(_ curves: String, width: Double, closed: Bool = false) {
    let numbers = curves.split(separator: " ").compactMap { Double($0) }
    let points = stride(from: 0, to: numbers.count, by: 2).map { NSPoint(x: numbers[$0], y: numbers[$0 + 1]) }
    let line = NSBezierPath()
    line.move(to: points[0])
    for next in stride(from: 1, to: points.count, by: 3) {
        line.curve(to: points[next + 2], controlPoint1: points[next], controlPoint2: points[next + 1])
    }
    if closed { line.close() }
    (line.lineWidth, line.lineCapStyle, line.lineJoinStyle) = (width, .round, .round)
    line.stroke()
}
