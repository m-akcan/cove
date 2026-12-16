import Foundation

enum CovePaths {
    static var home: URL {
        if let h = ProcessInfo.processInfo.environment["COVE_HOME"] { return URL(fileURLWithPath: h) }
        return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".cove")
    }
    static var runDir: URL { home.appendingPathComponent("run") }
    static var dockerSocket: URL { runDir.appendingPathComponent("docker.sock") }
    static var controlSocket: URL { runDir.appendingPathComponent("cove.sock") }
    static var logFile: URL { home.appendingPathComponent("logs/cove.log") }

    /// The engine binary: bundled helper, $COVE_BIN, or a dev build next to the repo.
    static var engineBinary: URL? {
        let fm = FileManager.default
        var candidates: [URL] = [Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/cove")]
        if let b = ProcessInfo.processInfo.environment["COVE_BIN"] { candidates.insert(URL(fileURLWithPath: b), at: 0) }
        if let exe = Bundle.main.executableURL?.resolvingSymlinksInPath() {
            // app/.build/<triple>/<config>/Cove -> <repo>/target/release/cove
            var u = exe
            for _ in 0..<8 {
                u.deleteLastPathComponent()
                candidates.append(u.appendingPathComponent("target/release/cove"))
            }
        }
        return candidates.first { fm.isExecutableFile(atPath: $0.path) }
    }
}

struct EngineStatus: Sendable, Equatable {
    var ready: Bool
    var bootMs: Int
    var uptime: Int
    var pid: Int
    var footprint: Int64
    var cpuSeconds: Double
    var returned: Int64
    var guestResident: Int64
    var guestRAM: Int64
    var ports: [String]
    var fastDisk = false
    /// off, downloading, starting, running, stopping or error
    var k8s = "off"
    var k8sError: String?
    var k8sWanted = false

    init(json: [String: Any]) {
        func i(_ k: String) -> Int64 { (json[k] as? NSNumber)?.int64Value ?? 0 }
        ready = json["ready"] as? Bool ?? false
        bootMs = Int(i("boot_ms"))
        uptime = Int(i("uptime_s"))
        pid = Int(i("pid"))
        footprint = i("footprint_bytes")
        cpuSeconds = (json["cpu_seconds"] as? NSNumber)?.doubleValue ?? 0
        returned = i("returned_bytes")
        guestResident = i("guest_resident_bytes")
        guestRAM = i("guest_ram_bytes")
        ports = json["ports"] as? [String] ?? []
        fastDisk = json["fast_disk"] as? Bool ?? false
        k8s = json["k8s"] as? String ?? "off"
        k8sError = json["k8s_error"] as? String
        k8sWanted = json["k8s_wanted"] as? Bool ?? false
    }

    init(ready: Bool, bootMs: Int, uptime: Int, pid: Int, footprint: Int64, cpuSeconds: Double, returned: Int64, guestResident: Int64, guestRAM: Int64, ports: [String]) {
        (self.ready, self.bootMs, self.uptime, self.pid, self.footprint, self.cpuSeconds) = (ready, bootMs, uptime, pid, footprint, cpuSeconds)
        (self.returned, self.guestResident, self.guestRAM, self.ports) = (returned, guestResident, guestRAM, ports)
    }
}

enum EngineControl {
    /// One line-oriented command on cove.sock (`status`, `reclaim`, `stop`).
    static func send(_ cmd: String, timeout: Int = 3) async -> [String: Any]? {
        await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .utility).async {
                cont.resume(returning: sendSync(cmd, timeout: timeout))
            }
        }
    }

    static func sendSync(_ cmd: String, timeout: Int) -> [String: Any]? {
        guard let out = lineRequest(CovePaths.controlSocket, cmd, timeout: timeout, untilNewline: true) else { return nil }
        return (try? JSONSerialization.jsonObject(with: out)) as? [String: Any]
    }

    /// Run a shell command in the VM itself (not in a container), like
    /// `cove exec`. Blocks until it finishes; returns its output.
    @discardableResult
    static func vmShell(_ cmd: String, timeout: Int = 10) -> String? {
        lineRequest(CovePaths.runDir.appendingPathComponent("exec.sock"), cmd, timeout: timeout, untilNewline: false)
            .map { String(decoding: $0, as: UTF8.self) }
    }

    private static func lineRequest(_ socketURL: URL, _ cmd: String, timeout: Int, untilNewline: Bool) -> Data? {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var tv = timeval(tv_sec: timeout, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let path = Array(socketURL.path.utf8)
        guard path.count < MemoryLayout.size(ofValue: addr.sun_path) else { return nil }
        withUnsafeMutableBytes(of: &addr.sun_path) { p in for (i, b) in path.enumerated() { p[i] = b } }
        let r = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
        }
        guard r == 0 else { return nil }
        let line = Array((cmd + "\n").utf8)
        guard write(fd, line, line.count) == line.count else { return nil }
        var out = Data()
        var buf = [UInt8](repeating: 0, count: 4096)
        while true {
            let n = read(fd, &buf, buf.count)
            if n <= 0 { break }
            out.append(buf, count: n)
            if untilNewline && buf[n - 1] == 10 { break }
        }
        return out
    }

    /// Run the engine CLI (`start`, `stop`) and wait for it to finish.
    static func run(_ args: [String]) async -> (ok: Bool, output: String) {
        guard let bin = CovePaths.engineBinary else {
            return (false, "Cove engine binary not found. Build it with `make` or reinstall Cove.app.")
        }
        return await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                let p = Process()
                p.executableURL = bin
                p.arguments = args
                let pipe = Pipe()
                p.standardOutput = pipe
                p.standardError = pipe
                do {
                    try p.run()
                } catch {
                    cont.resume(returning: (false, error.localizedDescription))
                    return
                }
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                cont.resume(returning: (p.terminationStatus == 0, String(decoding: data, as: UTF8.self)))
            }
        }
    }
}

/// Fires when ~/.cove/run changes (sockets appear/disappear as the engine
/// starts and stops) — no polling while nothing happens.
final class RunDirWatcher {
    private var source: DispatchSourceFileSystemObject?

    init(onChange: @escaping () -> Void) {
        let dir = CovePaths.runDir
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let fd = open(dir.path, O_EVTONLY)
        guard fd >= 0 else { return }
        let src = DispatchSource.makeFileSystemObjectSource(fileDescriptor: fd, eventMask: [.write, .delete, .rename], queue: .main)
        src.setEventHandler(handler: onChange)
        src.setCancelHandler { close(fd) }
        src.resume()
        source = src
    }

    deinit { source?.cancel() }
}
