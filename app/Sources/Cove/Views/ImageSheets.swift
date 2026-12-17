import AppKit
import SwiftUI

/// One `docker pull`, with its progress summed over the image's layers.
@MainActor
final class PullJob: ObservableObject {
    @Published private(set) var running = false
    @Published private(set) var line = ""
    @Published private(set) var fraction: Double?
    @Published private(set) var failure: String?
    @Published private(set) var finished = false

    private struct Layer { var status = ""; var current: Int64 = 0; var total: Int64 = 0 }
    private var layers: [String: Layer] = [:]
    private var order: [String] = []
    private var stream: UnixHTTP.Stream?
    /// a stopped pull also ends without an error; it must not count as done
    private var cancelled = false
    /// late callbacks from an earlier, stopped pull are ignored
    private var generation = 0

    func start(_ docker: DockerClient, _ ref: ImageRef, platform: String?) {
        (running, finished, failure, fraction, line) = (true, false, nil, nil, "Contacting the registry…")
        cancelled = false
        generation += 1
        let gen = generation
        layers = [:]
        order = []
        stream = docker.pull(ref, platform: platform, onProgress: { obj in
            let id = obj["id"] as? String
            let status = obj["status"] as? String ?? ""
            let detail = obj["progressDetail"] as? [String: Any]
            let current = (detail?["current"] as? NSNumber)?.int64Value
            let total = (detail?["total"] as? NSNumber)?.int64Value
            DispatchQueue.main.async {
                if self.generation == gen { self.update(id: id, status: status, current: current, total: total) }
            }
        }, onEnd: { err in
            DispatchQueue.main.async {
                guard self.generation == gen else { return }
                self.running = false
                self.stream = nil
                if self.cancelled {
                    self.line = "Stopped."
                } else if let err {
                    self.failure = err.localizedDescription
                } else if self.failure == nil {
                    self.finished = true
                    self.fraction = 1
                }
            }
        })
    }

    func cancel() {
        if running { cancelled = true }
        stream?.cancel()
        stream = nil
        running = false
    }

    private func update(id: String?, status: String, current: Int64?, total: Int64?) {
        // lines without a layer id: "Pulling from library/alpine", "Digest: …", "Status: …"
        guard let id, !status.hasPrefix("Pulling from") else {
            if status.hasPrefix("Status: ") { line = String(status.dropFirst(8)) }
            return
        }
        if layers[id] == nil { order.append(id) }
        var l = layers[id] ?? Layer()
        l.status = status
        if status == "Downloading", let current { l.current = current }
        if let total, total > 0, status == "Downloading" { l.total = total }
        if status == "Download complete" || status == "Pull complete" || status == "Already exists" {
            l.current = l.total
        }
        layers[id] = l
        let sized = layers.values.filter { $0.total > 0 }
        let have = sized.reduce(0) { $0 + $1.current }
        let want = sized.reduce(0) { $0 + $1.total }
        let done = layers.values.filter { ["Pull complete", "Already exists"].contains($0.status) }.count
        fraction = want > 0 ? Double(have) / Double(want) : nil
        line = want > 0
            ? "\(done) of \(layers.count) layers · \(Fmt.bytes(have)) of \(Fmt.bytes(want))"
            : "\(done) of \(layers.count) layers"
    }
}

struct PullSheet: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @StateObject private var job = PullJob()
    @ViewState private var text = ""
    @ViewState private var platform = "native"

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Pull an Image").font(.headline)
            TextField("Image", text: $text, prompt: Text("postgres:17, ghcr.io/org/app:1.2"))
                .textFieldStyle(.roundedBorder)
                .disabled(job.running)
                .onSubmit(pull)
            Picker("Platform", selection: $platform) {
                Text("Apple silicon (arm64)").tag("native")
                Text("Intel (amd64), emulated and slower").tag("linux/amd64")
            }
            .disabled(job.running)
            if job.running || job.finished || job.failure != nil {
                VStack(alignment: .leading, spacing: 6) {
                    if let f = job.fraction { ProgressView(value: f) } else if job.running { ProgressView().progressViewStyle(.linear) }
                    if let failure = job.failure {
                        Text(failure).foregroundStyle(.red).textSelection(.enabled)
                    } else {
                        Text(job.line).foregroundStyle(.secondary).monospacedDigit()
                    }
                }
                .font(.callout)
            }
            Text("Private images: run `docker login` once in Terminal, then pull with `docker pull`.")
                .font(.footnote).foregroundStyle(.tertiary)
            HStack {
                Spacer()
                Button(job.running ? "Stop" : (job.finished ? "Close" : "Cancel")) {
                    if job.running { job.cancel() } else { dismiss() }
                }
                .keyboardShortcut(.cancelAction)
                Button("Pull", action: pull)
                    .keyboardShortcut(.defaultAction)
                    .disabled(job.running || ImageRef(text) == nil)
            }
        }
        .padding(20)
        .frame(width: 460)
        .onDisappear { job.cancel() }
        .onChange(of: job.finished) { _, done in if done { model.refreshAll() } }
    }

    private func pull() {
        guard let ref = ImageRef(text), !job.running else { return }
        job.start(model.docker, ref, platform: platform == "native" ? nil : platform)
    }
}

struct BuildSheet: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @ViewState private var folder: URL?
    @ViewState private var tag = ""
    @ViewState private var problem: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Build an Image").font(.headline)
            HStack {
                Text(folder.map { $0.path.replacingOccurrences(of: NSHomeDirectory(), with: "~") } ?? "No folder chosen")
                    .foregroundStyle(folder == nil ? .tertiary : .primary)
                    .lineLimit(1).truncationMode(.middle)
                Spacer()
                Button("Choose Folder…", action: choose)
            }
            TextField("Tag", text: $tag, prompt: Text("myapp:dev"))
                .textFieldStyle(.roundedBorder)
                .onSubmit(build)
            if let problem { Text(problem).foregroundStyle(.red).font(.callout) }
            Text("The build runs `docker build` in Terminal, so you see its full output.")
                .font(.footnote).foregroundStyle(.tertiary)
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Build", action: build)
                    .keyboardShortcut(.defaultAction)
                    .disabled(folder == nil || !BuildSheet.validTag(tag))
            }
        }
        .padding(20)
        .frame(width: 460)
    }

    /// lowercase name[:tag], the characters docker accepts
    static func validTag(_ t: String) -> Bool {
        t.range(of: #"^[a-z0-9][a-z0-9._/-]*(:[A-Za-z0-9_][A-Za-z0-9._-]{0,127})?$"#, options: .regularExpression) != nil
    }

    private func choose() {
        let p = NSOpenPanel()
        p.canChooseDirectories = true
        p.canChooseFiles = false
        p.prompt = "Choose"
        p.message = "Choose the folder with the Dockerfile (the build context)."
        guard p.runModal() == .OK, let url = p.url else { return }
        folder = url
        problem = FileManager.default.fileExists(atPath: url.appendingPathComponent("Dockerfile").path)
            || FileManager.default.fileExists(atPath: url.appendingPathComponent("dockerfile").path)
            ? nil : "This folder has no Dockerfile."
        if tag.isEmpty {
            let name = url.lastPathComponent.lowercased().replacingOccurrences(of: #"[^a-z0-9._-]"#, with: "-", options: .regularExpression)
            tag = "\(name.isEmpty ? "image" : name):latest"
        }
    }

    private func build() {
        guard let folder, BuildSheet.validTag(tag) else { return }
        model.buildInTerminal(folder: folder, tag: tag)
        dismiss()
    }
}
