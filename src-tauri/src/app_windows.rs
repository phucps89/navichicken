//! The app's windows, built from `tauri.conf.json` (`create: false` there).
//!
//! They are built here rather than by Tauri so that debug builds on Windows
//! can hand the WebView2 runtime the browser arguments and user data folder
//! that E2E automation sets in the environment (see [`webview2_args`]).

use tauri::{App, WebviewWindowBuilder};

/// What wry passes to WebView2 when the app gives no arguments of its own:
/// arguments set by the app replace these, so they are repeated.
#[cfg_attr(not(all(windows, debug_assertions)), allow(dead_code))]
const WRY_DEFAULT_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";

/// Builds every window of the config.
pub fn create(app: &App) -> tauri::Result<()> {
    for config in &app.config().app.windows {
        let builder = WebviewWindowBuilder::from_config(app.handle(), config)?;
        #[cfg(all(windows, debug_assertions))]
        let builder = webview2_env(builder);
        builder.build()?;
    }
    Ok(())
}

/// Debug builds on Windows: msedgedriver (E2E, through tauri-driver) starts
/// the app with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` (among them
/// `--remote-debugging-port=0`) and `WEBVIEW2_USER_DATA_FOLDER`, then waits for
/// the `DevToolsActivePort` file in that folder. The WebView2 runtime should
/// append these to the app's own environment options, but on CI it ignores
/// them (the browser process starts with wry's arguments only), so the
/// driver never connects. They are passed through the options here.
#[cfg(all(windows, debug_assertions))]
fn webview2_env<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
    mut builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    let env_args = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").ok();
    if let Some(args) = webview2_args(env_args.as_deref()) {
        tracing::info!("WebView2 arguments taken from WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS");
        builder = builder.additional_browser_args(&args);
    }
    if let Some(dir) = std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").filter(|d| !d.is_empty()) {
        tracing::info!(dir = %std::path::Path::new(&dir).display(), "WebView2 user data folder taken from WEBVIEW2_USER_DATA_FOLDER");
        builder = builder.data_directory(dir.into());
    }
    builder
}

/// wry's default arguments followed by the environment's (`None` when the
/// environment gives none: wry's defaults then apply unchanged).
#[cfg_attr(not(all(windows, debug_assertions)), allow(dead_code))]
fn webview2_args(env_args: Option<&str>) -> Option<String> {
    let env_args = env_args.map(str::trim).filter(|a| !a.is_empty())?;
    Some(format!("{WRY_DEFAULT_ARGS} {env_args}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_arguments_follow_wry_defaults() {
        assert_eq!(
            webview2_args(Some(" --remote-debugging-port=0 --enable-automation ")).as_deref(),
            Some(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
                 --autoplay-policy=no-user-gesture-required --remote-debugging-port=0 --enable-automation"
            )
        );
    }

    #[test]
    fn no_environment_arguments_keep_wry_defaults() {
        assert_eq!(webview2_args(None), None);
        assert_eq!(webview2_args(Some("  ")), None);
    }
}
