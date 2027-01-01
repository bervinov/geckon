// The folder of geckon (~/.geckon or GECKON_HOME), its settings, and where the program itself is.

import Foundation

enum Home {
    private static let user = ProcessInfo.processInfo.environment["HOME"] ?? NSHomeDirectory() // as in geckon itself
    static let folder = ProcessInfo.processInfo.environment["GECKON_HOME"] ?? user + "/.geckon"
    static let docker = folder + "/docker.sock"

    static func value(_ name: String, in config: String) -> String? {
        config.split(separator: "\n").lazy.compactMap { pair($0) }.first { $0.name == name }?.value
    }

    /// The same text with a new value. Other lines and notes after # stay as they are.
    static func setting(_ name: String, to value: String, in config: String) -> String {
        var lines = config.components(separatedBy: "\n")
        if let at = lines.firstIndex(where: { pair($0[...])?.name == name }) {
            let note = lines[at].firstIndex(of: "#").map { " " + lines[at][$0...] } ?? ""
            lines[at] = "\(name)=\(value)\(note)"
            return lines.joined(separator: "\n")
        }
        return config + (config.isEmpty || config.hasSuffix("\n") ? "" : "\n") + "\(name)=\(value)\n"
    }

    static func set(_ name: String, _ value: String) throws {
        // The settings file may be a link into a folder where the user keeps all settings, and a link must stay a link.
        let file = URL(fileURLWithPath: folder + "/config").resolvingSymlinksInPath().path
        let old = FileManager.default.fileExists(atPath: file) ? try String(contentsOfFile: file, encoding: .utf8) : ""
        try FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try setting(name, to: value, in: old).write(toFile: file, atomically: true, encoding: .utf8)
    }

    private static func pair(_ line: Substring) -> (name: String, value: String)? {
        let parts = line.prefix { $0 != "#" }.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
        guard parts.count == 2 else { return nil }
        return (parts[0].trimmingCharacters(in: .whitespaces), parts[1].trimmingCharacters(in: .whitespaces))
    }

    /// The app from the disk image has the geckon command in itself.
    private static let inside = Bundle.main.bundlePath + "/Contents/Helpers/geckon"

    /// The app was opened right in the disk image, or in Downloads, and then macOS runs a copy of it somewhere else (App Translocation).
    /// Nothing can be written in such a place, and sooner or later it is gone. geckon must not start from there.
    static let misplaced = FileManager.default.fileExists(atPath: inside) && (inside.contains("/AppTranslocation/")
        || (try? Bundle.main.bundleURL.resourceValues(forKeys: [.volumeIsReadOnlyKey]))?.volumeIsReadOnly == true)

    /// Where the geckon command is: the one now running, the one in this app, or else where install.sh, make install and Homebrew put it.
    static func program() -> String? {
        let environment = ProcessInfo.processInfo.environment
        let usual = [inside, user + "/.local/bin/geckon", "/opt/homebrew/bin/geckon", "/usr/local/bin/geckon"]
        return ([environment["GECKON_BIN"], working()].compactMap { $0 } + usual).first(where: FileManager.default.isExecutableFile)
    }

    /// The program of the background process, if alive. An old number may now belong to another program, so check the name too.
    private static func working() -> String? {
        guard let pids = try? String(contentsOfFile: folder + "/pids", encoding: .utf8),
              let pid = pids.split(separator: " ").first.flatMap({ Int32($0) }) else { return nil }
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        let size = Int(proc_pidpath(pid, &path, UInt32(path.count)))
        let program = String(decoding: path.prefix(max(0, size)).map(UInt8.init(bitPattern:)), as: UTF8.self)
        return program.hasSuffix("/geckon") ? program : nil
    }
}
