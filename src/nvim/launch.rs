use std::process::Stdio;

use tokio::process::Command;

use crate::config::NvimLaunch;

pub fn command(launch: &NvimLaunch) -> Command {
    let cmd = if cfg!(windows) && !launch.no_wsl {
        wsl_command(launch)
    } else {
        native_command(launch)
    };
    finish(cmd)
}

fn wsl_command(launch: &NvimLaunch) -> Command {
    let mut cmd = Command::new(&launch.wsl);
    if let Some(distro) = &launch.distro {
        cmd.args(["-d", distro]);
    }
    if let Some(cwd) = &launch.cwd {
        cmd.args(["--cd", cwd]);
    }
    cmd.arg("-e").arg(program(launch, launch.shell.as_deref()));
    nvim_args(&mut cmd, launch, launch.shell.is_some());
    cmd
}

fn native_command(launch: &NvimLaunch) -> Command {
    let shell = native_shell(launch);
    let mut cmd = Command::new(program(launch, shell.as_deref()));
    nvim_args(&mut cmd, launch, shell.is_some());
    if let Some(cwd) = &launch.cwd {
        cmd.current_dir(cwd);
    }
    cmd
}

fn program<'a>(launch: &'a NvimLaunch, shell: Option<&'a str>) -> &'a str {
    shell.unwrap_or(&launch.nvim)
}

// The shell nvim starts from when it runs on this machine. Apps opened from
// the Finder or the Dock get a bare PATH without Homebrew, so on macOS nvim
// goes through the user's login shell unless another one is configured.
fn native_shell(launch: &NvimLaunch) -> Option<String> {
    if launch.shell.is_some() || !cfg!(target_os = "macos") {
        return launch.shell.clone();
    }
    Some(login_shell(std::env::var("SHELL").ok()))
}

// The command line below is POSIX sh, so shells like fish or nu fall back to zsh.
fn login_shell(shell: Option<String>) -> String {
    const POSIX: &[&str] = &["sh", "bash", "zsh", "ksh", "dash"];
    shell
        .filter(|s| {
            let name = s.rsplit('/').next().unwrap_or_default();
            s.starts_with('/') && POSIX.contains(&name)
        })
        .unwrap_or_else(|| "/bin/zsh".to_string())
}

fn nvim_args(cmd: &mut Command, launch: &NvimLaunch, through_shell: bool) {
    if through_shell {
        cmd.args(["-lc", r#"exec "$0" --embed "$@""#])
            .arg(&launch.nvim);
    } else {
        cmd.arg("--embed");
    }
    cmd.args(["--cmd", GUI_SETUP]);
    if cfg!(target_os = "macos") {
        cmd.args(["--cmd", MAC_KEYS]);
    }
    cmd.args(&launch.args);
}

const GUI_SETUP: &str = "let g:nvright = 1 | set title";

// Cmd shortcuts Mac users expect. Set before the user's config, which can
// remap them. Cmd+V is handled by the GUI so it pastes images too.
const MAC_KEYS: &str = "lua local m = vim.keymap.set; \
m('x', '<D-c>', '\"+y', { desc = 'Copy' }); \
m('x', '<D-x>', '\"+d', { desc = 'Cut' }); \
m('n', '<D-a>', 'ggVG', { desc = 'Select all' }); \
m({ 'n', 'i', 'x' }, '<D-s>', '<Cmd>update<CR>', { desc = 'Save' }); \
m({ 'n', 'i' }, '<D-z>', '<Cmd>undo<CR>', { desc = 'Undo' }); \
m({ 'n', 'i' }, '<D-Z>', '<Cmd>redo<CR>', { desc = 'Redo' })";

const BRIDGE: &str = "local uv = vim.uv; os.remove(arg[0]); \
local s, i, o = uv.new_pipe(false), uv.new_pipe(false), uv.new_pipe(false); \
i:open(0); o:open(1); local done = false; \
s:connect(arg[1], function(err) \
if err then io.stderr:write('connect: ' .. err .. '\\n'); done = true; return end; \
s:read_start(function(_, d) if d then o:write(d) else done = true end end); \
i:read_start(function(_, d) if d then s:write(d) else done = true end end) end); \
while not done do vim.wait(1000, function() return done end) end";

const BRIDGE_SH: &str =
    r#"f=$(mktemp) && printf %s "$0" > "$f" && exec "$1" --clean --headless -l "$f" "$2""#;

pub fn bridge_command(launch: &NvimLaunch, addr: &str) -> Option<Command> {
    let mut cmd = if cfg!(windows) && !launch.no_wsl {
        let mut cmd = Command::new(&launch.wsl);
        if let Some(distro) = &launch.distro {
            cmd.args(["-d", distro]);
        }
        cmd.arg("-e");
        cmd
    } else if cfg!(windows) {
        let script = std::env::temp_dir().join(format!("nvright-bridge-{}.lua", std::process::id()));
        std::fs::write(&script, BRIDGE).ok()?;
        let mut cmd = Command::new(&launch.nvim);
        cmd.args(["--clean", "--headless", "-l"]).arg(script).arg(addr);
        return Some(finish(cmd));
    } else {
        let mut cmd = match native_shell(launch) {
            Some(shell) => {
                let mut cmd = Command::new(shell);
                cmd.arg("-lc");
                cmd
            }
            None => {
                let mut cmd = Command::new("sh");
                cmd.arg("-c");
                cmd
            }
        };
        cmd.arg(BRIDGE_SH).arg(BRIDGE).arg(&launch.nvim).arg(addr);
        return Some(finish(cmd));
    };
    match &launch.shell {
        Some(shell) => cmd.args([shell.as_str(), "-lc"]),
        None => cmd.args(["sh", "-c"]),
    };
    cmd.arg(BRIDGE_SH).arg(BRIDGE).arg(&launch.nvim).arg(addr);
    Some(finish(cmd))
}

fn finish(mut cmd: Command) -> Command {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(windows)]
pub fn bind_to_parent(child: &tokio::process::Child) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;

    let Some(process) = child.raw_handle() else {
        return;
    };
    let result = unsafe {
        CreateJobObjectW(None, None).and_then(|job| {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            AssignProcessToJobObject(job, HANDLE(process))
        })
    };
    if let Err(err) = result {
        log::warn!("cannot tie nvim to the window: {err}");
    }
}

#[cfg(not(windows))]
pub fn bind_to_parent(_child: &tokio::process::Child) {}

pub fn parse_wsl_unc(path: &str) -> Option<(String, String)> {
    let rest = path
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\\"))?;
    let (host, rest) = rest.split_once('\\')?;
    if !host.eq_ignore_ascii_case("wsl.localhost") && !host.eq_ignore_ascii_case("wsl$") {
        return None;
    }
    let (distro, linux) = rest.split_once('\\').unwrap_or((rest, ""));
    if distro.is_empty() {
        return None;
    }
    let linux = format!("/{}", linux.trim_end_matches('\\').replace('\\', "/"));
    Some((distro.to_string(), linux))
}

pub fn nvim_path(launch: &NvimLaunch, path: &str) -> String {
    if launch.no_wsl {
        return path.to_string();
    }
    if let Some((_, linux)) = parse_wsl_unc(path) {
        return linux;
    }
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    match path.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => format!(
            "/mnt/{}{}",
            drive.to_ascii_lowercase() as char,
            path[2..].replace('\\', "/")
        ),
        _ => path.replace('\\', "/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(cmd: &Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn gui_setup_comes_before_user_args() {
        let launch = NvimLaunch {
            args: vec!["-u".into(), "x.lua".into()],
            no_wsl: true,
            ..NvimLaunch::default()
        };
        assert_eq!(
            args(&command(&launch)),
            ["--embed", "--cmd", GUI_SETUP, "-u", "x.lua"]
        );
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn bridge_runs_the_lua_script_with_nvim() {
        let launch = NvimLaunch {
            no_wsl: true,
            ..NvimLaunch::default()
        };
        let cmd = bridge_command(&launch, "/tmp/nvim.sock").unwrap();
        assert_eq!(cmd.as_std().get_program(), "sh");
        assert_eq!(
            args(&cmd),
            ["-c", BRIDGE_SH, BRIDGE, "nvim", "/tmp/nvim.sock"]
        );
        assert!(
            !BRIDGE.contains('"'),
            "the bridge must travel as one argument"
        );
    }

    #[test]
    fn login_shell_is_posix() {
        assert_eq!(login_shell(Some("/bin/bash".into())), "/bin/bash");
        assert_eq!(login_shell(Some("/opt/homebrew/bin/zsh".into())), "/opt/homebrew/bin/zsh");
        assert_eq!(login_shell(Some("/opt/homebrew/bin/fish".into())), "/bin/zsh");
        assert_eq!(login_shell(Some("/opt/homebrew/bin/nu".into())), "/bin/zsh");
        assert_eq!(login_shell(Some("zsh".into())), "/bin/zsh");
        assert_eq!(login_shell(None), "/bin/zsh");
    }

    #[test]
    fn shell_wraps_nvim() {
        let launch = NvimLaunch {
            shell: Some("/bin/zsh".into()),
            no_wsl: true,
            ..NvimLaunch::default()
        };
        let cmd = command(&launch);
        assert_eq!(cmd.as_std().get_program(), "/bin/zsh");
        assert_eq!(
            args(&cmd)[..4],
            ["-lc", r#"exec "$0" --embed "$@""#, "nvim", "--cmd"]
        );
    }

    #[test]
    fn dropped_paths() {
        let wsl = NvimLaunch::default();
        assert_eq!(nvim_path(&wsl, r"C:\Users\me\a b.txt"), "/mnt/c/Users/me/a b.txt");
        assert_eq!(
            nvim_path(&wsl, r"\\wsl.localhost\cachyos\home\me\x.rs"),
            "/home/me/x.rs"
        );
    }

    #[test]
    fn parses_wsl_unc_paths() {
        assert_eq!(
            parse_wsl_unc(r"\\wsl.localhost\archlinux\home\me\dev"),
            Some(("archlinux".into(), "/home/me/dev".into()))
        );
        assert_eq!(
            parse_wsl_unc(r"\\?\UNC\wsl$\Ubuntu\tmp\"),
            Some(("Ubuntu".into(), "/tmp".into()))
        );
        assert_eq!(
            parse_wsl_unc(r"\\wsl.localhost\Ubuntu"),
            Some(("Ubuntu".into(), "/".into()))
        );
        assert_eq!(parse_wsl_unc(r"C:\Users\me"), None);
        assert_eq!(parse_wsl_unc(r"\\server\share\x"), None);
    }
}
