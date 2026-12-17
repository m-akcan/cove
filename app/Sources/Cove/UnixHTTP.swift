import Foundation

/// Minimal HTTP/1.1 client over a unix-domain socket (URLSession can't reach
/// unix sockets). One connection per request; streaming responses are read
/// on a dedicated thread that blocks in read(2), so an idle stream costs no CPU.
final class UnixHTTP: @unchecked Sendable {
    let socketPath: String

    init(socketPath: String) {
        self.socketPath = socketPath
    }

    struct HTTPError: Error, LocalizedError {
        let status: Int
        let message: String
        var errorDescription: String? { message }
    }

    // MARK: request/response

    func request(_ method: String, _ path: String, json: Any? = nil, timeout: TimeInterval = 60) async throws -> Data {
        let body = try json.map { try JSONSerialization.data(withJSONObject: $0) }
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                do {
                    let fd = try self.connect(timeout: timeout)
                    defer { close(fd) }
                    try self.send(fd, method: method, path: path, body: body)
                    var reader = Reader(fd: fd)
                    let (status, headers) = try reader.readHead()
                    var out = Data()
                    try reader.readBody(headers: headers) { out.append($0) }
                    if status >= 300 {
                        let msg = (try? JSONSerialization.jsonObject(with: out) as? [String: Any])?["message"] as? String
                        throw HTTPError(status: status, message: msg ?? "HTTP \(status)")
                    }
                    cont.resume(returning: out)
                } catch {
                    cont.resume(throwing: error)
                }
            }
        }
    }

    func get<T: Decodable>(_ path: String, as type: T.Type) async throws -> T {
        let d = try await request("GET", path)
        return try JSONDecoder().decode(T.self, from: d)
    }

    // MARK: streaming

    final class Stream: @unchecked Sendable {
        fileprivate var fd: Int32 = -1
        private let lock = NSLock()
        private var cancelled = false
        func cancel() {
            lock.lock()
            cancelled = true
            if fd >= 0 { shutdown(fd, SHUT_RDWR) }
            lock.unlock()
        }
        /// Forget the fd before it is closed, so a late cancel() can't shut
        /// down an unrelated socket that reused the number.
        fileprivate func detach() {
            lock.lock()
            fd = -1
            lock.unlock()
        }
        fileprivate func attach(_ fd: Int32) -> Bool {
            lock.lock()
            defer { lock.unlock() }
            if cancelled { return false }
            self.fd = fd
            return true
        }
        var isCancelled: Bool {
            lock.lock()
            defer { lock.unlock() }
            return cancelled
        }
    }

    /// GET a streaming endpoint; `onData` gets decoded body bytes on a
    /// background thread, `onEnd` is called once when the stream ends.
    @discardableResult
    func stream(_ path: String, method: String = "GET", onData: @escaping @Sendable (Data) -> Void, onEnd: @escaping @Sendable (Error?) -> Void) -> Stream {
        let handle = Stream()
        let t = Thread {
            var endError: Error?
            do {
                let fd = try self.connect(timeout: 10)
                defer {
                    handle.detach()
                    close(fd)
                }
                guard handle.attach(fd) else { onEnd(nil); return }
                // streams stay open indefinitely: no receive timeout
                var tv = timeval(tv_sec: 0, tv_usec: 0)
                setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
                try self.send(fd, method: method, path: path, body: nil)
                var reader = Reader(fd: fd)
                let (status, headers) = try reader.readHead()
                if status >= 300 {
                    var out = Data()
                    try? reader.readBody(headers: headers) { out.append($0) }
                    let msg = (try? JSONSerialization.jsonObject(with: out) as? [String: Any])?["message"] as? String
                    throw HTTPError(status: status, message: msg ?? "HTTP \(status)")
                }
                try reader.readBody(headers: headers, onData)
            } catch {
                if !handle.isCancelled { endError = error }
            }
            onEnd(endError)
        }
        t.name = "cove-stream"
        t.qualityOfService = .utility
        t.stackSize = 256 * 1024
        t.start()
        return handle
    }

    /// POST that upgrades the connection to a raw two-way byte stream
    /// (docker exec/attach). Returns the socket and any bytes already read
    /// past the response head. The caller owns and closes the fd.
    func hijack(_ path: String, json: Any) throws -> (fd: Int32, early: Data) {
        let fd = try connect(timeout: 10)
        do {
            let body = try JSONSerialization.data(withJSONObject: json)
            var all = Data(("POST \(path) HTTP/1.1\r\nHost: docker\r\nUser-Agent: Cove\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n" +
                            "Content-Type: application/json\r\nContent-Length: \(body.count)\r\n\r\n").utf8)
            all.append(body)
            try all.withUnsafeBytes { p in
                var off = 0
                while off < p.count {
                    let n = write(fd, p.baseAddress! + off, p.count - off)
                    if n <= 0 { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
                    off += n
                }
            }
            var r = Reader(fd: fd)
            let (code, _) = try r.readHead()
            guard code == 101 || code == 200 else { throw HTTPError(status: code, message: "exec start failed") }
            // interactive from here on: no read timeout
            var tv = timeval(tv_sec: 0, tv_usec: 0)
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
            return (fd, r.buf)
        } catch {
            close(fd)
            throw error
        }
    }

    // MARK: plumbing

    private func connect(timeout: TimeInterval) throws -> Int32 {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        var tv = timeval(tv_sec: Int(timeout), tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(socketPath.utf8)
        guard bytes.count < MemoryLayout.size(ofValue: addr.sun_path) else {
            close(fd)
            throw POSIXError(.ENAMETOOLONG)
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { p in
            for (i, b) in bytes.enumerated() { p[i] = b }
        }
        let r = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        if r != 0 {
            let e = errno
            close(fd)
            throw POSIXError(.init(rawValue: e) ?? .ECONNREFUSED)
        }
        return fd
    }

    private func send(_ fd: Int32, method: String, path: String, body: Data?) throws {
        var head = "\(method) \(path) HTTP/1.1\r\nHost: docker\r\nUser-Agent: Cove\r\nConnection: close\r\n"
        if let body {
            head += "Content-Type: application/json\r\nContent-Length: \(body.count)\r\n"
        } else if method == "POST" {
            head += "Content-Length: 0\r\n"
        }
        head += "\r\n"
        var all = Data(head.utf8)
        if let body { all.append(body) }
        try all.withUnsafeBytes { p in
            var off = 0
            while off < p.count {
                let n = write(fd, p.baseAddress! + off, p.count - off)
                if n <= 0 { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
                off += n
            }
        }
    }

    private struct Reader {
        let fd: Int32
        var buf = Data()

        init(fd: Int32) { self.fd = fd }

        /// Read more bytes into `buf`; false at EOF.
        mutating func fill() throws -> Bool {
            var tmp = [UInt8](repeating: 0, count: 64 * 1024)
            let n = read(fd, &tmp, tmp.count)
            if n < 0 {
                if errno == EINTR { return true }
                throw POSIXError(.init(rawValue: errno) ?? .EIO)
            }
            if n == 0 { return false }
            buf.append(tmp, count: n)
            return true
        }

        mutating func readLine() throws -> String? {
            while true {
                if let r = buf.firstRange(of: Data([13, 10])) {
                    let line = String(decoding: buf[buf.startIndex..<r.lowerBound], as: UTF8.self)
                    buf.removeSubrange(buf.startIndex..<r.upperBound)
                    return line
                }
                if try !fill() { return nil }
            }
        }

        mutating func readHead() throws -> (Int, [String: String]) {
            guard let status = try readLine() else { throw POSIXError(.ECONNRESET) }
            let parts = status.split(separator: " ")
            let code = parts.count > 1 ? Int(parts[1]) ?? 0 : 0
            var headers: [String: String] = [:]
            while let line = try readLine(), !line.isEmpty {
                if let c = line.firstIndex(of: ":") {
                    headers[line[..<c].lowercased()] = line[line.index(after: c)...].trimmingCharacters(in: .whitespaces)
                }
            }
            return (code, headers)
        }

        mutating func readBody(headers: [String: String], _ onData: (Data) -> Void) throws {
            if headers["transfer-encoding"]?.lowercased().contains("chunked") == true {
                while let sizeLine = try readLine() {
                    let size = Int(sizeLine.split(separator: ";")[0], radix: 16) ?? 0
                    if size == 0 { return }
                    while buf.count < size + 2 {
                        if try !fill() { break }
                    }
                    let n = min(size, buf.count)
                    onData(Data(buf.prefix(n)))
                    buf.removeFirst(min(n + 2, buf.count))
                }
            } else if let len = headers["content-length"].flatMap(Int.init) {
                while buf.count < len {
                    if try !fill() { break }
                }
                onData(Data(buf.prefix(len)))
            } else {
                // read to EOF (also used for hijacked/raw streams)
                if !buf.isEmpty { onData(buf); buf.removeAll() }
                while try fill() {
                    onData(buf)
                    buf.removeAll(keepingCapacity: true)
                }
            }
        }
    }
}

/// Splits a byte stream into newline-delimited JSON objects.
struct LineSplitter {
    private var pending = Data()
    mutating func feed(_ d: Data, _ onLine: (Data) -> Void) {
        pending.append(d)
        while let i = pending.firstIndex(of: 10) {
            let line = pending[pending.startIndex..<i]
            if !line.isEmpty { onLine(Data(line)) }
            pending.removeSubrange(pending.startIndex...i)
        }
    }
}

/// Docker's multiplexed log stream (non-TTY containers): 8-byte frame
/// headers [stream, 0, 0, 0, size(be32)] followed by the payload.
struct LogDemuxer {
    let tty: Bool
    private var pending = Data()
    init(tty: Bool) { self.tty = tty }

    mutating func feed(_ d: Data, _ onFrame: (_ stderr: Bool, _ text: String) -> Void) {
        if tty {
            onFrame(false, String(decoding: d, as: UTF8.self))
            return
        }
        pending.append(d)
        while pending.count >= 8 {
            let h = [UInt8](pending.prefix(8))
            let size = Int(h[4]) << 24 | Int(h[5]) << 16 | Int(h[6]) << 8 | Int(h[7])
            guard pending.count >= 8 + size else { return }
            let payload = pending.subdata(in: pending.startIndex + 8 ..< pending.startIndex + 8 + size)
            onFrame(h[0] == 2, String(decoding: payload, as: UTF8.self))
            pending.removeFirst(8 + size)
        }
    }
}
