import Foundation

// MARK: models (Docker Engine API, PascalCase keys)

struct PortBinding: Codable, Hashable, Sendable {
    var ip: String?
    var privatePort: Int
    var publicPort: Int?
    var type: String

    enum CodingKeys: String, CodingKey {
        case ip = "IP", privatePort = "PrivatePort", publicPort = "PublicPort", type = "Type"
    }
}

struct Container: Codable, Identifiable, Hashable, Sendable {
    var id: String
    var names: [String]
    var image: String
    var state: String
    var status: String
    var ports: [PortBinding]
    var labels: [String: String]?
    var created: Int64

    enum CodingKeys: String, CodingKey {
        case id = "Id", names = "Names", image = "Image", state = "State", status = "Status"
        case ports = "Ports", labels = "Labels", created = "Created"
    }

    var name: String {
        let n = names.first ?? String(id.prefix(12))
        return n.hasPrefix("/") ? String(n.dropFirst()) : n
    }
    var shortID: String { String(id.prefix(12)) }
    var isRunning: Bool { state == "running" }
    var composeProject: String? { labels?["com.docker.compose.project"] }
    var composeService: String? { labels?["com.docker.compose.service"] }
    /// Kubernetes pods run as Docker containers when Kubernetes is on.
    var kubeNamespace: String? { labels?["io.kubernetes.pod.namespace"] }
    var kubePod: String? { labels?["io.kubernetes.pod.name"] }
    /// a pod's network placeholder ("pause") container
    var isKubeSandbox: Bool { labels?["io.kubernetes.docker.type"] == "podsandbox" }
    /// list group: the compose project, or the pod's Kubernetes namespace
    var group: String? { composeProject ?? kubeNamespace.map { "Kubernetes: \($0)" } }
    var displayName: String { composeService ?? kubePod ?? name }

    /// Published host ports, de-duplicated across IPv4/IPv6 bindings.
    var publishedPorts: [PortBinding] {
        var seen = Set<String>()
        return ports.filter { p in
            guard let pub = p.publicPort else { return false }
            return seen.insert("\(pub)/\(p.type)").inserted
        }.sorted { ($0.publicPort ?? 0) < ($1.publicPort ?? 0) }
    }
}

struct ImageSummary: Codable, Identifiable, Hashable, Sendable {
    var id: String
    var repoTags: [String]?
    var size: Int64
    var created: Int64
    var containers: Int?

    enum CodingKeys: String, CodingKey {
        case id = "Id", repoTags = "RepoTags", size = "Size", created = "Created", containers = "Containers"
    }

    var tag: String {
        if let t = repoTags?.first(where: { $0 != "<none>:<none>" }) { return t }
        return "<untagged>"
    }
    var repository: String {
        let t = tag
        if let i = t.lastIndex(of: ":"), !t.hasPrefix("<") { return String(t[..<i]) }
        return t
    }
    var version: String {
        let t = tag
        if let i = t.lastIndex(of: ":"), !t.hasPrefix("<") { return String(t[t.index(after: i)...]) }
        return ""
    }
    var shortID: String { String(id.replacingOccurrences(of: "sha256:", with: "").prefix(12)) }
    /// Untagged images sort after every named one.
    var repositorySortKey: String { tag.hasPrefix("<") ? "\u{10FFFF}" : repository }
    var createdDate: Date { Date(timeIntervalSince1970: TimeInterval(created)) }
}

struct Volume: Codable, Identifiable, Hashable, Sendable {
    var name: String
    var driver: String
    var mountpoint: String
    var createdAt: String?
    var labels: [String: String]?

    enum CodingKeys: String, CodingKey {
        case name = "Name", driver = "Driver", mountpoint = "Mountpoint", createdAt = "CreatedAt", labels = "Labels"
    }
    var id: String { name }
    var composeProject: String? { labels?["com.docker.compose.project"] }
}

private struct VolumeList: Codable {
    var volumes: [Volume]?
    enum CodingKeys: String, CodingKey { case volumes = "Volumes" }
}

/// The parts of `GET /containers/{id}/json` the detail view shows.
struct ContainerDetails: Sendable {
    var command: String
    var env: [String]
    var mounts: [(source: String, destination: String, rw: Bool)]
    var tty: Bool
    var startedAt: Date?
    var restartPolicy: String
    var ipAddress: String?

    init(json: [String: Any]) {
        let config = json["Config"] as? [String: Any] ?? [:]
        let cmd = (config["Entrypoint"] as? [String] ?? []) + (config["Cmd"] as? [String] ?? [])
        command = cmd.joined(separator: " ")
        env = config["Env"] as? [String] ?? []
        tty = config["Tty"] as? Bool ?? false
        mounts = (json["Mounts"] as? [[String: Any]] ?? []).map {
            ($0["Source"] as? String ?? $0["Name"] as? String ?? "", $0["Destination"] as? String ?? "", $0["RW"] as? Bool ?? true)
        }
        let state = json["State"] as? [String: Any] ?? [:]
        startedAt = (state["StartedAt"] as? String).flatMap { ISO8601DateFormatter.docker.date(from: $0) }
        restartPolicy = ((json["HostConfig"] as? [String: Any])?["RestartPolicy"] as? [String: Any])?["Name"] as? String ?? "no"
        let nets = (json["NetworkSettings"] as? [String: Any])?["Networks"] as? [String: [String: Any]] ?? [:]
        ipAddress = nets.values.compactMap { $0["IPAddress"] as? String }.first { !$0.isEmpty }
    }
}

struct StatsSample: Sendable {
    var cpuPercent: Double
    var memUsage: Int64
    var memLimit: Int64
    var netRx: Int64
    var netTx: Int64

    /// One frame of `GET /containers/{id}/stats?stream=1`.
    init?(json: [String: Any]) {
        guard let cpu = json["cpu_stats"] as? [String: Any], let pre = json["precpu_stats"] as? [String: Any] else { return nil }
        func total(_ s: [String: Any]) -> Double { ((s["cpu_usage"] as? [String: Any])?["total_usage"] as? NSNumber)?.doubleValue ?? 0 }
        let sys = (cpu["system_cpu_usage"] as? NSNumber)?.doubleValue ?? 0
        let preSys = (pre["system_cpu_usage"] as? NSNumber)?.doubleValue ?? 0
        let cpus = (cpu["online_cpus"] as? NSNumber)?.doubleValue ?? 1
        let dCPU = total(cpu) - total(pre)
        let dSys = sys - preSys
        cpuPercent = dSys > 0 && dCPU > 0 ? dCPU / dSys * cpus * 100 : 0
        let mem = json["memory_stats"] as? [String: Any] ?? [:]
        let inactive = ((mem["stats"] as? [String: Any])?["inactive_file"] as? NSNumber)?.int64Value ?? 0
        memUsage = max(0, ((mem["usage"] as? NSNumber)?.int64Value ?? 0) - inactive)
        memLimit = (mem["limit"] as? NSNumber)?.int64Value ?? 0
        let nets = json["networks"] as? [String: [String: Any]] ?? [:]
        netRx = nets.values.reduce(0) { $0 + (($1["rx_bytes"] as? NSNumber)?.int64Value ?? 0) }
        netTx = nets.values.reduce(0) { $0 + (($1["tx_bytes"] as? NSNumber)?.int64Value ?? 0) }
    }

    init(cpuPercent: Double, memUsage: Int64, memLimit: Int64, netRx: Int64, netTx: Int64) {
        (self.cpuPercent, self.memUsage, self.memLimit, self.netRx, self.netTx) = (cpuPercent, memUsage, memLimit, netRx, netTx)
    }
}

extension ISO8601DateFormatter {
    nonisolated(unsafe) static let docker: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
}

// MARK: client

/// Talks to Cove's Docker socket only (never the user's default context).
final class DockerClient: @unchecked Sendable {
    let http: UnixHTTP

    init(socketPath: String) {
        http = UnixHTTP(socketPath: socketPath)
    }

    func ping() async -> Bool {
        (try? await http.request("GET", "/_ping", timeout: 2)) != nil
    }

    func containers() async throws -> [Container] {
        try await http.get("/containers/json?all=1", as: [Container].self)
    }

    func images() async throws -> [ImageSummary] {
        try await http.get("/images/json", as: [ImageSummary].self)
    }

    func volumes() async throws -> [Volume] {
        try await http.get("/volumes", as: VolumeList.self).volumes ?? []
    }

    func inspect(_ id: String) async throws -> ContainerDetails {
        let d = try await http.request("GET", "/containers/\(id)/json")
        return ContainerDetails(json: (try JSONSerialization.jsonObject(with: d) as? [String: Any]) ?? [:])
    }

    func start(_ id: String) async throws { _ = try await http.request("POST", "/containers/\(id)/start") }
    func stop(_ id: String) async throws { _ = try await http.request("POST", "/containers/\(id)/stop?t=5") }
    func restart(_ id: String) async throws { _ = try await http.request("POST", "/containers/\(id)/restart?t=5") }
    func removeContainer(_ id: String) async throws { _ = try await http.request("DELETE", "/containers/\(id)?force=1&v=0") }
    func removeImage(_ id: String) async throws { _ = try await http.request("DELETE", "/images/\(id)") }
    func removeVolume(_ name: String) async throws { _ = try await http.request("DELETE", "/volumes/\(name)") }

    /// Remove stopped containers, dangling images and unused volumes.
    func prune() async throws -> Int64 {
        var reclaimed: Int64 = 0
        for path in ["/containers/prune", "/images/prune", "/volumes/prune"] {
            let d = try await http.request("POST", path, timeout: 300)
            reclaimed += ((try? JSONSerialization.jsonObject(with: d) as? [String: Any])?["SpaceReclaimed"] as? NSNumber)?.int64Value ?? 0
        }
        return reclaimed
    }

    /// Container, image and volume events (`docker events`).
    func events(onEvent: @escaping @Sendable (String) -> Void, onEnd: @escaping @Sendable (Error?) -> Void) -> UnixHTTP.Stream {
        let filters = #"{"type":["container","image","volume"]}"#.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? ""
        let splitter = Locked(LineSplitter())
        return http.stream("/events?filters=\(filters)", onData: { d in
            splitter.with { s in
                s.feed(d) { line in
                    let obj = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any]
                    onEvent(obj?["Type"] as? String ?? "")
                }
            }
        }, onEnd: onEnd)
    }

    func logs(_ id: String, tty: Bool, tail: Int = 500, onText: @escaping @Sendable (Bool, String) -> Void, onEnd: @escaping @Sendable (Error?) -> Void) -> UnixHTTP.Stream {
        let demux = Locked(LogDemuxer(tty: tty))
        return http.stream("/containers/\(id)/logs?follow=1&stdout=1&stderr=1&tail=\(tail)", onData: { d in
            demux.with { $0.feed(d, onText) }
        }, onEnd: onEnd)
    }

    /// `docker pull`: progress lines go to `onProgress`; an error reported
    /// inside the stream (registry refused, no such tag) ends it as a failure.
    func pull(_ ref: ImageRef, platform: String?, onProgress: @escaping @Sendable ([String: Any]) -> Void,
              onEnd: @escaping @Sendable (Error?) -> Void) -> UnixHTTP.Stream {
        let q = { (s: String) in s.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? s }
        var path = "/images/create?fromImage=\(q(ref.repository))&tag=\(q(ref.tag))"
        if let platform { path += "&platform=\(q(platform))" }
        let splitter = Locked(LineSplitter())
        let failure = Locked<String?>(nil)
        return http.stream(path, method: "POST", onData: { d in
            splitter.with { s in
                s.feed(d) { line in
                    guard let obj = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any] else { return }
                    if let e = obj["error"] as? String { failure.with { $0 = e } }
                    onProgress(obj)
                }
            }
        }, onEnd: { err in
            if err == nil, let msg = failure.with({ $0 }) {
                onEnd(UnixHTTP.HTTPError(status: 0, message: msg))
            } else {
                onEnd(err)
            }
        })
    }

    func stats(_ id: String, onSample: @escaping @Sendable (StatsSample) -> Void, onEnd: @escaping @Sendable (Error?) -> Void) -> UnixHTTP.Stream {
        let splitter = Locked(LineSplitter())
        return http.stream("/containers/\(id)/stats?stream=1", onData: { d in
            splitter.with { s in
                s.feed(d) { line in
                    if let obj = (try? JSONSerialization.jsonObject(with: line)) as? [String: Any], let s = StatsSample(json: obj) {
                        onSample(s)
                    }
                }
            }
        }, onEnd: onEnd)
    }
}

/// An image reference split the way the Engine API wants it.
struct ImageRef: Equatable, Sendable {
    var repository: String
    /// a tag, or a digest (sha256:…)
    var tag: String

    /// "alpine", "alpine:3.20", "ghcr.io/org/app:1", "localhost:5000/x",
    /// "redis@sha256:…". nil for an empty or malformed reference.
    init?(_ s: String) {
        let s = s.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !s.isEmpty, !s.contains(" ") else { return nil }
        if let at = s.firstIndex(of: "@") {
            repository = String(s[..<at])
            tag = String(s[s.index(after: at)...])
        } else {
            let lastSlash = s.lastIndex(of: "/") ?? s.startIndex
            if let colon = s[lastSlash...].lastIndex(of: ":") {
                repository = String(s[..<colon])
                tag = String(s[s.index(after: colon)...])
            } else {
                repository = s
                tag = "latest"
            }
        }
        if repository.isEmpty || tag.isEmpty || repository.hasSuffix("/") { return nil }
    }
}

/// A value behind a lock, for state touched from stream threads.
final class Locked<T>: @unchecked Sendable {
    private var value: T
    private let lock = NSLock()
    init(_ v: T) { value = v }
    func with<R>(_ f: (inout T) -> R) -> R {
        lock.lock()
        defer { lock.unlock() }
        return f(&value)
    }
}
