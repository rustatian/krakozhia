use gpui::{App, Task};

use crate::api::{ApiError, normalize_grpc_url};

const KEYCHAIN_ACCOUNT: &str = "api-token";

/// Derives the canonical macOS Keychain `kSecAttrServer` key for `grpc_url`.
pub(crate) fn keychain_service_url(grpc_url: &str) -> Result<String, ApiError> {
    let target = normalize_grpc_url(grpc_url)?;
    Ok(format!("krakozhia-desktop://{}", target.uri))
}

/// Reads the saved Bearer token for `grpc_url` from macOS Keychain via GPUI.
pub fn read_api_token(grpc_url: &str, cx: &App) -> Task<anyhow::Result<Option<String>>> {
    let service_url = match keychain_service_url(grpc_url) {
        Ok(url) => url,
        Err(err) => return Task::ready(Err(err.into())),
    };
    let read_task = cx.read_credentials(&service_url);
    cx.foreground_executor().spawn(async move {
        let Some((_, bytes)) = read_task.await? else {
            return Ok(None);
        };
        let token = String::from_utf8(bytes)?;
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        Ok(Some(trimmed.to_string()))
    })
}

/// Writes or updates the Bearer token for `grpc_url` in macOS Keychain via GPUI.
pub fn write_api_token(grpc_url: &str, token: &str, cx: &App) -> Task<anyhow::Result<()>> {
    let service_url = match keychain_service_url(grpc_url) {
        Ok(url) => url,
        Err(err) => return Task::ready(Err(err.into())),
    };
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Task::ready(Err(anyhow::anyhow!("api token cannot be empty")));
    }
    cx.write_credentials(&service_url, KEYCHAIN_ACCOUNT, trimmed.as_bytes())
}

/// Removes any saved Bearer token for `grpc_url` from macOS Keychain, treating absent items as success.
pub fn delete_api_token(grpc_url: &str, cx: &App) -> Task<anyhow::Result<()>> {
    let service_url = match keychain_service_url(grpc_url) {
        Ok(url) => url,
        Err(err) => return Task::ready(Err(err.into())),
    };
    let delete_task = cx.delete_credentials(&service_url);
    cx.foreground_executor().spawn(async move {
        match delete_task.await {
            Ok(()) => Ok(()),
            // Apple Security framework returns errSecItemNotFound (-25300) when no item exists.
            Err(err) if err.to_string().contains("-25300") => Ok(()),
            Err(err) => Err(err),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keychain_service_url_normalizes_per_endpoint_keys() {
        struct KeyCase {
            name: &'static str,
            input: &'static str,
            expected: Option<&'static str>,
        }

        let cases = [
            KeyCase {
                name: "grpcs explicit port",
                input: "grpcs://kb-grpc.lab.rustatian.me:9090",
                expected: Some("krakozhia-desktop://https://kb-grpc.lab.rustatian.me:9090"),
            },
            KeyCase {
                name: "https trailing slash matches canonical key",
                input: "https://kb-grpc.lab.rustatian.me:9090/",
                expected: Some("krakozhia-desktop://https://kb-grpc.lab.rustatian.me:9090"),
            },
            KeyCase {
                name: "bare remote host port 9090 matches canonical tls key",
                input: "kb-grpc.lab.rustatian.me:9090",
                expected: Some("krakozhia-desktop://https://kb-grpc.lab.rustatian.me:9090"),
            },
            KeyCase {
                name: "different endpoint produces distinct key",
                input: "grpcs://staging-grpc.lab.rustatian.me:9090",
                expected: Some("krakozhia-desktop://https://staging-grpc.lab.rustatian.me:9090"),
            },
            KeyCase {
                name: "localhost plaintext key",
                input: "localhost:9090",
                expected: Some("krakozhia-desktop://http://localhost:9090"),
            },
            KeyCase {
                name: "invalid url rejected",
                input: "grpcs://user:secret@host:9090",
                expected: None,
            },
        ];

        for case in cases {
            let actual = keychain_service_url(case.input);
            match case.expected {
                Some(want) => {
                    let got =
                        actual.unwrap_or_else(|err| panic!("case '{}' failed: {err}", case.name));
                    assert_eq!(got, want, "case '{}' mismatch", case.name);
                }
                None => {
                    let err = actual
                        .expect_err("expected invalid endpoint error")
                        .to_string();
                    assert!(!err.contains("secret"));
                }
            }
        }
    }
}
