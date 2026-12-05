// The environment of the user's login shell, for a nvright opened from the
// Finder or the Dock. Those apps get launchd's bare environment, without
// Homebrew on PATH or anything set in ~/.zprofile, config.fish or env.nu.
// Started from a terminal, nvright already has the right environment and this
// is empty.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static ENV: OnceLock<Vec<(String, String)>> = OnceLock::new();

// Long enough for a slow shell config, short enough not to look hung.
const TIMEOUT: Duration = Duration::from_secs(5);

// Starts reading the environment in the background, so the shell runs while the window opens.
pub fn prefetch() {
    if needed() {
        std::thread::spawn(get);
    }
}

// Variables to set on nvim. Waits for the shell the first time.
pub fn get() -> &'static [(String, String)] {
    ENV.get_or_init(|| {
        if !needed() {
            return Vec::new();
        }
        let start = Instant::now();
        let env = capture().unwrap_or_else(|err| {
            log::warn!("login shell environment: {err}");
            Vec::new()
        });
        log::info!(
            "login shell environment: {} variables in {:?}",
            env.len(),
            start.elapsed()
        );
        env
    })
}

// Set on nvright processes started by nvright, which already have the right environment.
pub const CHILD: &str = "NVRIGHT_CHILD";

static IS_CHILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Reads and removes the CHILD variable, so Neovim and its terminals don't
// inherit it. Call first thing in main, while there is a single thread.
pub fn take_child_flag() -> bool {
    let child = std::env::var_os(CHILD).is_some();
    if child {
        // SAFETY: no other thread is running yet.
        unsafe { std::env::remove_var(CHILD) };
    }
    IS_CHILD.store(child, std::sync::atomic::Ordering::Relaxed);
    child
}

// Only on macOS, when launchd started us (the Finder, the Dock, `open`).
fn needed() -> bool {
    #[cfg(target_os = "macos")]
    return std::os::unix::process::parent_id() == 1
        && !IS_CHILD.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(target_os = "macos"))]
    false
}

fn capture() -> Result<Vec<(String, String)>, String> {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| s.starts_with('/'))
        .unwrap_or_else(|| "/bin/zsh".to_string());
    // A command given by its path reads the same in sh, zsh, fish and nu.
    let mut child = Command::new(&shell)
        .args(["-l", "-c", "/usr/bin/env -0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{shell}: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => break,
            Some(status) => return Err(format!("{shell} -l: {status}")),
            None if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{shell} -l took over {TIMEOUT:?}"));
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    let out = reader.join().map_err(|_| "reader panicked")?;
    Ok(parse(&String::from_utf8_lossy(&out)))
}

// `env -0` output: NAME=value entries separated by NUL bytes.
fn parse(out: &str) -> Vec<(String, String)> {
    // Describe the shell that printed them, not nvim.
    const SKIP: &[&str] = &["_", "PWD", "OLDPWD", "SHLVL"];
    out.split('\0')
        .filter_map(|entry| entry.split_once('='))
        .filter(|(name, _)| !name.is_empty() && !SKIP.contains(name))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_output() {
        let out = "PATH=/opt/homebrew/bin:/usr/bin\0SHLVL=1\0MULTI=a\nb\0EQ=x=y\0_=/usr/bin/env\0";
        assert_eq!(
            parse(out),
            [
                ("PATH".to_string(), "/opt/homebrew/bin:/usr/bin".to_string()),
                ("MULTI".to_string(), "a\nb".to_string()),
                ("EQ".to_string(), "x=y".to_string()),
            ]
        );
    }

    #[test]
    fn empty_outside_the_finder() {
        if !needed() {
            assert!(get().is_empty());
        }
    }
}
