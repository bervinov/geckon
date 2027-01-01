// Numbers in words, the same as in geckon status.

/// "1 container", "2 containers".
func count(_ number: Int, _ word: String) -> String {
    "\(number) \(word)\(number == 1 ? "" : "s")"
}

/// "512 MB" or "1.4 GB".
func size(_ bytes: Int) -> String {
    let mega = bytes >> 20, tenths = mega * 10 / 1024
    return mega < 1000 ? "\(mega) MB" : "\(tenths / 10).\(tenths % 10) GB"
}

/// "5 min", "3 h" or "2 days".
func span(_ seconds: Int) -> String {
    let minutes = seconds / 60
    return switch minutes {
    case ..<1: "less than a minute"
    case ..<120: "\(minutes) min"
    case ..<2880: "\(minutes / 60) h"
    default: "\(minutes / 1440) days"
    }
}

/// A share of one core, as in Activity Monitor. While there is only one answer of geckon, it cannot be calculated yet.
func percent(_ share: Double?) -> String {
    guard let share else { return "–" }
    let tenths = Int((share * 1000).rounded())
    if tenths >= 1000 { return "\(tenths / 10)%" } // with such a load tenths are of no use and take room
    return "\(tenths / 10).\(tenths % 10)%"
}
