//! Instance port probe & DWM-safe browser / `--app=<url>` standalone window launcher (`CREATE_NO_WINDOW`).

use mingyue_core::util::{configure_no_window_std, which_bin};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Probe whether a running Mingyue Hub instance is already listening on `http://{host}:{port}`.
pub async fn probe_existing_instance(host: &str, port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(450))
        .no_proxy()
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    let url = format!("http://{host}:{port}/team/whoami");
    let Ok(resp) = client.get(&url).send().await else {
        return false;
    };
    resp.status().is_success()
        && resp
            .headers()
            .get("x-mingyue-api")
            .and_then(|v| v.to_str().ok())
            == Some("2")
}

/// Open `url` either as a frameless Chromium/Edge `--app=<url>` window (`app_mode = true`)
/// or in the user's default system browser, strictly setting `CREATE_NO_WINDOW` on Windows.
pub fn open_dashboard_window(url: &str, app_mode: bool) -> bool {
    if app_mode {
        if let Some(browser_exe) = find_app_mode_browser() {
            let mut cmd = Command::new(browser_exe);
            cmd.arg(format!("--app={url}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            configure_no_window_std(&mut cmd);
            if cmd.spawn().is_ok() {
                return true;
            }
        }
    }
    open_default_browser(url)
}

fn find_app_mode_browser() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        for env_key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
            if let Ok(base) = std::env::var(env_key) {
                let b = PathBuf::from(base);
                candidates.push(
                    b.join("Microsoft")
                        .join("Edge")
                        .join("Application")
                        .join("msedge.exe"),
                );
                candidates.push(
                    b.join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
                candidates.push(
                    b.join("Chromium")
                        .join("Application")
                        .join("chrome.exe"),
                );
            }
        }
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
    }

    for name in [
        "msedge",
        "microsoft-edge",
        "google-chrome",
        "chromium",
        "chromium-browser",
    ] {
        if let Some(p) = which_bin(name) {
            return Some(p);
        }
    }
    None
}

fn open_default_browser(url: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_no_window_std(&mut cmd);
        cmd.spawn().is_ok()
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        for opener in ["termux-open-url", "xdg-open"] {
            if let Some(bin) = which_bin(opener) {
                if Command::new(bin)
                    .arg(url)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok()
                {
                    return true;
                }
            }
        }
        false
    }
}
