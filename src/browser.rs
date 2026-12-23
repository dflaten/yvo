use std::process::{Command, Stdio};

use anyhow::{Context, Result};

pub fn open_url(url: &str) -> Result<()> {
    open_url_with_launcher(default_browser_launcher(), url)
}

fn open_url_with_launcher(launcher: &str, url: &str) -> Result<()> {
    Command::new(launcher)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed to launch default browser via {launcher}"))?;
    Ok(())
}

fn default_browser_launcher() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    #[test]
    fn open_url_with_launcher_passes_the_url_to_the_launcher() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path().join("url.txt");
        let script = dir.path().join("browser.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\nprintf '%s' \"$1\" > \"{}\"\n", output.display()),
        )
        .expect("write script");
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod script");

        open_url_with_launcher(
            script.to_str().expect("script path"),
            "https://example.test/pull/42",
        )
        .expect("launch script");

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(contents) = std::fs::read_to_string(&output)
                && contents == "https://example.test/pull/42"
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "launcher did not write the expected URL"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn open_url_with_launcher_reports_spawn_failures() {
        let err =
            open_url_with_launcher("/definitely/not/a/browser-binary", "https://example.test")
                .expect_err("missing launcher should fail");
        assert!(err.to_string().contains("failed to launch default browser"));
        assert!(err.to_string().contains("/definitely/not/a/browser-binary"));
    }
}
