// The look of the window: black and white, like the icon. There are two more colors: yellow is the light of what is running, red is trouble.

import SwiftUI

extension NSColor {
    convenience init(rgb: Int, _ alpha: Double = 1) {
        self.init(srgbRed: Double(rgb >> 16) / 255, green: Double(rgb >> 8 & 255) / 255, blue: Double(rgb & 255) / 255, alpha: alpha)
    }
}

extension NSAppearance {
    var dark: Bool { bestMatch(from: [.aqua, .darkAqua]) == .darkAqua }
}

/// A color for the light theme and one for the dark theme.
private func pair(_ light: NSColor, _ dark: NSColor) -> Color { Color(nsColor: NSColor(name: nil) { $0.dark ? dark : light }) }

enum Look {
    static let main = pair(NSColor(rgb: 0xFFFFFF), NSColor(rgb: 0x0F1014))
    static let side = pair(NSColor(rgb: 0xF5F5F7), NSColor(rgb: 0x17181D))
    static let card = pair(NSColor(rgb: 0x0F1014, 0.03), NSColor(rgb: 0xFFFFFF, 0.04))
    static let button = pair(NSColor(rgb: 0xECECEF), NSColor(rgb: 0x2A2C33))
    static let line = pair(NSColor(rgb: 0x0F1014, 0.10), NSColor(rgb: 0xFFFFFF, 0.11))
    static let picked = pair(NSColor(rgb: 0x0F1014, 0.08), NSColor(rgb: 0xFFFFFF, 0.12))

    static let text = pair(NSColor(rgb: 0x0F1014), NSColor(rgb: 0xF5F5F7))
    static let soft = pair(NSColor(rgb: 0x0F1014, 0.64), NSColor(rgb: 0xF5F5F7, 0.62))
    /// The moon of a sleeping project and the empty circle of a stopped one.
    static let dim = pair(NSColor(rgb: 0x5F636E), NSColor(rgb: 0xA8ACB7)), faint = pair(NSColor(rgb: 0x0F1014, 0.34), NSColor(rgb: 0xF5F5F7, 0.34))
    /// The light of what is running, the same in both themes.
    static let lamp = Color(nsColor: NSColor(rgb: 0xFFBE33))
    static let alarm = pair(NSColor(rgb: 0xC4301C), NSColor(rgb: 0xFF8A75))

    /// A log is black in both themes, so its colors are for a dark background only.
    enum Log {
        static let back = pair(NSColor(rgb: 0x0F1014), NSColor(rgb: 0x08090B))
        static let text = NSColor(rgb: 0xE8E9ED), time = NSColor(rgb: 0xE8E9ED, 0.52)
        static let warning = NSColor(rgb: 0xFFCB45), error = NSColor(rgb: 0xFF8A75)
        static let found = NSColor(rgb: 0xFFBE33, 0.42)
        /// Each service has its own color. No red and no yellow: these are for errors and warnings.
        static let names = [0x86C5FF, 0xC8B0FF, 0x8DE0B0, 0x74D9DB, 0xF2A7CF, 0xBFC4D0].map { NSColor(rgb: $0) }
    }

    /// Names and numbers are round, like the gecko.
    static func round(_ size: Double, _ weight: Font.Weight = .bold) -> Font { .system(size: size, weight: weight, design: .rounded) }
}

/// The state of a project or a container as a small sign: a light that is on, a moon, or an empty circle for a stopped one.
struct SignView: View {
    var mood: Mood
    var bad = false
    var busy = false

    var body: some View {
        ZStack {
            if busy {
                ProgressView().controlSize(.small).scaleEffect(0.8)
            } else if bad {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Look.alarm)
            } else {
                if mood == .running { Circle().fill(Look.lamp.opacity(0.3)) }
                Image(systemName: mood.symbol).font(.system(size: mood == .asleep ? 11 : 9, weight: .bold)).foregroundStyle(mood.color)
            }
        }
        .font(.system(size: 12))
        .frame(width: 15, height: 15)
        .accessibilityHidden(true)
    }
}

/// The same sign for a menu.
func signIcon(_ mood: Mood) -> NSImage {
    NSImage(size: NSSize(width: 16, height: 16), flipped: false) { place in
        let setup = NSImage.SymbolConfiguration(pointSize: mood == .asleep ? 12 : 10, weight: .bold).applying(.init(paletteColors: [NSColor(mood.color)]))
        guard let sign = NSImage(systemSymbolName: mood.symbol, accessibilityDescription: nil)?.withSymbolConfiguration(setup) else { return false }
        sign.draw(in: NSRect(x: place.midX - sign.size.width / 2, y: place.midY - sign.size.height / 2, width: sign.size.width, height: sign.size.height))
        return true
    }
}

private extension Mood {
    var symbol: String { switch self { case .running: "circle.fill"; case .asleep: "moon.fill"; case .stopped: "circle" } }
    var color: Color { switch self { case .running: Look.lamp; case .asleep: Look.dim; case .stopped: Look.faint } }
}

/// A button. The main one is black on white and white on black.
struct Pill: ButtonStyle {
    var main = false
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label.font(.system(size: 13, weight: .semibold)).foregroundStyle(main ? Look.main : Look.text)
            .padding(.horizontal, 14).frame(height: 30)
            .background(Capsule().fill(main ? Look.text : Look.button))
            .contentShape(Capsule())
            .opacity(configuration.isPressed ? 0.7 : enabled ? 1 : 0.45)
    }
}
