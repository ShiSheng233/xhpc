import AppKit
import SwiftUI

private struct Message: Decodable {
    var name: String?
    var url: URL?
    var login: Bool?
    var dtn: Int?
    var remote: String?
    var saveAs: String?
    var chinese: Bool?
    var confirmQuit: Int?
}

private func reply(_ action: String, path: String? = nil) {
    var message = ["action": action]
    message["path"] = path
    do {
        var data = try JSONEncoder().encode(message)
        data.append(10)
        try FileHandle.standardOutput.write(contentsOf: data)
    } catch {
        exit(1)
    }
}

private final class Connections: ObservableObject {
    @Published var login = false
    @Published var dtn = 0
}

private struct ConnectionRow: View {
    let symbol: String
    let title: String
    let online: Bool
    let value: String

    var body: some View {
        HStack(spacing: 9) {
            Image(systemName: symbol)
                .foregroundStyle(.secondary)
                .frame(width: 18)
            Text(title).fontWeight(.medium)
            Spacer(minLength: 8)
            HStack(spacing: 7) {
                Image(systemName: online ? "circle.fill" : "circle")
                    .font(.system(size: 7, weight: .bold))
                    .foregroundStyle(online ? Color.green : Color.secondary)
                Text(value).font(.system(size: 12)).monospacedDigit()
                    .foregroundStyle(online ? .primary : .secondary)
            }
            .frame(width: 112, alignment: .leading)
        }
        .frame(height: 34)
        .accessibilityElement(children: .combine)
    }
}

private struct Panel: View {
    let name: String
    @ObservedObject var state: Connections
    let dashboard: () -> Void
    let quit: () -> Void
    @State private var hoveringQuit = false

    var body: some View {
        VStack(spacing: 13) {
            HStack(spacing: 10) {
                Image(systemName: "server.rack")
                    .font(.system(size: 17, weight: .medium))
                    .foregroundStyle(.white)
                    .frame(width: 32, height: 32)
                    .background(Color.accentColor.gradient, in: RoundedRectangle(cornerRadius: 9))
                Text(name).font(.system(size: 15, weight: .semibold)).lineLimit(1)
                Spacer()
                Button(action: quit) {
                    Image(systemName: "power").font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(hoveringQuit ? Color.red : Color.secondary)
                        .frame(width: 26, height: 26)
                        .background(.secondary.opacity(hoveringQuit ? 0.16 : 0.08), in: Circle())
                }
                .buttonStyle(.plain)
                .help("Quit \(name)")
                .accessibilityLabel("Quit")
                .onHover { hoveringQuit = $0 }
            }
            VStack(spacing: 0) {
                ConnectionRow(symbol: "terminal", title: "Login", online: state.login,
                              value: state.login ? "Connected" : "Disconnected")
                Divider().padding(.leading, 27)
                ConnectionRow(symbol: "arrow.up.arrow.down", title: "DTN", online: state.dtn > 0,
                              value: state.dtn == 0 ? "Disconnected" : state.dtn == 1 ? "1 connection" : "\(state.dtn) connections")
            }
            .padding(.horizontal, 12).padding(.vertical, 3)
            .background(.background.opacity(0.56), in: RoundedRectangle(cornerRadius: 11))
            .overlay(RoundedRectangle(cornerRadius: 11).strokeBorder(.primary.opacity(0.08)))
            Button(action: dashboard) {
                HStack(spacing: 7) {
                    Image(systemName: "rectangle.grid.2x2")
                    Text("Open Dashboard").fontWeight(.medium)
                    Spacer()
                    Image(systemName: "arrow.up.right").font(.system(size: 11, weight: .semibold))
                }
                .padding(.horizontal, 5).frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent).controlSize(.large)
        }
        .padding(16).frame(width: 284)
    }
}

private final class StatusPanel: NSPanel {
    override var canBecomeKey: Bool { true }

    override func resignKey() {
        super.resignKey()
        orderOut(nil)
    }

    override func cancelOperation(_ sender: Any?) {
        orderOut(nil)
    }
}

@MainActor
private final class Tray: NSObject {
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private let panel = StatusPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                                    backing: .buffered, defer: false)
    private let state = Connections()
    private var name = ""
    private var busy = false

    func receive(_ message: Message) {
        if let title = message.name, let url = message.url {
            name = title
            let button = item.button
            button?.target = self
            button?.action = #selector(toggle)
            button?.setAccessibilityLabel(title)
            button?.toolTip = title
            let content = NSHostingView(rootView: Panel(
                name: title, state: state,
                dashboard: { [weak self] in self?.open(url) },
                quit: { [weak self] in self?.panel.orderOut(nil); reply("quit") }
            ))
            let backdrop = NSVisualEffectView(frame: NSRect(origin: .zero, size: content.fittingSize))
            backdrop.material = .popover
            backdrop.blendingMode = .behindWindow
            backdrop.state = .active
            backdrop.wantsLayer = true
            backdrop.layer?.cornerRadius = 18
            backdrop.layer?.cornerCurve = .continuous
            backdrop.layer?.masksToBounds = true
            content.frame = backdrop.bounds
            content.autoresizingMask = [.width, .height]
            backdrop.addSubview(content)
            panel.contentView = backdrop
            panel.setContentSize(content.fittingSize)
            panel.isOpaque = false
            panel.backgroundColor = .clear
            panel.hasShadow = true
            panel.level = .popUpMenu
            panel.collectionBehavior = [.transient, .moveToActiveSpace, .fullScreenAuxiliary]
        } else if let login = message.login, let dtn = message.dtn {
            state.login = login
            state.dtn = dtn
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
        let x = min(max(anchor.midX - width / 2, frame.minX + 6), frame.maxX - width - 6)
        let top = min(frame.maxY, anchor.minY) - 4
        panel.setFrameTopLeftPoint(NSPoint(x: x.rounded(), y: top.rounded()))
        panel.makeKeyAndOrderFront(nil)
    }

    private func open(_ url: URL) {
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
        alert.informativeText = "This interrupts \(count) active \(count == 1 ? "transfer" : "transfers"). You can resume later."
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
