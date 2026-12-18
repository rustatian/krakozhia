use gpui::{App, Task};

/// Keychain server key (`kSecAttrServer`) for the Krakozhia API Bearer token.
pub const KEYCHAIN_SERVICE_URL: &str = "https://krakozhia.desktop/api-token";
/// Keychain account key (`kSecAttrAccount`) for the Krakozhia API Bearer token.
pub const KEYCHAIN_ACCOUNT: &str = "api-token";

/// Reads the saved Bearer token from macOS Keychain via GPUI.
pub fn read_api_token(cx: &App) -> Task<anyhow::Result<Option<String>>> {
    let read_task = cx.read_credentials(KEYCHAIN_SERVICE_URL);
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

/// Writes or updates the Bearer token in macOS Keychain via GPUI.
pub fn write_api_token(token: &str, cx: &App) -> Task<anyhow::Result<()>> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Task::ready(Err(anyhow::anyhow!("api token cannot be empty")));
    }
    cx.write_credentials(KEYCHAIN_SERVICE_URL, KEYCHAIN_ACCOUNT, trimmed.as_bytes())
}

/// Removes any saved Bearer token from macOS Keychain, treating absent items as success.
pub fn delete_api_token(cx: &App) -> Task<anyhow::Result<()>> {
    let delete_task = cx.delete_credentials(KEYCHAIN_SERVICE_URL);
    cx.foreground_executor().spawn(async move {
        match delete_task.await {
            Ok(()) => Ok(()),
            // Apple Security framework returns errSecItemNotFound (-25300) when no item exists.
            Err(err) if err.to_string().contains("-25300") => Ok(()),
            Err(err) => Err(err),
        }
    })
}
