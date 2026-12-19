import AppKit
import SwiftUI

/// What a container or image tile shows: the project's logo in its brand
/// colour when there is one (BrandLogos.swift), else an SF Symbol, else a
/// monogram, on a tinted background.
struct IconArt: Equatable {
    var symbol: String?
    var monogram: String
    var color: Color
    /// a Simple Icons slug; wins over `symbol`
    var logo: String?
    /// draw the mark dark: the brand colour is too light for white
    var darkGlyph = false
}

/// Picks a tile for an image reference such as
/// `registry:5000/org/postgres:17@sha256:…`, falling back to hints (the
/// compose service, the container name) when the image says nothing useful.
enum IconCatalog {
    struct Entry {
        let keys: [String]
        let symbol: String
        let color: Color
        /// Role words (`api`, `web`, `db`) that only count when nothing
        /// more specific matched.
        var generic = false
    }

    private static func rgb(_ r: Double, _ g: Double, _ b: Double) -> Color { Color(red: r, green: g, blue: b) }

    static let entries: [Entry] = [
        // databases
        Entry(keys: ["postgres", "postgresql", "postgis", "timescaledb", "pgvector", "pg", "neon", "supabase", "cockroach", "cockroachdb", "yugabyte"],
              symbol: "cylinder.split.1x2.fill", color: rgb(0.22, 0.42, 0.68)),
        Entry(keys: ["mysql", "mariadb", "percona", "vitess"], symbol: "cylinder.split.1x2.fill", color: rgb(0.0, 0.46, 0.56)),
        Entry(keys: ["mssql", "sqlserver", "azure-sql-edge"], symbol: "cylinder.split.1x2.fill", color: rgb(0.71, 0.16, 0.18)),
        Entry(keys: ["mongo", "mongodb", "ferretdb"], symbol: "leaf.fill", color: rgb(0.19, 0.58, 0.31)),
        Entry(keys: ["clickhouse", "cassandra", "scylla", "scylladb", "couchdb", "couchbase", "neo4j", "influxdb", "questdb", "duckdb", "surrealdb", "etcd", "dynamodb"],
              symbol: "tablecells.fill", color: rgb(0.85, 0.55, 0.10)),
        // caches
        Entry(keys: ["redis", "valkey", "keydb", "dragonfly", "dragonflydb", "garnet", "memcached", "redict"], symbol: "bolt.fill", color: rgb(0.84, 0.20, 0.17)),
        // object storage and cloud emulators
        Entry(keys: ["minio", "seaweedfs", "garage", "ceph", "s3", "s3proxy"], symbol: "archivebox.fill", color: rgb(0.78, 0.17, 0.30)),
        Entry(keys: ["azurite", "localstack", "moto", "fake-gcs-server", "gcloud", "firebase"], symbol: "cloud.fill", color: rgb(0.0, 0.47, 0.83)),
        // web servers and proxies
        Entry(keys: ["nginx", "openresty", "httpd", "apache", "lighttpd"], symbol: "globe", color: rgb(0.0, 0.59, 0.35)),
        Entry(keys: ["caddy", "traefik", "haproxy", "envoy", "kong", "varnish", "squid", "nginx-proxy", "cloudflared", "ngrok", "tailscale", "wireguard"],
              symbol: "arrow.triangle.branch", color: rgb(0.13, 0.60, 0.65)),
        // language runtimes
        Entry(keys: ["node", "nodejs", "deno", "bun"], symbol: "hexagon.fill", color: rgb(0.33, 0.58, 0.26)),
        Entry(keys: ["python", "pypy", "jupyter", "notebook", "django", "flask", "fastapi"], symbol: "chevron.left.forwardslash.chevron.right", color: rgb(0.22, 0.45, 0.66)),
        Entry(keys: ["golang", "go"], symbol: "chevron.left.forwardslash.chevron.right", color: rgb(0.0, 0.60, 0.75)),
        Entry(keys: ["rust"], symbol: "gearshape.fill", color: rgb(0.66, 0.29, 0.15)),
        Entry(keys: ["ruby", "rails", "jruby"], symbol: "diamond.fill", color: rgb(0.80, 0.13, 0.13)),
        Entry(keys: ["openjdk", "java", "eclipse-temurin", "temurin", "amazoncorretto", "corretto", "maven", "gradle", "tomcat", "jetty", "spring"],
              symbol: "cup.and.saucer.fill", color: rgb(0.85, 0.45, 0.10)),
        Entry(keys: ["dotnet", "aspnet"], symbol: "chevron.left.forwardslash.chevron.right", color: rgb(0.40, 0.25, 0.70)),
        Entry(keys: ["php", "php-fpm", "composer", "laravel", "wordpress", "drupal", "nextcloud"], symbol: "doc.richtext.fill", color: rgb(0.43, 0.45, 0.70)),
        Entry(keys: ["swift"], symbol: "swift", color: rgb(0.95, 0.38, 0.20)),
        Entry(keys: ["elixir", "erlang", "phoenix"], symbol: "drop.fill", color: rgb(0.40, 0.24, 0.55)),
        // messaging
        Entry(keys: ["rabbitmq", "activemq", "artemis", "nats", "nsq", "pulsar", "zeromq", "celery", "sidekiq"], symbol: "tray.2.fill", color: rgb(0.95, 0.42, 0.0)),
        Entry(keys: ["kafka", "redpanda", "zookeeper", "kafka-ui", "debezium"], symbol: "point.3.connected.trianglepath.dotted", color: rgb(0.20, 0.20, 0.24)),
        Entry(keys: ["mosquitto", "emqx", "mqtt", "hivemq"], symbol: "antenna.radiowaves.left.and.right", color: rgb(0.25, 0.32, 0.60)),
        // search
        Entry(keys: ["elasticsearch", "opensearch", "meilisearch", "typesense", "solr", "manticore", "qdrant", "weaviate", "milvus", "chroma", "chromadb"],
              symbol: "magnifyingglass", color: rgb(0.90, 0.62, 0.0)),
        // observability
        Entry(keys: ["grafana", "kibana", "metabase", "superset", "redash"], symbol: "chart.xyaxis.line", color: rgb(0.95, 0.45, 0.15)),
        Entry(keys: ["prometheus", "alertmanager", "victoriametrics", "thanos", "mimir", "node-exporter", "cadvisor"], symbol: "flame.fill", color: rgb(0.90, 0.32, 0.17)),
        Entry(keys: ["loki", "promtail", "jaeger", "zipkin", "tempo", "otel", "opentelemetry-collector", "otelcol", "signoz", "sentry", "uptime-kuma", "netdata", "fluentd", "fluent-bit", "vector", "logstash"],
              symbol: "waveform.path.ecg", color: rgb(0.55, 0.30, 0.75)),
        // AI
        Entry(keys: ["ollama", "vllm", "localai", "llama", "llamacpp", "llama.cpp", "open-webui", "webui", "tgi", "text-generation-inference", "comfyui", "whisper"],
              symbol: "brain", color: rgb(0.35, 0.33, 0.85)),
        // base images
        Entry(keys: ["alpine"], symbol: "mountain.2.fill", color: rgb(0.05, 0.36, 0.55)),
        Entry(keys: ["ubuntu", "debian", "fedora", "centos", "rockylinux", "almalinux", "archlinux", "amazonlinux", "opensuse", "busybox", "distroless", "scratch", "wolfi", "chainguard"],
              symbol: "terminal.fill", color: rgb(0.36, 0.38, 0.42)),
        Entry(keys: ["hello-world"], symbol: "hand.wave.fill", color: rgb(0.0, 0.55, 0.85)),
        // Kubernetes plumbing
        Entry(keys: ["pause"], symbol: "pause.fill", color: rgb(0.45, 0.47, 0.50)),
        Entry(keys: ["coredns", "dnsmasq", "pihole", "adguardhome", "bind9", "unbound"], symbol: "network", color: rgb(0.20, 0.45, 0.85)),
        Entry(keys: ["k3s", "kube", "kubernetes", "klipper", "helm", "kubectl", "metrics-server", "local-path-provisioner", "kind", "rancher", "argocd", "flux"],
              symbol: "helm", color: rgb(0.20, 0.42, 0.85)),
        // tools and apps
        Entry(keys: ["mkdocs", "mkdocs-material", "docusaurus", "hugo", "jekyll", "sphinx", "swagger-ui", "redoc", "outline", "bookstack", "wiki"],
              symbol: "doc.text.fill", color: rgb(0.25, 0.32, 0.70)),
        Entry(keys: ["mailhog", "mailpit", "maildev", "smtp", "postfix", "mailcatcher", "greenmail"], symbol: "envelope.fill", color: rgb(0.20, 0.55, 0.80)),
        Entry(keys: ["keycloak", "authentik", "authelia", "dex", "zitadel", "ory", "kratos", "hydra", "oauth2-proxy", "logto"], symbol: "key.fill", color: rgb(0.80, 0.55, 0.0)),
        Entry(keys: ["vault", "openbao", "infisical", "bitwarden", "vaultwarden"], symbol: "lock.shield.fill", color: rgb(0.15, 0.15, 0.18)),
        Entry(keys: ["jenkins", "gitea", "forgejo", "gitlab", "gitlab-runner", "drone", "woodpecker", "act", "runner", "buildkit", "sonarqube"],
              symbol: "arrow.triangle.pull", color: rgb(0.85, 0.35, 0.20)),
        Entry(keys: ["registry", "distribution", "harbor", "zot", "nexus", "verdaccio", "artifactory"], symbol: "shippingbox.fill", color: rgb(0.05, 0.47, 0.80)),
        Entry(keys: ["n8n", "airflow", "temporal", "prefect", "dagster", "windmill", "node-red", "huginn"],
              symbol: "point.3.filled.connected.trianglepath.dotted", color: rgb(0.90, 0.30, 0.40)),
        Entry(keys: ["nakama", "minecraft", "steamcmd", "colyseus"], symbol: "gamecontroller.fill", color: rgb(0.40, 0.30, 0.80)),
        Entry(keys: ["adminer", "pgadmin", "pgadmin4", "phpmyadmin", "mongo-express", "redis-commander", "redisinsight", "dbeaver", "cloudbeaver"],
              symbol: "slider.horizontal.3", color: rgb(0.30, 0.50, 0.70)),
        Entry(keys: ["portainer", "dozzle", "watchtower", "homepage", "heimdall"], symbol: "square.grid.2x2.fill", color: rgb(0.10, 0.50, 0.70)),
        Entry(keys: ["selenium", "playwright", "puppeteer", "chrome", "chromium", "browserless", "firefox"], symbol: "safari.fill", color: rgb(0.10, 0.55, 0.85)),
        Entry(keys: ["jellyfin", "plex", "emby", "immich", "photoprism"], symbol: "play.rectangle.fill", color: rgb(0.55, 0.25, 0.70)),
        Entry(keys: ["homeassistant", "home-assistant", "zigbee2mqtt", "esphome"], symbol: "house.fill", color: rgb(0.10, 0.65, 0.90)),

        // roles, used when the image itself names nothing above
        Entry(keys: ["db", "database", "postgres-db", "sql", "store", "testdb"], symbol: "cylinder.split.1x2.fill", color: rgb(0.22, 0.42, 0.68), generic: true),
        Entry(keys: ["cache", "kv"], symbol: "bolt.fill", color: rgb(0.84, 0.20, 0.17), generic: true),
        Entry(keys: ["web", "www", "frontend", "front", "ui", "site", "static", "client", "dashboard", "admin"], symbol: "macwindow", color: rgb(0.12, 0.55, 0.85), generic: true),
        Entry(keys: ["api", "backend", "server", "service", "svc", "app", "gateway", "graphql", "rest", "grpc"], symbol: "server.rack", color: rgb(0.30, 0.38, 0.55), generic: true),
        Entry(keys: ["worker", "workers", "job", "jobs", "queue", "scheduler", "cron", "consumer", "tasks"], symbol: "gearshape.2.fill", color: rgb(0.50, 0.42, 0.35), generic: true),
        Entry(keys: ["proxy", "lb", "ingress", "edge", "router", "tunnel"], symbol: "arrow.triangle.branch", color: rgb(0.13, 0.60, 0.65), generic: true),
        Entry(keys: ["chat", "bot", "slack", "discord"], symbol: "bubble.left.and.bubble.right.fill", color: rgb(0.20, 0.60, 0.45), generic: true),
        Entry(keys: ["docs", "doc", "storybook"], symbol: "doc.text.fill", color: rgb(0.25, 0.32, 0.70), generic: true),
        Entry(keys: ["mail", "email"], symbol: "envelope.fill", color: rgb(0.20, 0.55, 0.80), generic: true),
        Entry(keys: ["auth", "sso", "login", "identity"], symbol: "key.fill", color: rgb(0.80, 0.55, 0.0), generic: true),
        Entry(keys: ["storage", "files", "uploads", "blob", "media", "assets"], symbol: "archivebox.fill", color: rgb(0.78, 0.17, 0.30), generic: true),
        Entry(keys: ["search"], symbol: "magnifyingglass", color: rgb(0.90, 0.62, 0.0), generic: true),
        Entry(keys: ["test", "tests", "e2e", "ci"], symbol: "checkmark.seal.fill", color: rgb(0.20, 0.60, 0.40), generic: true),
        Entry(keys: ["dev", "devcontainer", "sandbox", "shell", "toolbox"], symbol: "terminal.fill", color: rgb(0.36, 0.38, 0.42), generic: true),
        Entry(keys: ["ml", "ai", "llm", "model", "inference", "embeddings"], symbol: "brain", color: rgb(0.35, 0.33, 0.85), generic: true),
    ]

    private static let specific: [String: Entry] = index(entries.filter { !$0.generic })
    private static let roles: [String: Entry] = index(entries.filter(\.generic))

    private static func index(_ list: [Entry]) -> [String: Entry] {
        var d: [String: Entry] = [:]
        for e in list { for k in e.keys where d[k] == nil { d[k] = e } }
        return d
    }

    /// Memoized: rows re-render often and the answer never changes.
    @MainActor private static var cache: [String: IconArt] = [:]

    @MainActor
    static func art(image: String, hints: [String?] = []) -> IconArt {
        let hints = hints.compactMap { $0 }.filter { !$0.isEmpty }
        let key = ([image] + hints).joined(separator: "\u{1}")
        if let a = cache[key] { return a }
        let a = resolve(image: image, hints: hints)
        cache[key] = a
        return a
    }

    private static func resolve(image: String, hints: [String]) -> IconArt {
        let path = repositoryPath(image)
        // last path component first: `bitnami/postgresql` is postgres, `mssql/server` is SQL Server
        let imageWords = path.reversed().flatMap { comp in [comp] + words(comp) }
        let hintWords = hints.flatMap { [$0.lowercased()] + words($0.lowercased()) }
        // a project's logo or symbol from the image, then from the hints; role words last
        for (words, table, logos) in [(imageWords, specific, true), (hintWords, specific, true), (imageWords, roles, false), (hintWords, roles, false)] {
            for w in words {
                if logos, let slug = BrandLogos.byWord[w], let icon = BrandLogos.icons[slug] {
                    return logoArt(slug, hex: icon.hex, symbol: table[w]?.symbol)
                }
                if let e = table[w] { return IconArt(symbol: e.symbol, monogram: "", color: e.color) }
            }
        }
        guard let name = path.last ?? hints.first?.lowercased() else {
            return IconArt(symbol: "square.dashed", monogram: "", color: Color(white: 0.55))  // an untagged image
        }
        return IconArt(symbol: nil, monogram: monogram(name), color: fallbackColor(name))
    }

    static func logoTile(_ slug: String) -> IconArt {
        logoArt(slug, hex: BrandLogos.icons[slug]?.hex ?? 0x888888, symbol: nil)
    }

    private static func logoArt(_ slug: String, hex: UInt32, symbol: String?) -> IconArt {
        var r = Double(hex >> 16 & 0xFF) / 255, g = Double(hex >> 8 & 0xFF) / 255, b = Double(hex & 0xFF) / 255
        if r + g + b < 0.12 { (r, g, b) = (0.13, 0.13, 0.15) }  // pure black reads as a hole in dark mode
        let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b
        return IconArt(symbol: symbol, monogram: "", color: Color(red: r, green: g, blue: b), logo: slug, darkGlyph: luminance > 0.62)
    }

    /// `ghcr.io/org/app:1.2@sha256:…` → ["org", "app"]; empty for a bare image ID.
    static func repositoryPath(_ image: String) -> [String] {
        var s = image.lowercased()
        if let at = s.firstIndex(of: "@") { s = String(s[..<at]) }
        if s.hasPrefix("sha256:") || (s.count >= 12 && s.allSatisfy(\.isHexDigit)) { return [] }
        var comps = s.split(separator: "/").map(String.init)
        if comps.count > 1, let first = comps.first, first.contains(".") || first.contains(":") || first == "localhost" {
            comps.removeFirst()  // registry host
        }
        if let last = comps.last, let colon = last.lastIndex(of: ":") {
            comps[comps.count - 1] = String(last[..<colon])  // tag
        }
        if comps.first == "library" { comps.removeFirst() }
        return comps.filter { !$0.isEmpty }
    }

    private static func words(_ s: String) -> [String] {
        s.split(whereSeparator: { "-_./: ".contains($0) || $0.isNumber }).map(String.init)
    }

    private static func monogram(_ name: String) -> String {
        let parts = words(name).filter { $0.first?.isLetter == true }
        let letters = parts.prefix(2).compactMap(\.first)
        return letters.isEmpty ? "?" : String(letters).uppercased()
    }

    /// The same name gets the same colour on every launch (`hashValue` is
    /// seeded per process, so FNV-1a instead).
    private static func fallbackColor(_ name: String) -> Color {
        var h: UInt32 = 2_166_136_261
        for b in name.utf8 { h = (h ^ UInt32(b)) &* 16_777_619 }
        return Color(hue: Double(h % 360) / 360, saturation: 0.55, brightness: 0.72)
    }

    /// Symbol names that this macOS can't draw (a typo or a newer symbol
    /// renders blank without any error). Snapshot mode prints them.
    static func missingSymbols() -> [String] {
        Set(entries.map(\.symbol)).sorted().filter { NSImage(systemSymbolName: $0, accessibilityDescription: nil) == nil }
    }
}

extension Container {
    @MainActor var art: IconArt {
        IconCatalog.art(image: image, hints: [composeService, labels?["io.kubernetes.container.name"], name])
    }

    /// "healthy", "unhealthy" or "starting" when the image has a health check.
    var health: String? {
        if status.contains("(unhealthy)") { return "unhealthy" }
        if status.contains("(healthy)") { return "healthy" }
        if status.contains("(health: starting)") { return "starting" }
        return nil
    }

    /// The status line without the health note, which the UI shows on its own.
    var statusText: String {
        status.replacingOccurrences(of: #"\s*\((?:un)?healthy\)|\s*\(health: starting\)"#, with: "", options: .regularExpression)
    }

    var exitCode: Int? {
        guard state == "exited", let r = status.range(of: #"Exited \((\d+)\)"#, options: .regularExpression) else { return nil }
        return Int(status[r].filter(\.isNumber))
    }

    /// Exited with an error, not stopped: `docker stop` ends in 137/143 and Ctrl-C in 130.
    var failed: Bool {
        if state == "dead" { return true }
        guard let code = exitCode else { return false }
        return ![0, 130, 137, 143].contains(code)
    }
}

extension ImageSummary {
    /// `tag` skips `<none>:<none>`; a dangling image gets the untagged tile
    @MainActor var art: IconArt { IconCatalog.art(image: tag.hasPrefix("<") ? id : tag) }
}

/// A container's tile, with its state as a dot on the corner.
struct ContainerIcon: View {
    let art: IconArt
    var size: CGFloat = 30
    var dimmed = false
    /// nil hides the corner dot
    var badge: Color?
    var pulsing = false

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.28, style: .continuous)
                .fill(art.color.gradient)
            RoundedRectangle(cornerRadius: size * 0.28, style: .continuous)
                .strokeBorder(.white.opacity(0.18), lineWidth: 0.5)
            if let slug = art.logo, let mark = LogoImages.image(slug) {
                Image(nsImage: mark)
                    .renderingMode(.template)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: .fit)
                    .frame(width: size * 0.56, height: size * 0.56)
                    .foregroundStyle(art.darkGlyph ? Color.black.opacity(0.78) : .white)
            } else if let symbol = art.symbol {
                Image(systemName: symbol)
                    .font(.system(size: size * 0.46, weight: .semibold))
                    .symbolRenderingMode(.monochrome)
                    .foregroundStyle(.white)
            } else {
                Text(art.monogram)
                    .font(.system(size: size * (art.monogram.count > 1 ? 0.38 : 0.48), weight: .bold, design: .rounded))
                    .foregroundStyle(.white)
            }
        }
        .frame(width: size, height: size)
        .saturation(dimmed ? 0.1 : 1)
        .opacity(dimmed ? 0.6 : 1)
        .shadow(color: art.color.opacity(dimmed ? 0 : 0.25), radius: 2, y: 1)
        .overlay(alignment: .bottomTrailing) {
            if let badge {
                StatusDot(color: badge, pulsing: pulsing, size: max(8, size * 0.3))
                    .padding(1.5)
                    .background(Circle().fill(Color(nsColor: .windowBackgroundColor)))
                    .offset(x: size * 0.12, y: size * 0.12)
            }
        }
    }
}

/// Vector NSImages from the logo paths, made once per slug.
@MainActor
enum LogoImages {
    private static var cache: [String: NSImage] = [:]

    static func image(_ slug: String) -> NSImage? {
        if let i = cache[slug] { return i }
        guard let path = BrandLogos.icons[slug]?.path else { return nil }
        let svg = ##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" d="\##(path)"/></svg>"##
        guard let img = NSImage(data: Data(svg.utf8)) else { return nil }
        img.isTemplate = true
        cache[slug] = img
        return img
    }
}

/// The health check result as a small capsule.
struct HealthBadge: View {
    let health: String
    /// filled, white text: readable on a selected row too
    var solid = false

    var body: some View {
        let (symbol, color): (String, Color) = switch health {
        case "healthy": ("heart.fill", .running)
        case "unhealthy": ("exclamationmark.triangle.fill", .orange)
        default: ("hourglass", .secondary)
        }
        HStack(spacing: 3) {
            Image(systemName: symbol).font(.system(size: 8, weight: .bold))
            Text(health)
        }
        .font(.system(size: 10, weight: .semibold))
        .padding(.horizontal, 5)
        .padding(.vertical, 1)
        .background(solid ? color.opacity(0.9) : color.opacity(0.14), in: Capsule())
        .foregroundStyle(solid ? .white : color)
        .help("Health check: \(health)")
    }
}
