// What the app shows: geckon status --json and Docker's list put together. Only calculations, no windows, no sockets.

import Foundation

/// The answer of `geckon status --json`, src/status.rs explains the fields. A missing field or an unknown state means
/// that the app and geckon are of different versions, Geckon.status says so. The values below are for tests only.
struct Status: Decodable, Equatable {
    enum State: String, Decodable { case off, preparing, starting, running, lost }
    var state = State.off
    var version = ""
    var fresh: Bool?
    var used: Bool?
    var autostart = false
    var sleepAfter = 900
    var memory = 0
    var cpuMs = 0
    var atMs = 0
    var prepared: Int?
    var troubles: [String] = []
    var sitesTrouble: String?
    var projects: [Project]?

    struct Project: Decodable, Equatable {
        var name: String
        var compose: Bool
        var asleepFor: Int?
        var sleepsIn: Int?
        var staysAwake: String?
        var containers: [Container]
    }

    struct Container: Decodable, Equatable {
        var id: String
        var name: String
        var memory: Int
        var onDisk: Int
        var cpuMs: Int
        var ports: [Port]
        var sites: [String]
    }

    struct Port: Decodable, Equatable, Hashable {
        var port: Int
        var inner: Int
        var type: String
        var url: String?
        var trouble: String?
    }

    init() {}

    static func read(_ answer: Data) -> Status? {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try? decoder.decode(Status.self, from: answer)
    }
}

/// A container in Docker's answer to /containers/json?all=1. The field names are Docker's.
struct Listed: Decodable, Equatable {
    var Id: String
    var Names: [String]?
    var Image: String?
    var State: String?
    var Status: String?
    var Labels: [String: String]?

    var name: String { String((Names?.first ?? Id).drop { $0 == "/" }) }
    var project: String? { label("project") }
    /// The name of the service, and a number for its second copy and later ones.
    var service: String? { label("service").map { $0 + (label("container-number").flatMap { $0 == "1" ? nil : " \($0)" } ?? "") } }
    func label(_ name: String) -> String? { Labels?["com.docker.compose." + name] }
    /// geckon tells programs that a sleeping container is running (src/projects/portrait.rs). Only the text for people says it all.
    var mood: Mood {
        if Status?.hasSuffix("(Paused)") == true { return .asleep }
        return switch State { case "running", "restarting": .running; default: .stopped }
    }

    static func read(_ answer: Data) -> [Listed]? { try? JSONDecoder().decode([Listed].self, from: answer) }
}

enum Mood { case running, asleep, stopped }

enum Deed: String {
    case start, stop, sleep, wake

    var name: String {
        switch self {
        case .start: "Start"
        case .stop: "Stop"
        case .sleep: "Sleep"
        case .wake: "Wake up"
        }
    }

    var symbol: String {
        switch self {
        case .start: "play.fill"
        case .stop: "stop.fill"
        case .sleep: "moon"
        case .wake: "sun.max.fill"
        }
    }
}

/// A row in the table of containers.
struct Box: Identifiable, Equatable {
    var id: String
    /// The full name, as in docker ps, and a short one: inside a project the name of the service is enough.
    var name: String
    var short: String
    var image: String
    var mood: Mood
    /// What is wrong with it, if there is something to say: "unhealthy", "exit code 1".
    var note: String?
    var bad = false
    var memory = 0
    var onDisk = 0
    var cpu: Double?
    var ports: [Status.Port] = []
    /// What has to start before it.
    var needs: [String] = []
}

/// A Compose project, or several if they share a network, or a single container.
struct Item: Identifiable, Equatable {
    var name: String
    var compose: Bool
    var mood: Mood
    var asleepFor = 0
    var sleepsIn: Int?
    var staysAwake: String?
    var sites: [String] = []
    var boxes: [Box]

    var id: String { name }
    var memory: Int { boxes.reduce(0) { $0 + $1.memory } }
    /// How much of its memory went back to the Mac while it sleeps.
    var onDisk: Int { mood == .asleep ? boxes.reduce(0) { $0 + $1.onDisk } : 0 }
    var cpu: Double? { boxes.contains { $0.cpu != nil } ? boxes.reduce(0) { $0 + ($1.cpu ?? 0) } : nil }

    /// What can be done with it.
    var deeds: [Deed] {
        switch mood {
        case .running: [.sleep, .stop]
        case .asleep: [.wake, .stop]
        case .stopped: [.start]
        }
    }

    /// In one phrase: how it is and what comes next.
    var sentence: String {
        switch mood {
        case .asleep: return "asleep for \(span(asleepFor))"
        case .stopped: return "stopped"
        case .running:
            if let sleepsIn { return "sleeps in \(span(sleepsIn))" }
            return staysAwake == nil ? "running" : "stays awake"
        }
    }
}

/// Joins geckon's answer and Docker's full list: geckon knows running containers, Docker also the stopped ones.
func geckonItems(_ status: Status, before: Status?, _ listed: [Listed]) -> [Item] {
    let known = Dictionary(listed.map { ($0.Id, $0) }) { first, _ in first }
    let earlier = Dictionary((before?.projects ?? []).flatMap(\.containers).map { ($0.id, $0) }) { first, _ in first }
    let passed = status.atMs - (before?.atMs ?? 0)
    var items = (status.projects ?? []).map { project in
        let mood = project.asleepFor == nil ? Mood.running : .asleep
        let boxes = project.containers.map { container in
            var box = Box(id: container.id, name: container.name, short: container.name, image: "", mood: mood)
            if let listed = known[container.id] { describe(&box, listed) }
            (box.memory, box.onDisk, box.ports, box.mood) = (container.memory, container.onDisk, container.ports, mood)
            // The container could be restarted, and its CPU time started from zero.
            if let old = earlier[container.id], old.cpuMs <= container.cpuMs, passed > 0 {
                box.cpu = Double(container.cpuMs - old.cpuMs) / Double(passed)
            }
            return box
        }
        return Item(name: project.name, compose: project.compose, mood: mood, asleepFor: project.asleepFor ?? 0, sleepsIn: project.sleepsIn,
                    staysAwake: project.staysAwake, sites: sites(project), boxes: boxes)
    }
    let shown = Set(items.flatMap { $0.boxes.map(\.id) })
    // One-time commands of docker compose run stay in Docker's list forever, but they are not part of the project.
    for listed in listed where !shown.contains(listed.Id) && listed.label("oneoff") != "True" {
        // Running, but unknown to geckon yet: it has just started, or the background process is of the old version.
        let mood = listed.mood
        var box = Box(id: listed.Id, name: listed.name, short: listed.name, image: "", mood: mood)
        describe(&box, listed)
        let owner = listed.project ?? listed.name, compose = listed.project != nil
        // For projects that share a network, geckon joins their names with a plus sign.
        if let at = items.firstIndex(where: { $0.compose == compose && $0.name.split(separator: "+").contains(owner[...]) }) {
            items[at].boxes.append(box)
            if items[at].mood == .stopped { items[at].mood = mood }
        } else {
            items.append(Item(name: owner, compose: compose, mood: mood, boxes: [box]))
        }
    }
    for at in items.indices { items[at].boxes.sort { $0.short.localizedStandardCompare($1.short) == .orderedAscending } }
    return items.sorted { ($0.compose ? 0 : 1, $0.name) < ($1.compose ? 0 : 1, $1.name) }
}

private func describe(_ box: inout Box, _ listed: Listed) {
    box.short = listed.service ?? listed.name
    box.image = listed.Image?.split(separator: "@").first.map(String.init) ?? ""
    // A compose label: "db:service_healthy:false,cache:service_started:true".
    box.needs = listed.label("depends_on")?.split(separator: ",").compactMap { $0.split(separator: ":").first.map(String.init) } ?? []
    let status = listed.Status ?? ""
    switch listed.State {
    case "restarting": (box.note, box.bad) = ("restarting", true)
    case "exited":
        let code = status.split(whereSeparator: { "()".contains($0) }).dropFirst().first.map(String.init) ?? "0"
        // 143 and 137: the user asked it to stop.
        if !["0", "143", "137"].contains(code) { (box.note, box.bad) = ("exit code \(code)", true) }
    case "running" where status.contains("(unhealthy)"): (box.note, box.bad) = ("unhealthy", true)
    case "running" where status.contains("(health: starting)"): box.note = "starting"
    default: break
    }
}

/// Addresses of the project. Short ones go first: shop.localhost matters more than web.shop.localhost.
private func sites(_ project: Status.Project) -> [String] {
    let depth = { (site: String) in site.count { $0 == "." } }
    return project.containers.flatMap(\.sites).sorted { (depth($0), $0) < (depth($1), $1) }
}

/// The order to start in: first those that the others need. To stop, the other way round.
func inOrder(_ boxes: [Box]) -> [Box] {
    var left = boxes, ordered: [Box] = []
    while !left.isEmpty {
        let waiting = Set(left.map(\.short))
        // If they wait for each other in a circle, start them as they are.
        let ready = left.filter { box in !box.needs.contains { $0 != box.short && waiting.contains($0) } }
        let next = ready.isEmpty ? left : ready
        ordered += next
        left.removeAll { box in next.contains { $0.id == box.id } }
    }
    return ordered
}
