//! The Rust side of `src/main/navigationGuard.js`. The `window.api` bridge
//! hands vault, SSH and SFTP access to whatever page the window shows, so the
//! window is pinned to the app's own renderer: a dropped link or a stray
//! `location =` must never load anything else in it.

use url::Url;

/// Where the bundled renderer is served from: `tauri://localhost` on macOS
/// and Linux, `http(s)://tauri.localhost` on Windows.
const BUNDLED_ORIGINS: [&str; 3] = [
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

/// The origins the window may show. A dev build shows the Vite server and
/// nothing else; a release build shows the bundled renderer and nothing else.
pub fn allowed_origins(dev_url: Option<&Url>) -> Vec<Url> {
    match dev_url {
        Some(url) => vec![url.clone()],
        None => BUNDLED_ORIGINS
            .iter()
            .filter_map(|origin| Url::parse(origin).ok())
            .collect(),
    }
}

/// True when `candidate` lives on one of `allowed`. Compared by hand because
/// `Url::origin` makes every custom scheme (`tauri:`) an opaque origin that
/// equals nothing, itself included.
pub fn is_allowed(candidate: &Url, allowed: &[Url]) -> bool {
    allowed.iter().any(|app| same_origin(candidate, app))
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().is_some()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn release_build_allows_the_bundled_renderer() {
        let allowed = allowed_origins(None);
        assert!(is_allowed(&url("tauri://localhost/index.html"), &allowed));
        assert!(is_allowed(
            &url("tauri://localhost/index.html#/hosts?x=1"),
            &allowed
        ));
        assert!(is_allowed(
            &url("http://tauri.localhost/index.html"),
            &allowed
        ));
    }

    #[test]
    fn release_build_refuses_everything_else() {
        let allowed = allowed_origins(None);
        for target in [
            "https://example.com/",
            "http://localhost:5173/",
            "file:///etc/passwd",
            "tauri://evil/index.html",
            "http://tauri.localhost.example.com/",
            "about:blank",
            "data:text/html,hi",
            "javascript:alert(1)",
        ] {
            assert!(!is_allowed(&url(target), &allowed), "{target} was allowed");
        }
    }

    #[test]
    fn dev_build_allows_only_the_dev_server() {
        let dev = url("http://localhost:5173");
        let allowed = allowed_origins(Some(&dev));
        assert!(is_allowed(
            &url("http://localhost:5173/src/main.jsx"),
            &allowed
        ));
        assert!(!is_allowed(&url("http://localhost:5174/"), &allowed));
        assert!(!is_allowed(&url("https://localhost:5173/"), &allowed));
        assert!(!is_allowed(&url("http://127.0.0.1:5173/"), &allowed));
        assert!(!is_allowed(&url("tauri://localhost/index.html"), &allowed));
    }

    #[test]
    fn default_ports_compare_equal() {
        let allowed = vec![url("http://tauri.localhost")];
        assert!(is_allowed(&url("http://tauri.localhost:80/x"), &allowed));
        assert!(!is_allowed(&url("http://tauri.localhost:8080/x"), &allowed));
    }
}
