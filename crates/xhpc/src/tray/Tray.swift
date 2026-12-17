import AppKit
#if XHPC_APP
import Security
import UserNotifications
#endif

private struct Message: Decodable {
    var name: String?
    var url: URL?
    var login: Bool?
    var dtn: Int?
    var remote: String?
    var saveAs: String?
    var chinese: Bool?
    var confirmQuit: Int?
    var notification: String?
    var revision: Int?
}

private func reply(_ action: String, path: String? = nil) {
    var message = ["action": action]
    message["path"] = path
    send(message)
}

private func send(_ message: some Encodable) {
    do {
        var data = try JSONEncoder().encode(message)
        data.append(10)
        try FileHandle.standardOutput.write(contentsOf: data)
    } catch {
        exit(1)
    }
}

private final class TrayContent: NSView {
    private let login = ConnectionRow(title: "Login")
    private let dtn = ConnectionRow(title: "DTN")
    private let bell = NSButton()

    override var isFlipped: Bool { true }

    init(name: String, target: Tray) {
        super.init(frame: NSRect(x: 0, y: 0, width: 300, height: 178))

        let title = NSTextField(labelWithString: name)
        title.font = .systemFont(ofSize: 14, weight: .semibold)
        title.lineBreakMode = .byTruncatingTail
        title.frame = NSRect(x: 16, y: 13, width: 268, height: 18)
        addSubview(title)

        for y: CGFloat in [44, 130] {
            let line = NSBox()
            line.boxType = .separator
            line.frame = NSRect(x: 14, y: y, width: 272, height: 1)
            addSubview(line)
        }
        login.setFrameOrigin(NSPoint(x: 16, y: 51))
        dtn.setFrameOrigin(NSPoint(x: 16, y: 87))
        addSubview(login)
        addSubview(dtn)

        let dashboard = NSButton(title: "Open Dashboard", target: target, action: #selector(Tray.openDashboard))
        dashboard.image = NSImage(systemSymbolName: "rectangle.grid.2x2", accessibilityDescription: nil)
        dashboard.imagePosition = .imageLeading
        dashboard.frame = NSRect(x: 16, y: 138, width: 140, height: 32)
        bell.target = target
        bell.action = #selector(Tray.editNotifications)
        bell.frame = NSRect(x: 211, y: 138, width: 42, height: 32)
        let quit = NSButton(image: NSImage(systemSymbolName: "power", accessibilityDescription: nil)!,
                            target: target, action: #selector(Tray.quit))
        quit.frame = NSRect(x: 253, y: 138, width: 42, height: 32)
        quit.toolTip = "Quit \(name)"
        quit.setAccessibilityLabel(quit.toolTip)
        for button in [dashboard, bell, quit] {
            button.isBordered = false
            button.font = .systemFont(ofSize: 13, weight: .medium)
            button.symbolConfiguration = .init(pointSize: 15, weight: .regular)
            addSubview(button)
        }
        setNotifications(false)
    }

    required init?(coder: NSCoder) { fatalError() }

    func setNotifications(_ enabled: Bool) {
        bell.image = NSImage(systemSymbolName: enabled ? "bell.fill" : "bell", accessibilityDescription: nil)
        bell.imagePosition = .imageOnly
        bell.contentTintColor = enabled ? .controlAccentColor : .labelColor
        bell.toolTip = enabled ? "Notifications on" : "Notifications off"
        bell.setAccessibilityLabel(bell.toolTip)
    }

    func update(login connected: Bool, dtn count: Int) {
        login.update(connected ? "Connected" : nil)
        dtn.update(count == 0 ? nil : count == 1 ? "1 connection" : "\(count) connections")
    }

    func withBackdrop() -> NSView {
        // A borderless NSPanel's system shadow can outline the rectangular window.
        // Keep the effect clipped and cast its shadow from the rounded surface only.
        let radius: CGFloat = 20
        let frame = bounds.insetBy(dx: -StatusPanel.inset, dy: -StatusPanel.inset)
        let canvas = NSView(frame: NSRect(origin: .zero, size: frame.size))
        canvas.wantsLayer = true
        let surface = NSView(frame: bounds.offsetBy(dx: StatusPanel.inset, dy: StatusPanel.inset))
        surface.wantsLayer = true
        surface.layer?.cornerRadius = radius
        surface.layer?.cornerCurve = .continuous
        surface.layer?.masksToBounds = true
        let shadow = CALayer()
        shadow.frame = surface.frame
        shadow.shadowPath = CGPath(roundedRect: shadow.bounds, cornerWidth: radius, cornerHeight: radius, transform: nil)
        shadow.shadowOpacity = 0.22
        shadow.shadowRadius = 6
        shadow.shadowOffset = CGSize(width: 0, height: -2)
        canvas.layer?.addSublayer(shadow)
        canvas.addSubview(surface)
        surface.addSubview(backdrop(radius: radius))
        return canvas
    }

    private func backdrop(radius: CGFloat) -> NSView {
        #if compiler(>=6.2)
        if #available(macOS 26, *) {
            let glass = NSGlassEffectView(frame: bounds)
            glass.cornerRadius = radius
            glass.contentView = self
            return glass
        }
        #endif
        let backdrop = NSVisualEffectView(frame: bounds)
        backdrop.material = .popover
        backdrop.blendingMode = .behindWindow
        backdrop.state = .active
        backdrop.addSubview(self)
        return backdrop
    }
}

private final class ConnectionRow: NSView {
    private let icon = NSImageView(frame: NSRect(x: 0, y: 7, width: 22, height: 22))
    private let value = NSTextField(labelWithString: "")

    init(title: String) {
        super.init(frame: NSRect(x: 0, y: 0, width: 268, height: 36))
        icon.symbolConfiguration = .init(pointSize: 18, weight: .regular)
        icon.setAccessibilityElement(false)
        addSubview(icon)
        let label = NSTextField(labelWithString: title)
        label.font = .systemFont(ofSize: 14)
        label.frame = NSRect(x: 31, y: 9, width: 64, height: 18)
        addSubview(label)
        value.frame = NSRect(x: 98, y: 9, width: 170, height: 18)
        value.font = .monospacedDigitSystemFont(ofSize: 13, weight: .regular)
        value.alignment = .right
        addSubview(value)
        update(nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(_ status: String?) {
        let symbol = status == nil ? "minus.circle" : "checkmark.circle.fill"
        icon.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        icon.contentTintColor = status == nil ? .secondaryLabelColor : .systemGreen
        value.stringValue = status ?? "Disconnected"
        value.textColor = status == nil ? .secondaryLabelColor : .labelColor
    }
}

private final class StatusPanel: NSPanel {
    static let inset: CGFloat = 16

    override var canBecomeKey: Bool { true }

    override func mouseDown(with event: NSEvent) {
        if let bounds = contentView?.bounds.insetBy(dx: Self.inset, dy: Self.inset),
           !bounds.contains(event.locationInWindow) {
            orderOut(nil)
        } else {
            super.mouseDown(with: event)
        }
    }

    override func resignKey() {
        super.resignKey()
        orderOut(nil)
    }

    override func cancelOperation(_ sender: Any?) {
        orderOut(nil)
    }
}

#if XHPC_APP
private struct NotificationSettings: Encodable, Equatable {
    var ids: [String] = []
    var group: String?
    var transfers = false
    var quota = false

    @MainActor func edit() -> Self? {
        let alert = NSAlert()
        alert.messageText = "Notifications"
        alert.informativeText = "Track job starts, completions, failures and broken dependencies."
        let jobs = NSTextField(string: ids.joined(separator: ", "))
        jobs.placeholderString = "Job or array task IDs (e.g. 42, 43_1)"
        jobs.setAccessibilityLabel("Job IDs")
        let label = NSTextField(string: group ?? "")
        label.placeholderString = "Or a group name"
        label.setAccessibilityLabel("Group name")
        let completed = NSButton(checkboxWithTitle: "Transfer completions", target: nil, action: nil)
        completed.state = transfers ? .on : .off
        let low = NSButton(checkboxWithTitle: "Storage or file count at 90%", target: nil, action: nil)
        low.state = quota ? .on : .off
        let note = NSTextField(labelWithString: "Jobs checked every minute, quota every 15 minutes.\nNotifications stop when you quit.")
        note.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        note.textColor = .secondaryLabelColor
        note.maximumNumberOfLines = 2
        let fields = NSStackView(views: [jobs, label, completed, low, note])
        fields.orientation = .vertical
        fields.alignment = .leading
        fields.spacing = 10
        jobs.widthAnchor.constraint(equalToConstant: 340).isActive = true
        label.widthAnchor.constraint(equalTo: jobs.widthAnchor).isActive = true
        fields.setFrameSize(fields.fittingSize)
        alert.accessoryView = fields
        alert.addButton(withTitle: "Save")
        alert.addButton(withTitle: "Cancel")
        if self != Self() { alert.addButton(withTitle: "Turn Off All") }
        alert.window.initialFirstResponder = jobs
        while true {
            switch alert.runModal() {
            case .alertFirstButtonReturn:
                let ids = jobs.stringValue.split { $0 == "," || $0.isWhitespace }.map(String.init)
                let group = label.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
                guard (ids.isEmpty || group.isEmpty),
                      ids.allSatisfy({ $0.range(of: "^[0-9]+(_[0-9]+)?$", options: .regularExpression) != nil }),
                      group.rangeOfCharacter(from: .controlCharacters) == nil else {
                    alert.informativeText = "Enter job IDs separated by commas or spaces, or one group name. Leave both blank to skip job alerts."
                    continue
                }
                return Self(ids: ids, group: group.isEmpty ? nil : group,
                            transfers: completed.state == .on, quota: low.state == .on)
            case .alertThirdButtonReturn: return Self()
            default: return nil
            }
        }
    }
}

private struct Watch: Encodable {
    let action = "notifications"
    let settings: NotificationSettings
    let revision: Int
}

extension Tray: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                           willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        [.banner, .list]
    }
}
#endif

@MainActor
private final class Tray: NSObject {
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private let panel = StatusPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                                    backing: .buffered, defer: false)
    private var content: TrayContent?
    private var dashboardURL: URL?
    private var name = ""
    private var busy = false
    #if XHPC_APP
    private var settings = NotificationSettings()
    private var revision = 0

    private func apply(_ next: NotificationSettings) {
        guard settings != next else { return }
        settings = next
        content?.setNotifications(settings != NotificationSettings())
        revision += 1
        send(Watch(settings: settings, revision: revision))
    }

    private func deliver(_ body: String, revision: Int?) async {
        guard revision == self.revision, settings != NotificationSettings() else { return }
        let center = UNUserNotificationCenter.current()
        let permission = await center.notificationSettings()
        guard revision == self.revision else { return }
        guard permission.authorizationStatus != .denied else {
            apply(NotificationSettings())
            return
        }
        let content = UNMutableNotificationContent()
        content.title = name
        content.body = body
        let request = UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil)
        try? await center.add(request)
    }
    #endif

    private func configureNotifications() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        panel.orderOut(nil)
        NSApp.activate(ignoringOtherApps: true)
        let alert = NSAlert()
        alert.messageText = "Notifications unavailable"
        alert.informativeText = "Launch the signed XHPC app to use macOS notifications."
        #if XHPC_APP
        var code: SecCode?
        if Bundle.main.bundleURL.pathExtension == "app", Bundle.main.bundleIdentifier != nil,
           SecCodeCopySelf([], &code) == errSecSuccess, let code,
           SecCodeCheckValidity(code, [], nil) == errSecSuccess {
            guard let next = settings.edit() else { return }
            if next == NotificationSettings() {
                apply(next)
                return
            }
            let center = UNUserNotificationCenter.current()
            center.delegate = self
            if (try? await center.requestAuthorization(options: [.alert])) == true {
                apply(next)
                return
            }
            apply(NotificationSettings())
            alert.informativeText = "Allow notifications for this app in System Settings → Notifications, then try again."
        }
        #endif
        alert.runModal()
    }

    func receive(_ message: Message) {
        if let title = message.name, let url = message.url {
            name = title
            let button = item.button
            button?.target = self
            button?.action = #selector(toggle)
            button?.setAccessibilityLabel(title)
            button?.toolTip = title
            dashboardURL = url
            let view = TrayContent(name: title, target: self)
            content = view
            let canvas = view.withBackdrop()
            panel.setContentSize(canvas.frame.size)
            panel.contentView = canvas
            panel.isOpaque = false
            panel.backgroundColor = .clear
            panel.hasShadow = false
            panel.level = .popUpMenu
            panel.collectionBehavior = [.transient, .moveToActiveSpace, .fullScreenAuxiliary]
        } else if let login = message.login, let dtn = message.dtn {
            content?.update(login: login, dtn: dtn)
            let symbol = dtn > 0 ? "arrow.up.arrow.down.circle.fill" : login ? "terminal.fill" : "terminal"
            let image = NSImage(systemSymbolName: symbol, accessibilityDescription: name)
            image?.isTemplate = true
            item.button?.image = image
            item.button?.toolTip = "\(name)\nLogin  \(login ? "Connected" : "Disconnected")\nDTN  \(dtn)"
        } else if let count = message.confirmQuit {
            confirmQuit(count)
        } else if let remote = message.remote {
            chooseFile(remote: remote, saveAs: message.saveAs, chinese: message.chinese == true)
        }
        #if XHPC_APP
        if let body = message.notification {
            Task { await deliver(body, revision: message.revision) }
        }
        #endif
    }

    @objc private func toggle() {
        guard !busy, let button = item.button, let window = button.window,
              let screen = window.screen else { return }
        if panel.isVisible {
            panel.orderOut(nil)
            return
        }
        let anchor = window.convertToScreen(button.convert(button.bounds, to: nil))
        let frame = screen.visibleFrame
        let width = panel.frame.width
        let inset = StatusPanel.inset
        let x = min(max(anchor.midX - width / 2, frame.minX + 6 - inset), frame.maxX - width - 6 + inset)
        let top = min(frame.maxY, anchor.minY) - 4 + inset
        panel.setFrameTopLeftPoint(NSPoint(x: x.rounded(), y: top.rounded()))
        panel.makeKeyAndOrderFront(nil)
    }

    @objc fileprivate func editNotifications() {
        Task { await configureNotifications() }
    }

    @objc fileprivate func quit() {
        panel.orderOut(nil)
        reply("quit")
    }

    @objc fileprivate func openDashboard() {
        guard let url = dashboardURL else { return }
        panel.orderOut(nil)
        if !NSWorkspace.shared.open(url) {
            let alert = NSAlert()
            alert.messageText = "Could not open the dashboard"
            alert.informativeText = "Check your default browser and try again."
            alert.runModal()
        }
    }

    private func confirmQuit(_ count: Int) {
        busy = true
        defer { busy = false }
        let alert = NSAlert()
        alert.messageText = "Quit \(name)?"
        alert.informativeText = "Quitting interrupts active transfers, file saves and port forwarding (\(count) active)."
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Quit")
        if alert.runModal() == .alertSecondButtonReturn { reply("confirm_quit") }
    }

    private func chooseFile(remote: String, saveAs: String?, chinese: Bool) {
        guard !busy else { reply("selected"); return }
        busy = true
        var path: String?
        defer { busy = false; reply("selected", path: path) }
        self.panel.orderOut(nil)
        NSApp.activate(ignoringOtherApps: true)
        let panel: NSSavePanel
        if let filename = saveAs {
            panel = NSSavePanel()
            panel.nameFieldStringValue = filename
            panel.title = chinese ? "保存下载文件" : "Save downloaded file"
        } else {
            let picker = NSOpenPanel()
            picker.canChooseDirectories = false
            picker.allowsMultipleSelection = false
            picker.title = chinese ? "选择要上传的文件" : "Choose a file to upload"
            panel = picker
        }
        guard panel.runModal() == .OK, let local = panel.url?.path else { return }
        let download = saveAs != nil
        let alert = NSAlert()
        alert.messageText = download ? (chinese ? "确认下载文件？" : "Download file?") : (chinese ? "确认上传文件？" : "Upload file?")
        let warning = chinese ? "同名文件可能被替换。" : "An existing file may be replaced."
        alert.informativeText = "\(download ? remote : local)\n→ \(download ? local : remote)\n\n\(warning)"
        alert.addButton(withTitle: chinese ? "取消" : "Cancel")
        alert.addButton(withTitle: download ? (chinese ? "下载" : "Download") : (chinese ? "上传" : "Upload"))
        if alert.runModal() == .alertSecondButtonReturn { path = local }
    }
}

@main
private enum MenuBarApp {
    #if XHPC_APP
    @MainActor private static func launchDaemon() throws -> Process {
        let child = Process()
        child.executableURL = Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/xhpc")
        var args = [String]()
        if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--config" {
            args = ["--config", CommandLine.arguments[2]]
        }
        child.arguments = args + ["daemon", "run", "--tray-stdio"]
        let requests = Pipe(), events = Pipe()
        child.standardInput = requests
        child.standardOutput = events
        try child.run()
        // Keep the same line protocol as the standalone CLI's embedded tray.
        guard dup2(events.fileHandleForReading.fileDescriptor, STDIN_FILENO) >= 0,
              dup2(requests.fileHandleForWriting.fileDescriptor, STDOUT_FILENO) >= 0 else {
            child.terminate()
            throw POSIXError(.EIO)
        }
        return child
    }

    @MainActor private static func startupError() {
        let alert = NSAlert()
        alert.messageText = "XJTLU HPC could not start"
        alert.informativeText = "Check whether xhpc is already running and whether your configuration is valid."
        NSApp.activate(ignoringOtherApps: true)
        alert.runModal()
        exit(1)
    }
    #endif

    @MainActor static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        #if XHPC_APP
        let daemon: Process?
        if CommandLine.arguments.dropFirst() == ["--tray-stdio"] {
            daemon = nil
        } else {
            do { daemon = try launchDaemon() }
            catch { startupError(); return }
        }
        #endif
        let tray = Tray()
        DispatchQueue.global(qos: .userInitiated).async {
            while let line = readLine() {
                guard let message = try? JSONDecoder().decode(Message.self, from: Data(line.utf8)) else { exit(1) }
                DispatchQueue.main.async { tray.receive(message) }
            }
            #if XHPC_APP
            if let daemon {
                daemon.waitUntilExit()
                if daemon.terminationStatus != 0 {
                    DispatchQueue.main.async { startupError() }
                    return
                }
            }
            #endif
            exit(0)
        }
        app.run()
    }
}
