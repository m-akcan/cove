import AppKit
import SwiftTerm
import SwiftUI

/// An interactive shell in a container, over the Docker exec API (no docker
/// CLI needed). Output arrives on a reader thread and is handed to the main
/// queue; keystrokes are written straight to the socket.
final class ExecSession: @unchecked Sendable {
    private let http: UnixHTTP
    private let lock = NSLock()
    private var fd: Int32 = -1
    private var execID = ""
    private var size = (cols: 80, rows: 24)

    init(http: UnixHTTP) { self.http = http }

    func start(container: String, cols: Int, rows: Int,
               onData: @escaping @MainActor (ArraySlice<UInt8>) -> Void,
               onEnd: @escaping @MainActor (String?) -> Void) {
        lock.withLock { size = (cols, rows) }
        Thread.detachNewThread { [self] in
            do {
                let created = try JSONSerialization.jsonObject(with: try syncRequest("POST", "/containers/\(container)/exec", json: [
                    "AttachStdin": true, "AttachStdout": true, "AttachStderr": true, "Tty": true,
                    "Env": ["TERM=xterm-256color", "COLUMNS=\(cols)", "LINES=\(rows)"],
                    "Cmd": ["/bin/sh", "-c", "command -v bash >/dev/null && exec bash -l || exec sh -l"],
                ])) as? [String: Any]
                guard let id = created?["Id"] as? String else { throw UnixHTTP.HTTPError(status: 0, message: "exec create failed") }
                let (sock, early) = try http.hijack("/exec/\(id)/start", json: ["Detach": false, "Tty": true])
                let latest = lock.withLock { () -> (cols: Int, rows: Int) in (fd, execID) = (sock, id); return size }
                resize(cols: latest.cols, rows: latest.rows)
                if !early.isEmpty {
                    let bytes = ArraySlice([UInt8](early))
                    DispatchQueue.main.async { onData(bytes) }
                }
                var buf = [UInt8](repeating: 0, count: 64 * 1024)
                while true {
                    let n = read(sock, &buf, buf.count)
                    if n < 0, errno == EINTR { continue }
                    if n <= 0 { break }
                    let chunk = ArraySlice(buf[0..<n])
                    DispatchQueue.main.async { onData(chunk) }
                }
                DispatchQueue.main.async { onEnd(nil) }
            } catch {
                let msg = error.localizedDescription
                DispatchQueue.main.async { onEnd(msg) }
            }
        }
    }

    func write(_ data: ArraySlice<UInt8>) {
        let sock = lock.withLock { fd }
        guard sock >= 0 else { return }
        data.withUnsafeBytes { p in
            var off = 0
            while off < p.count {
                let n = Darwin.write(sock, p.baseAddress! + off, p.count - off)
                if n <= 0 { return }
                off += n
            }
        }
    }

    func resize(cols: Int, rows: Int) {
        guard cols > 0, rows > 0 else { return }
        let id = lock.withLock { () -> String in size = (cols, rows); return execID }
        guard !id.isEmpty else { return }  // applied once the shell starts
        Task.detached { [http] in _ = try? await http.request("POST", "/exec/\(id)/resize?h=\(rows)&w=\(cols)") }
    }

    /// Docker keeps an exec'd process running after its connection closes,
    /// and has no API to stop it. The shell is a session leader in the VM, so
    /// hang up its whole session from there (as a terminal closing would).
    func close() {
        let (sock, id) = lock.withLock { () -> (Int32, String) in let s = (fd, execID); fd = -1; return s }
        if sock >= 0 {
            shutdown(sock, SHUT_RDWR)
            Darwin.close(sock)
        }
        guard !id.isEmpty else { return }
        Task.detached { [http] in
            guard let data = try? await http.request("GET", "/exec/\(id)/json"),
                  let info = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
                  info["Running"] as? Bool == true,
                  let pid = (info["Pid"] as? NSNumber)?.intValue, pid > 1 else { return }
            EngineControl.vmShell("pkill -HUP -s \(pid); sleep 1; pkill -KILL -s \(pid); true")
        }
    }

    private func syncRequest(_ method: String, _ path: String, json: Any) throws -> Data {
        let sem = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var result: Result<Data, Error> = .failure(POSIXError(.EIO))
        Task.detached { [http] in
            do { result = .success(try await http.request(method, path, json: json, timeout: 10)) } catch { result = .failure(error) }
            sem.signal()
        }
        sem.wait()
        return try result.get()
    }
}

/// SwiftUI host for a container shell.
struct ContainerTerminal: NSViewRepresentable {
    let containerID: String
    let http: UnixHTTP
    /// snapshot mode only: typed into the shell shortly after it starts
    nonisolated(unsafe) static var autoType: String?

    func makeCoordinator() -> Coordinator { Coordinator(session: ExecSession(http: http)) }

    func makeNSView(context: Context) -> TerminalView {
        let tv = TerminalView(frame: NSRect(x: 0, y: 0, width: 640, height: 400))
        tv.terminalDelegate = context.coordinator
        tv.font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
        let dark = NSApp.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        tv.nativeBackgroundColor = dark ? NSColor(white: 0.11, alpha: 1) : NSColor(white: 0.985, alpha: 1)
        tv.nativeForegroundColor = dark ? NSColor(white: 0.9, alpha: 1) : NSColor(white: 0.12, alpha: 1)
        // 80x24 until the view lays out: sizeChanged then resizes the shell
        context.coordinator.session.start(container: containerID, cols: 80, rows: 24, onData: { [weak tv] bytes in
            tv?.feed(byteArray: bytes)
            if Self.autoType != nil { print("terminal: \(String(decoding: bytes, as: UTF8.self).debugDescription.prefix(120))") }
        }, onEnd: { [weak tv] err in
            if Self.autoType != nil { print("terminal ended: \(err ?? "ok")") }
            let msg = err.map { "\r\n[could not start a shell: \($0)]\r\n" } ?? "\r\n[shell ended]\r\n"
            tv?.feed(text: msg)
        })
        DispatchQueue.main.async { tv.window?.makeFirstResponder(tv) }
        if let typed = Self.autoType {
            let session = context.coordinator.session
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { session.write(ArraySlice(Array(typed.utf8))) }
        }
        return tv
    }

    func updateNSView(_ nsView: TerminalView, context: Context) {}

    static func dismantleNSView(_ nsView: TerminalView, coordinator: Coordinator) {
        coordinator.session.close()
    }

    final class Coordinator: NSObject, TerminalViewDelegate {
        let session: ExecSession
        init(session: ExecSession) { self.session = session }

        func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) { session.resize(cols: newCols, rows: newRows) }
        func setTerminalTitle(source: TerminalView, title: String) {}
        func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
        func send(source: TerminalView, data: ArraySlice<UInt8>) { session.write(data) }
        func scrolled(source: TerminalView, position: Double) {}
        func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
        func clipboardCopy(source: TerminalView, content: Data) {
            if let s = String(data: content, encoding: .utf8) {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(s, forType: .string)
            }
        }
    }
}
