// The window: the list of projects and the settings on the left, the chosen project on the right.

import SwiftUI

/// Like @State. In the SDK of macOS 27 it is a macro, and its plugin is only in Xcode, so for Command Line Tools we have our own.
@propertyWrapper struct Local<Value>: DynamicProperty {
    private var state: State<Value>
    init(wrappedValue: Value) { state = State(initialValue: wrappedValue) }
    var wrappedValue: Value { get { state.wrappedValue } nonmutating set { state.wrappedValue = newValue } }
    var projectedValue: Binding<Value> { state.projectedValue }
}

struct WindowView: View {
    @ObservedObject var store: Store

    var body: some View {
        HStack(spacing: 0) {
            SideView(store: store).frame(width: 268).background(Look.side)
            Look.line.frame(width: 1)
            VStack(spacing: 0) {
                TroubleView(store: store)
                if let item = store.item, store.status?.state == .running {
                    ItemView(store: store, item: item).id(item.id)
                } else {
                    BlankView(store: store)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Look.main)
        }
        .foregroundStyle(Look.text)
        .tint(Look.text)
        .ignoresSafeArea()
    }
}

// MARK: the left side

struct SideView: View {
    @ObservedObject var store: Store
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    rows("Projects", store.items.filter(\.compose))
                    rows("Containers", store.items.filter { !$0.compose })
                }
                .padding(.horizontal, 10).padding(.bottom, 10)
            }
            .padding(.top, 38) // below the buttons of the window
            .focusable()
            .focused($focused)
            .focusEffectDisabled()
            .onMoveCommand(perform: move)
            SettingsView(store: store)
        }
    }

    @ViewBuilder private func rows(_ title: String, _ items: [Item]) -> some View {
        if !items.isEmpty {
            Text(title).font(Look.round(11, .semibold)).foregroundStyle(Look.soft)
                .padding(.horizontal, 8).padding(.top, 10).padding(.bottom, 4)
                .accessibilityAddTraits(.isHeader)
            ForEach(items) { item in
                RowView(item: item, picked: store.picked == item.id, focused: focused, busy: store.doing[item.id] != nil)
                    .onTapGesture { store.pick(item.id); focused = true }
                    .accessibilityAction { store.pick(item.id) }
            }
        }
    }

    private func move(_ way: MoveCommandDirection) {
        guard let at = store.items.firstIndex(where: { $0.id == store.picked }) else { return }
        let next = way == .up ? at - 1 : way == .down ? at + 1 : at
        if store.items.indices.contains(next) { store.pick(store.items[next].id) }
    }
}

struct RowView: View {
    var item: Item
    var picked: Bool
    var focused: Bool
    var busy: Bool

    var body: some View {
        HStack(spacing: 10) {
            SignView(mood: item.mood, bad: item.boxes.contains(where: \.bad), busy: busy)
            VStack(alignment: .leading, spacing: 1) {
                Text(item.name).font(Look.round(13, .semibold)).lineLimit(1).truncationMode(.middle)
                Text(item.sentence).font(.system(size: 11)).foregroundStyle(Look.soft).lineLimit(1)
            }
            Spacer(minLength: 6)
            if item.mood == .running {
                Text(size(item.memory)).foregroundStyle(Look.soft)
            } else if item.onDisk >> 20 > 0 {
                BackView(bytes: item.onDisk)
            }
        }
        .font(.system(size: 11)).monospacedDigit()
        .padding(.horizontal, 8).padding(.vertical, 6)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(picked ? Look.picked.opacity(focused ? 1 : 0.7) : .clear))
        .contentShape(Rectangle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel([item.name, item.sentence, memory].compactMap { $0 }.joined(separator: ", "))
        .accessibilityAddTraits(picked ? [.isButton, .isSelected] : .isButton)
    }

    private var memory: String? {
        item.mood == .running ? size(item.memory) : item.onDisk >> 20 > 0 ? "\(size(item.onDisk)) went back to the Mac" : nil
    }
}

/// Memory that went back to the Mac while its owner sleeps.
struct BackView: View {
    var bytes: Int

    var body: some View {
        HStack(spacing: 3) {
            Image(systemName: "arrow.uturn.backward").font(.system(size: 9, weight: .semibold)).accessibilityHidden(true)
            Text(size(bytes))
        }
        .help("Went back to the Mac")
    }
}

/// geckon as a whole: whether it is on, how much memory it takes and how much it gave back, and its settings.
struct SettingsView: View {
    @ObservedObject var store: Store
    private static let choices = [300, 900, 1800, 3600, 14400, 0]

    var body: some View {
        let current = store.status?.sleepAfter ?? 900
        VStack(spacing: 8) {
            HStack {
                Text(store.sentence.prefix(1).uppercased() + store.sentence.dropFirst())
                Spacer()
                if store.doing[""] != nil { ProgressView().controlSize(.mini) }
                toggle("geckon is on", store.on) { store.power($0) }.disabled(store.doing[""] != nil)
            }
            if store.on {
                figure("Memory in use", store.memory)
                figure("Back to the Mac", store.back)
            }
            HStack {
                Text("Sleep after")
                Spacer()
                Picker("", selection: Binding { current } set: { store.sleepAfter($0) }) {
                    ForEach((Self.choices + (Self.choices.contains(current) ? [] : [current])), id: \.self) { seconds in
                        Text(seconds == 0 ? "never" : seconds < 120 ? "\(seconds) s" : span(seconds)).tag(seconds)
                    }
                }
                .labelsHidden().fixedSize().foregroundStyle(Color.primary)
                .accessibilityLabel("Sleep after")
            }
            HStack {
                Text("Start at login")
                Spacer()
                toggle("Start at login", store.status?.autostart ?? false) { store.autostart($0) }
            }
        }
        .font(.system(size: 12))
        .padding(.horizontal, 18).padding(.vertical, 12)
        .overlay(alignment: .top) { Look.line.frame(height: 1) }
        .disabled(store.status == nil)
    }

    private func toggle(_ name: String, _ on: Bool, _ set: @escaping (Bool) -> Void) -> some View {
        Toggle(name, isOn: Binding { on } set: { set($0) }).controlSize(.mini).labelsHidden().tint(Look.lamp)
    }

    private func figure(_ name: String, _ bytes: Int) -> some View {
        HStack {
            Text(name)
            Spacer()
            Text(size(bytes)).monospacedDigit()
        }
        .accessibilityElement(children: .combine)
    }
}

// MARK: the right side

struct TroubleView: View {
    @ObservedObject var store: Store

    var body: some View {
        if let news = store.news { card([news], "arrow.clockwise", Look.soft) }
        let troubles = [store.trouble].compactMap { $0 } + (store.status?.troubles ?? [])
        if !troubles.isEmpty { card(troubles, "exclamationmark.triangle.fill", Look.alarm) }
    }

    private func card(_ texts: [String], _ symbol: String, _ color: Color) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(texts, id: \.self) { text in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: symbol).foregroundStyle(color).accessibilityHidden(true)
                    Text(text).font(.system(size: 12)).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                    if text == store.trouble {
                        Button { store.trouble = nil } label: { Image(systemName: "xmark") }
                            .buttonStyle(.borderless).accessibilityLabel("Close")
                    }
                }
            }
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(color.opacity(0.10)))
        .padding(.horizontal, 24).padding(.top, 20)
    }
}

struct ItemView: View {
    @ObservedObject var store: Store
    var item: Item
    @Local private var source: String? = nil
    @Local private var words = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            header
            if !item.sites.isEmpty { sites }
            if let trouble = store.status?.sitesTrouble, item.mood != .stopped {
                Text(trouble).font(.system(size: 12)).foregroundStyle(Look.soft).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
            BoxesView(store: store, item: item)
            LogView(store: store.journal, sources: item.boxes.map(\.short), source: $source, words: $words)
        }
        .padding(.horizontal, 24).padding(.top, 22).padding(.bottom, 22)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text(item.name).font(Look.round(26)).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                Spacer(minLength: 16)
                ForEach(item.deeds, id: \.self, content: button)
            }
            .disabled(store.doing[item.id] != nil)
            HStack(alignment: .top, spacing: 7) {
                SignView(mood: item.mood)
                Text(about).font(.system(size: 13)).foregroundStyle(Look.soft).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func button(_ deed: Deed) -> some View {
        Button { store.perform(deed, item) } label: {
            Label { Text(deed.name) } icon: { Image(systemName: deed.symbol).imageScale(.small) }
        }
        .buttonStyle(Pill(main: deed == .wake || deed == .start))
        .keyboardShortcut(deed == .stop ? "." : deed == .start ? "r" : "s", modifiers: deed == .stop || deed == .start ? .command : [.command, .shift])
    }

    private var about: String {
        switch item.mood {
        case .stopped:
            return "Stopped. Its data is in place."
        case .asleep:
            let back = item.onDisk >> 20 > 0 ? " \(size(item.onDisk)) went back to the Mac." : ""
            return "Asleep for \(span(item.asleepFor)), the first request wakes it up." + back
        case .running:
            if let time = item.sleepsIn { return "Running. Falls asleep in \(span(time)) if nobody visits." }
            if let why = item.staysAwake { return "Running, stays awake: \(why)." }
            return "Running."
        }
    }

    /// Shows as many addresses as fit on one line. The rest are in a menu.
    private var sites: some View {
        ViewThatFits(in: .horizontal) {
            ForEach((1...min(item.sites.count, 8)).reversed(), id: \.self) { shown in
                HStack(spacing: 8) {
                    ForEach(item.sites.prefix(shown), id: \.self, content: chip)
                    if shown < item.sites.count {
                        Menu {
                            ForEach(item.sites.dropFirst(shown), id: \.self) { site in Button(short(site)) { open(site) } }
                        } label: {
                            Text("\(item.sites.count - shown) more").font(.system(size: 12)).foregroundStyle(Look.soft)
                        }
                        .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden).fixedSize()
                    }
                }
            }
        }
    }

    private func chip(_ site: String) -> some View {
        Button { open(site) } label: {
            HStack(spacing: 6) {
                Image(systemName: "globe").font(.system(size: 11))
                Text(short(site)).font(.system(size: 12, weight: .medium)).lineLimit(1).truncationMode(.middle)
            }
            .padding(.horizontal, 10).padding(.vertical, 5)
            .background(Capsule().fill(Look.button))
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .help("Open \(site)").accessibilityRemoveTraits(.isButton).accessibilityAddTraits(.isLink)
    }

    private func short(_ site: String) -> String { site.components(separatedBy: "://").last ?? site }
    private func open(_ site: String) { URL(string: site).map { _ = NSWorkspace.shared.open($0) } }
}

struct BoxesView: View {
    @ObservedObject var store: Store
    var item: Item

    var body: some View {
        let height = 47.0, many = 6.5
        VStack(spacing: 0) {
            line(Text("Container"), Text("State"), Text("CPU"), Text("Memory"), Text("Ports"), Color.clear.frame(height: 1))
                .font(.system(size: 11, weight: .medium)).foregroundStyle(Look.soft).padding(.vertical, 7)
                .accessibilityHidden(true)
            // A big project scrolls: half of the seventh row hints that there is more below.
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(item.boxes) { box in
                        Look.line.frame(height: 1).padding(.leading, 12)
                        row(box).frame(height: height)
                    }
                }
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(minHeight: min(1.5, Double(item.boxes.count)) * (height + 1), maxHeight: min(many, Double(item.boxes.count)) * (height + 1))
        }
        .background(RoundedRectangle(cornerRadius: 12, style: .continuous).fill(Look.card))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Look.line, lineWidth: 1))
        .layoutPriority(1) // the log keeps at least its smallest height, the table needs the rest more
    }

    private func row(_ box: Box) -> some View {
        line(
            VStack(alignment: .leading, spacing: 1) {
                Text(box.short).font(Look.round(13, .semibold)).lineLimit(1).help(box.name)
                Text(box.image).font(.system(size: 11)).foregroundStyle(Look.soft).lineLimit(1).truncationMode(.middle)
            },
            HStack(spacing: 6) {
                SignView(mood: box.mood, bad: box.bad, busy: store.doing[box.id] != nil)
                Text(box.note ?? word(box.mood)).foregroundStyle(box.bad ? Look.alarm : Look.soft)
            },
            Text(box.mood == .running ? percent(box.cpu) : "–").monospacedDigit().foregroundStyle(box.mood == .running ? Look.text : Look.soft),
            memory(box).monospacedDigit(),
            PortsView(ports: box.ports),
            Button { store.perform(box.mood == .stopped ? .start : .stop, box) } label: {
                Image(systemName: box.mood == .stopped ? "play.fill" : "stop.fill").font(.system(size: 10)).foregroundStyle(Look.soft).frame(width: 22, height: 22)
            }
            .buttonStyle(.borderless)
            .disabled(store.doing[box.id] != nil || store.doing[item.id] != nil)
            .help(box.mood == .stopped ? "Start \(box.short)" : "Stop \(box.short)")
            .accessibilityLabel(box.mood == .stopped ? "Start \(box.short)" : "Stop \(box.short)")
        )
        .font(.system(size: 12))
        .accessibilityElement(children: .contain)
    }

    private func line(_ name: some View, _ state: some View, _ cpu: some View, _ memory: some View, _ ports: some View, _ button: some View) -> some View {
        HStack(spacing: 8) {
            name.frame(minWidth: 100, maxWidth: .infinity, alignment: .leading)
            state.frame(width: 100, alignment: .leading)
            cpu.frame(width: 50, alignment: .trailing)
            memory.frame(width: 60, alignment: .trailing)
            ports.frame(minWidth: 84, idealWidth: 104, maxWidth: 104, alignment: .leading).padding(.leading, 10)
            button.frame(width: 22)
        }
        .lineLimit(1)
        .padding(.leading, 12).padding(.trailing, 8)
    }

    /// For a sleeping one, how much memory went back to the Mac.
    @ViewBuilder private func memory(_ box: Box) -> some View {
        switch box.mood {
        case .running: Text(size(box.memory))
        case .asleep where box.onDisk >> 20 > 0: BackView(bytes: box.onDisk)
        case .asleep: Text(size(box.memory)).foregroundStyle(Look.soft)
        case .stopped: Text("–").foregroundStyle(Look.soft)
        }
    }

    private func word(_ mood: Mood) -> String {
        switch mood {
        case .running: "running"
        case .asleep: "asleep"
        case .stopped: "stopped"
        }
    }
}

/// Ports on localhost. A click opens a site and copies the address of a database.
struct PortsView: View {
    var ports: [Status.Port]

    var body: some View {
        if ports.isEmpty { Text("–").foregroundStyle(Look.soft) } else {
            HStack(spacing: 6) {
                let shown = ports.count > 2 ? 1 : 2
                ForEach(ports.prefix(shown), id: \.self) { port in
                    Button { use(port) } label: {
                        HStack(spacing: 3) {
                            if port.trouble != nil { Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 9)).foregroundStyle(Look.alarm) }
                            Text(String(port.port)).monospacedDigit().underline(port.url != nil)
                        }
                    }
                    .buttonStyle(.borderless)
                    .foregroundStyle(Look.text)
                    .help(help(port)).accessibilityLabel(help(port))
                }
                if ports.count > shown {
                    Menu {
                        ForEach(ports.dropFirst(shown), id: \.self) { port in Button(help(port)) { use(port) } }
                    } label: { Text("+\(ports.count - shown)").foregroundStyle(Look.soft) }
                    .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden).fixedSize().accessibilityLabel("More ports")
                }
            }
        }
    }

    private func use(_ port: Status.Port) {
        if let url = port.url.flatMap(URL.init) {
            NSWorkspace.shared.open(url)
        } else {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString("localhost:\(port.port)", forType: .string)
        }
    }

    private func help(_ port: Status.Port) -> String {
        if let trouble = port.trouble { return "Port \(port.port) is not open: \(trouble)" }
        let what = port.url.map { "Open \($0)" } ?? "Copy localhost:\(port.port)"
        return "\(what), inside the container \(port.inner)/\(port.type)"
    }
}

/// When there is nothing to show: geckon is off, it is starting, or there are no containers yet. A new user comes here from the start to docker.
struct BlankView: View {
    @ObservedObject var store: Store

    var body: some View {
        VStack(spacing: 12) {
            Spacer()
            Text(title).font(Look.round(22))
            Text(text).font(.system(size: 13)).foregroundStyle(Look.soft).multilineTextAlignment(.center).frame(maxWidth: 420)
                .fixedSize(horizontal: false, vertical: true)
            content.padding(.top, 8)
            Spacer()
            Spacer()
        }
        .padding(24)
        .frame(maxWidth: .infinity)
    }

    private var state: Status.State? { store.doing[""] == .start && store.status?.state == .off ? .starting : store.status?.state }
    private var fresh: Bool { store.status?.fresh == true }
    /// Docker is running, but the docker command works with another one or there is no such command.
    private var apart: Bool { store.status?.used == false }

    @ViewBuilder private var content: some View {
        switch state {
        case .off: button(fresh ? "Start" : "Turn on") { store.power(true) }.disabled(store.doing[""] != nil)
        case .starting, .preparing: ProgressView().controlSize(.small)
        case .running where store.doing[Store.command] != nil: ProgressView().controlSize(.small)
        case .running where apart: button("Set up docker") { store.connect() }
        case .running:
            VStack(alignment: .leading, spacing: 8) {
                CommandView(text: "docker run -d --name hello nginx", note: "opens at hello.localhost")
                CommandView(text: "docker compose up -d", note: "in the folder of your project")
            }
        default: EmptyView()
        }
    }

    private func button(_ name: String, _ run: @escaping () -> Void) -> some View {
        Button(name, action: run).buttonStyle(Pill(main: true)).keyboardShortcut(.defaultAction)
    }

    private var title: String {
        switch state {
        case .off: fresh ? "Ready to start" : "Turned off"
        case .starting: "Starting"
        case .preparing: "The first start"
        case .running: apart ? "One step left" : "No containers yet"
        case .lost: "Docker does not answer"
        case nil: store.misplaced ? "Move the app to Applications" : store.trouble == nil ? "" : "Something is wrong"
        }
    }

    private var text: String {
        switch state {
        case .off where fresh: return "The first start downloads Docker Engine and Linux packages, usually under a minute."
        case .off: return "Containers are stopped and their memory is free.\nImages and data are in place."
        case .starting: return "Usually it takes about a second. With many containers it takes longer."
        case .preparing:
            let ready = store.status?.prepared.map { " Already \(size($0))." } ?? ""
            return "Downloading Docker Engine and Linux packages, usually under a minute." + ready
        case .running where apart:
            return "Point the docker command of this Mac here. If there is none, it is downloaded from Docker, 110 MB. If Terminal cannot find it, one line is added to ~/.zshrc."
        case .running: return "Start something in a new Terminal window, and it will appear here."
        case .lost: return "The background process was killed. Turn geckon off and on again, the data is in place."
        case nil: return store.misplaced ? "Drag it to the Applications folder first, then open it there." : ""
        }
    }
}

struct CommandView: View {
    var text: String
    var note: String
    @Local private var copied = false

    var body: some View {
        HStack(spacing: 12) {
            Text(text).font(.system(size: 12, design: .monospaced)).textSelection(.enabled).fixedSize()
            Spacer(minLength: 16)
            Text(note).font(.system(size: 11)).foregroundStyle(Look.soft)
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
                copied = true
            } label: { Image(systemName: copied ? "checkmark" : "doc.on.doc").font(.system(size: 11)).frame(width: 16) }
            .buttonStyle(.borderless).accessibilityLabel("Copy \(text)")
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
        .frame(width: 500)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Look.card))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Look.line, lineWidth: 1))
    }
}
