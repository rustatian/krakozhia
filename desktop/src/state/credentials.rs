use gpui::App;

/// Keychain server key (`kSecAttrServer`) for the Krakozhia API Bearer token.
pub const KEYCHAIN_SERVICE_URL: &str = "https://krakozhia.desktop/api-token";
/// Keychain account key (`kSecAttrAccount`) for the Krakozhia API Bearer token.
pub const KEYCHAIN_ACCOUNT: &str = "api-token";

/// Reads the saved Bearer token from macOS Keychain via GPUI.
pub async fn read_api_token(cx: &App) -> anyhow::Result<Option<String>> {
    let creds = cx.read_credentials(KEYCHAIN_SERVICE_URL).await?;
    let Some((_, bytes)) = creds else {
        return Ok(None);
    };
    let token = String::from_utf8(bytes)?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed.to_string()))
}

/// Writes or updates the Bearer token in macOS Keychain via GPUI.
pub async fn write_api_token(token: &str, cx: &App) -> anyhow::Result<()> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        anyhow::bail!("api token cannot be empty");
    }
    cx.write_credentials(KEYCHAIN_SERVICE_URL, KEYCHAIN_ACCOUNT, trimmed.as_bytes())
        .await
}

/// Removes any saved Bearer token from macOS Keychain, treating absent items as success.
pub async fn delete_api_token(cx: &App) -> anyhow::Result<()> {
    match cx.delete_credentials(KEYCHAIN_SERVICE_URL).await {
        Ok(()) => Ok(()),
        // Apple Security framework returns errSecItemNotFound (-25300) when no item exists.
        Err(err) if err.to_string().contains("-25300") => Ok(()),
        Err(err) => Err(err),
    }
}
