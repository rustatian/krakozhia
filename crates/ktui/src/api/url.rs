pub use krakozhia_api::url::{DEFAULT_SERVER_URL, normalize_server_url, resolve_server_url};

use super::error::ApiError;

/// Resolves the Krakozhia HTTP/HTTPS server URL using CLI override, `KRAKOZHIA_URL`,
/// config file (ignoring legacy `token` and `grpc_url`), and the default fallback.
pub fn resolve_ktui_server_url(cli_override: Option<&str>) -> Result<String, ApiError> {
    let env_url = std::env::var("KRAKOZHIA_URL").ok();
    resolve_server_url(cli_override, env_url.as_deref(), None).map_err(ApiError::from)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn normalize_server_url_accepts_http_and_https_and_rejects_grpc() {
        let cases = [
            (
                "https default",
                "https://kb.lab.rustatian.me/",
                Some("https://kb.lab.rustatian.me"),
            ),
            (
                "http loopback with port",
                "http://127.0.0.1:8080/",
                Some("http://127.0.0.1:8080"),
            ),
            ("grpc rejected", "grpc://127.0.0.1:9090", None),
            ("grpcs rejected", "grpcs://kb.lab.rustatian.me", None),
            ("userinfo rejected", "https://user:pass@example.com", None),
            ("path rejected", "https://example.com/api", None),
        ];

        for (name, input, expected) in cases {
            let actual = normalize_server_url(input);
            match expected {
                Some(want) => {
                    let got = actual.unwrap_or_else(|err| panic!("case '{name}' failed: {err}"));
                    assert_eq!(got, want, "case '{name}'");
                }
                None => assert!(actual.is_err(), "case '{name}' expected err: {actual:?}"),
            }
        }
    }

    #[test]
    fn resolve_server_url_precedence_and_legacy_keys() {
        let tmp = TempDir::new().expect("create tempdir");
        let cfg = tmp.path().join("config.json");
        fs::write(
            &cfg,
            r#"{"url":"https://cfg.example.test/","token":"legacy","grpc_url":"grpc://127.0.0.1:9090"}"#,
        )
        .expect("write config");

        assert_eq!(
            resolve_server_url(
                Some("http://127.0.0.1:8081/"),
                Some("https://env.example.test"),
                Some(&cfg),
            )
            .expect("flag override"),
            "http://127.0.0.1:8081"
        );
        assert_eq!(
            resolve_server_url(Some("  "), Some("https://env.example.test/"), Some(&cfg))
                .expect("env override"),
            "https://env.example.test"
        );
        assert_eq!(
            resolve_server_url(None, None, Some(&cfg)).expect("config url"),
            "https://cfg.example.test"
        );

        let legacy_only = tmp.path().join("legacy.json");
        fs::write(
            &legacy_only,
            r#"{"token":"legacy","grpc_url":"grpc://127.0.0.1:9090"}"#,
        )
        .expect("write legacy config");
        assert_eq!(
            resolve_server_url(None, None, Some(&legacy_only)).expect("default fallback"),
            DEFAULT_SERVER_URL
        );
    }

    #[test]
    fn resolve_ktui_server_url_uses_cli_override_over_env() {
        let got = resolve_ktui_server_url(Some("https://override.example.test/"))
            .expect("override resolves");
        assert_eq!(got, "https://override.example.test");
    }
}
