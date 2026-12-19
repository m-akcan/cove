#!/usr/bin/env python3
"""Generate the brand logos the app draws on container and image tiles.

Usage: brand-logos.py <unpacked simple-icons package dir>

Get the package with:
    curl -fsSL https://registry.npmjs.org/simple-icons/-/simple-icons-<v>.tgz | tar -xz
which leaves it in ./package. Writes app/Sources/Cove/BrandLogos.swift and
packaging/licenses/Logos.txt. Only the logos listed in LOGOS are included.
Icons with a "custom" licence are skipped: their terms vary.
"""
import json
import os
import re
import sys

# image name word (as IconCatalog matches it) -> Simple Icons slug
LOGOS = {
    # databases
    "postgres": "postgresql", "postgresql": "postgresql", "postgis": "postgresql", "pgvector": "postgresql", "pg": "postgresql",
    "timescaledb": "timescale", "neon": "neon", "supabase": "supabase", "cockroach": "cockroachlabs", "cockroachdb": "cockroachlabs",
    "mysql": "mysql", "mariadb": "mariadb", "mongo": "mongodb", "mongodb": "mongodb",
    "clickhouse": "clickhouse", "cassandra": "apachecassandra", "scylla": "scylladb", "scylladb": "scylladb",
    "couchbase": "couchbase", "neo4j": "neo4j", "influxdb": "influxdb", "duckdb": "duckdb", "surrealdb": "surrealdb", "etcd": "etcd",
    # caches and storage
    "redis": "redis", "minio": "minio", "ceph": "ceph", "firebase": "firebase", "gcloud": "googlecloud",
    # web servers and proxies
    "nginx": "nginx", "httpd": "apache", "apache": "apache", "caddy": "caddy", "traefik": "traefikproxy", "haproxy": "haproxy",
    "envoy": "envoyproxy", "kong": "kong", "cloudflared": "cloudflare", "ngrok": "ngrok", "tailscale": "tailscale", "wireguard": "wireguard",
    # runtimes and frameworks
    "node": "nodedotjs", "nodejs": "nodedotjs", "deno": "deno", "bun": "bun", "python": "python", "jupyter": "jupyter", "notebook": "jupyter",
    "django": "django", "flask": "flask", "fastapi": "fastapi", "golang": "go", "go": "go", "rust": "rust", "ruby": "ruby", "rails": "rubyonrails",
    "openjdk": "openjdk", "java": "openjdk", "eclipse-temurin": "eclipseadoptium", "temurin": "eclipseadoptium", "maven": "apachemaven",
    "gradle": "gradle", "tomcat": "apachetomcat", "spring": "spring", "dotnet": "dotnet", "aspnet": "dotnet", "php": "php", "php-fpm": "php",
    "laravel": "laravel", "wordpress": "wordpress", "drupal": "drupal", "nextcloud": "nextcloud", "swift": "swift", "elixir": "elixir",
    "erlang": "erlang", "phoenix": "phoenixframework",
    # messaging
    "rabbitmq": "rabbitmq", "nats": "natsdotio", "pulsar": "apachepulsar", "celery": "celery", "kafka": "apachekafka",
    "mosquitto": "eclipsemosquitto", "mqtt": "mqtt",
    # search
    "elasticsearch": "elasticsearch", "opensearch": "opensearch", "meilisearch": "meilisearch", "solr": "apachesolr", "qdrant": "qdrant", "milvus": "milvus",
    # observability
    "grafana": "grafana", "kibana": "kibana", "metabase": "metabase", "superset": "apachesuperset", "redash": "redash",
    "prometheus": "prometheus", "victoriametrics": "victoriametrics", "thanos": "thanos", "jaeger": "jaeger", "otel": "opentelemetry",
    "opentelemetry-collector": "opentelemetry", "otelcol": "opentelemetry", "sentry": "sentry", "uptime-kuma": "uptimekuma",
    "netdata": "netdata", "fluentd": "fluentd", "fluent-bit": "fluentbit", "logstash": "logstash",
    # AI
    "ollama": "ollama",
    # base images
    "alpine": "alpinelinux", "ubuntu": "ubuntu", "debian": "debian", "centos": "centos", "rockylinux": "rockylinux",
    "almalinux": "almalinux", "archlinux": "archlinux", "opensuse": "opensuse",
    # Kubernetes
    "k3s": "k3s", "klipper": "k3s", "kube": "kubernetes", "kubernetes": "kubernetes", "kubectl": "kubernetes", "metrics-server": "kubernetes",
    "helm": "helm", "rancher": "rancher", "local-path-provisioner": "rancher", "argocd": "argo", "pihole": "pihole", "adguardhome": "adguard",
    # docs and tools
    "mkdocs-material": "materialformkdocs", "docusaurus": "docusaurus", "hugo": "hugo", "jekyll": "jekyll", "sphinx": "sphinx",
    "swagger-ui": "swagger", "outline": "outline", "bookstack": "bookstack",
    "authentik": "authentik", "authelia": "authelia", "ory": "ory", "kratos": "ory", "hydra": "ory", "vault": "vault",
    "vaultwarden": "vaultwarden", "bitwarden": "bitwarden",
    "jenkins": "jenkins", "gitea": "gitea", "forgejo": "forgejo", "gitlab": "gitlab", "gitlab-runner": "gitlab", "drone": "drone",
    "nexus": "sonatype", "verdaccio": "verdaccio", "artifactory": "jfrog",
    "n8n": "n8n", "airflow": "apacheairflow", "temporal": "temporal", "prefect": "prefect", "node-red": "nodered", "steamcmd": "steam",
    "adminer": "adminer", "phpmyadmin": "phpmyadmin", "dbeaver": "dbeaver", "cloudbeaver": "dbeaver",
    "portainer": "portainer", "homepage": "homepage", "selenium": "selenium", "puppeteer": "puppeteer", "chrome": "googlechrome",
    "firefox": "firefox", "jellyfin": "jellyfin", "plex": "plex", "emby": "emby", "immich": "immich",
    "homeassistant": "homeassistant", "home-assistant": "homeassistant", "esphome": "esphome", "zigbee2mqtt": "zigbee2mqtt",
}


NUM = re.compile(r"[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?")


def normalize(d):
    """Spell an SVG path out with separators. Simple Icons packs arc flags
    ("a.5.5 0 01.5.5"), which CoreSVG on macOS rejects."""
    out, i, cmd, argn = [], 0, None, 0
    arity = {"m": 2, "l": 2, "h": 1, "v": 1, "c": 6, "s": 4, "q": 4, "t": 2, "a": 7, "z": 0}
    while i < len(d):
        ch = d[i]
        if ch in " ,\t\n":
            i += 1
        elif ch.isalpha():
            cmd, argn = ch, 0
            out.append(ch)
            i += 1
        else:
            if cmd.lower() == "a" and argn % 7 in (3, 4):  # flags: one digit, no separator needed
                out.append(ch)
                i += 1
            else:
                m = NUM.match(d, i)
                assert m, (d[i:i + 20])
                out.append(m.group())
                i = m.end()
            argn += 1
    return " ".join(out)


def main():
    pkg = sys.argv[1]
    root = os.path.normpath(os.path.join(os.path.dirname(__file__), "..", ".."))
    meta = json.load(open(os.path.join(pkg, "package.json")))
    icons = {i["slug"]: i for i in json.load(open(os.path.join(pkg, "data", "simple-icons.json")))}

    used, skipped = {}, set()
    for slug in sorted(set(LOGOS.values())):
        info = icons.get(slug)
        if info is None or info.get("license", {}).get("type") == "custom":
            skipped.add(slug)
            continue
        svg = open(os.path.join(pkg, "icons", slug + ".svg")).read()
        paths = re.findall(r'<path d="([^"]+)"', svg)
        assert len(paths) == 1, slug
        used[slug] = (info, normalize(paths[0]))
    if skipped:
        print("skipped:", ", ".join(sorted(skipped)), file=sys.stderr)

    out = [
        "// Generated by app/scripts/brand-logos.py from Simple Icons "
        f"{meta['version']} (https://simpleicons.org). Do not edit.",
        "// The logos are trademarks of their owners and identify the software an",
        "// image runs; see Licenses/Logos.txt in the app.",
        "",
        "enum BrandLogos {",
        "    /// image name word -> Simple Icons slug",
        "    static let byWord: [String: String] = [",
    ]
    for word, slug in sorted(LOGOS.items()):
        if slug in used:
            out.append(f'        "{word}": "{slug}",')
    out += ["    ]", "", "    /// slug -> (brand colour, 24×24 SVG path)", "    static let icons: [String: (hex: UInt32, path: String)] = ["]
    for slug, (info, path) in sorted(used.items()):
        out.append(f'        "{slug}": (0x{info["hex"]}, "{path}"),')
    out += ["    ]", "}", ""]
    open(os.path.join(root, "app", "Sources", "Cove", "BrandLogos.swift"), "w").write("\n".join(out))

    lic = [
        "Brand logos on container and image tiles",
        "",
        f"From Simple Icons {meta['version']} (https://simpleicons.org), released under CC0 1.0,",
        "except where an icon lists its own licence below. Each logo is a trademark of",
        "its owner and is shown only to identify the software a container runs. Cove is",
        "not affiliated with or endorsed by any of them.",
        "",
    ]
    for slug, (info, _) in sorted(used.items()):
        l = info.get("license")
        line = f"{info['title']}: source {info['source']}"
        if l:
            line += f"; licence {l['type']}" + (f" ({l['url']})" if l.get("url") else "")
        if info.get("guidelines"):
            line += f"; guidelines {info['guidelines']}"
        lic.append(line)
    open(os.path.join(root, "packaging", "licenses", "Logos.txt"), "w").write("\n".join(lic) + "\n")
    print(f"{len(used)} logos, {sum(len(p) for _, p in used.values()) // 1024} KB of paths")


main()
