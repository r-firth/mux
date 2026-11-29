//! Compile-time embedded PWA static assets served via a strict allowlist
//! (zero filesystem reads, zero path traversal surface).

/// A single static asset compiled into the binary.
#[derive(Clone, Copy, Debug)]
pub struct StaticAsset {
    pub content_type: &'static str,
    pub cache_control: &'static str,
    pub bytes: &'static [u8],
}

/// Look up an embedded PWA asset by exact normalized URL path.
#[must_use]
pub fn lookup(path: &str) -> Option<StaticAsset> {
    match path {
        "/" | "/index.html" => Some(StaticAsset {
            content_type: "text/html; charset=utf-8",
            cache_control: "no-cache",
            bytes: include_bytes!("../assets/index.html"),
        }),
        "/styles.css" => Some(StaticAsset {
            content_type: "text/css; charset=utf-8",
            cache_control: "no-cache",
            bytes: include_bytes!("../assets/styles.css"),
        }),
        "/app.js" => Some(StaticAsset {
            content_type: "application/javascript; charset=utf-8",
            cache_control: "no-cache",
            bytes: include_bytes!("../assets/app.js"),
        }),
        "/terminal.js" => Some(StaticAsset {
            content_type: "application/javascript; charset=utf-8",
            cache_control: "no-cache",
            bytes: include_bytes!("../assets/terminal.js"),
        }),
        "/sw.js" => Some(StaticAsset {
            content_type: "application/javascript; charset=utf-8",
            cache_control: "no-cache",
            bytes: include_bytes!("../assets/sw.js"),
        }),
        "/manifest.webmanifest" => Some(StaticAsset {
            content_type: "application/manifest+json; charset=utf-8",
            cache_control: "no-cache",
            bytes: include_bytes!("../assets/manifest.webmanifest"),
        }),
        "/icon.svg" => Some(StaticAsset {
            content_type: "image/svg+xml",
            cache_control: "public, max-age=86400",
            bytes: include_bytes!("../assets/icon.svg"),
        }),
        "/icon-192.png" => Some(StaticAsset {
            content_type: "image/png",
            cache_control: "public, max-age=86400",
            bytes: include_bytes!("../assets/icon-192.png"),
        }),
        "/icon-512.png" => Some(StaticAsset {
            content_type: "image/png",
            cache_control: "public, max-age=86400",
            bytes: include_bytes!("../assets/icon-512.png"),
        }),
        _ => None,
    }
}

/// All known embedded asset paths (useful for verification tests).
pub const ALL_PATHS: &[&str] = &[
    "/",
    "/index.html",
    "/styles.css",
    "/app.js",
    "/terminal.js",
    "/sw.js",
    "/manifest.webmanifest",
    "/icon.svg",
    "/icon-192.png",
    "/icon-512.png",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_embedded_assets_and_blocks_traversal() {
        for path in ALL_PATHS {
            let asset = lookup(path).expect("asset present");
            assert!(!asset.bytes.is_empty(), "{path} must be non-empty");
        }
        assert!(lookup("/../Cargo.toml").is_none());
        assert!(lookup("/../../etc/passwd").is_none());
        assert!(lookup("/assets/index.html").is_none());
        assert!(lookup("/nonexistent").is_none());
    }

    #[test]
    fn pwa_assets_contain_no_external_cdn_urls() {
        for path in [
            "/index.html",
            "/styles.css",
            "/app.js",
            "/terminal.js",
            "/sw.js",
            "/manifest.webmanifest",
        ] {
            let asset = lookup(path).expect("asset");
            let text = std::str::from_utf8(asset.bytes).expect("utf8");
            for forbidden in [
                "https://cdn",
                "http://cdn",
                "unpkg.com",
                "jsdelivr.net",
                "fonts.googleapis.com",
                "fonts.gstatic.com",
                "cdnjs.cloudflare.com",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "{path} must not reference external CDN {forbidden}"
                );
            }
        }
    }
}
