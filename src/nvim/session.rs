use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use nvim_rs::UiAttachOptions;
use nvim_rs::create::tokio::new_child_cmd;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::ChildStderr;
use tokio::sync::mpsc::UnboundedReceiver;
use winit::event_loop::EventLoopProxy;

use super::handler::{Handoff, NextServer, RedrawHandler, Writer};
use super::launch;
use super::{NvimCommand, coalesce};
use crate::app::UserEvent;
use crate::config::NvimLaunch;

pub async fn run(
    launch: NvimLaunch,
    multigrid: bool,
    lua: LuaFeatures,
    cols: u64,
    rows: u64,
    proxy: EventLoopProxy<UserEvent>,
    commands: UnboundedReceiver<NvimCommand>,
) {
    let result = session(&launch, multigrid, lua, cols, rows, proxy.clone(), commands)
        .await
        .map_err(|err| format!("{err:#}"));
    let _ = proxy.send_event(UserEvent::NvimExited(result));
}

async fn session(
    launch: &NvimLaunch,
    multigrid: bool,
    lua: LuaFeatures,
    cols: u64,
    rows: u64,
    proxy: EventLoopProxy<UserEvent>,
    mut commands: UnboundedReceiver<NvimCommand>,
) -> Result<String> {
    let started = Instant::now();
    let mut cmd = launch::command(launch);
    let mut size = (cols, rows);
    // The server this window started, while the window is attached to
    // another one after :connect. It runs over our stdio, so it is kept
    // alive here: :connect back to it still works.
    let mut first_server: Option<KeptServer> = None;
    let mut bridged = false;
    let mut tie_to_gui = false;
    loop {
        log::info!("starting: {:?}", cmd.as_std());
        let handoff = Arc::new(Handoff::default());
        let handler = RedrawHandler::new(proxy.clone(), started, handoff.clone());
        let (nvim, mut io, mut child) = new_child_cmd(&mut cmd, handler)
            .await
            .with_context(|| format!("cannot start {:?}", cmd.as_std().get_program()))?;
        launch::bind_to_parent(&child);
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(forward_stderr(stderr));
        }

        let mut opts = UiAttachOptions::new();
        opts.set_rgb(true)
            .set_linegrid_external(true)
            .set_multigrid_external(multigrid);
        nvim.ui_attach(size.0 as i64, size.1 as i64, &opts)
            .await
            .context("nvim_ui_attach failed")?;
        log::info!("ui_attach done after {:?}", started.elapsed());
        tokio::spawn(install_lua(nvim.clone(), lua));
        if !bridged
            && cfg!(not(windows))
            && let Err(err) = nvim.exec_lua(EXIT_WITH_PARENT, vec![]).await
        {
            log::warn!("cannot tie the server to nvright's process: {err}");
        }
        if tie_to_gui && let Err(err) = nvim.exec_lua(EXIT_WITH_GUI, vec![]).await {
            log::warn!(":restart: cannot tie the server to the window: {err}");
        }

        // A server reached with :connect is not ours to quit: closing the
        // window only leaves it, as `nvim --remote-ui` does.
        let leave_on_quit = bridged && !tie_to_gui;
        let outcome = {
            let commands_done =
                command_loop(nvim.clone(), &mut commands, &mut size, leave_on_quit);
            tokio::pin!(commands_done);
            tokio::select! {
                result = &mut io => Outcome::Exited(result),
                left = &mut commands_done => match left {
                    true => Outcome::Left,
                    false => Outcome::Exited((&mut io).await),
                },
                () = handoff.connected.notified() => Outcome::Connect,
            }
        };
        let next = handoff.next.lock().unwrap().take();

        if let Outcome::Left = outcome {
            let _ = tokio::time::timeout(
                Duration::from_secs(1),
                nvim.exec_lua(UNTIE_FROM_GUI, vec![]),
            )
            .await;
            io.abort();
            drop(nvim);
            drop(child);
            if let Some(server) = first_server.take() {
                server.close().await;
            }
            return Ok("left the server, which keeps running".into());
        }
        // :connect. Neovim already detached us and the old server goes on. It
        // also closes the channel if it is the one this window started, so the
        // RPC task may have ended before we were woken.
        if let Some(NextServer::Connect(addr)) = next {
            if bridged {
                // A server reached through the bridge: closing the bridge
                // only leaves it. Drop the hook that would make a server we
                // :restart-ed exit along with the window.
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    nvim.exec_lua(UNTIE_FROM_GUI, vec![]),
                )
                .await;
                io.abort();
            } else {
                first_server = Some(KeptServer { io, child });
            }
            cmd = launch::bridge_command(launch, &addr)
                .context(":connect: cannot write the bridge script")?;
            bridged = true;
            tie_to_gui = false;
            let _ = proxy.send_event(UserEvent::NvimReattached);
            continue;
        }
        let Outcome::Exited(io_result) = outcome else {
            unreachable!("woken for :connect without an address");
        };

        drop(nvim);
        match io_result {
            Ok(Ok(())) => {}
            Ok(Err(err)) if err.is_channel_closed() => {}
            Ok(Err(err)) => log::warn!("RPC loop ended with an error: {err}"),
            Err(err) => log::warn!("RPC task aborted: {err}"),
        }
        let status = child.wait().await.context("waiting for the nvim process")?;
        let Some(NextServer::Restart(addr)) = next else {
            if let Some(server) = first_server.take() {
                server.close().await;
            }
            return Ok(format!("nvim exited ({status})"));
        };
        cmd = launch::bridge_command(launch, &addr)
            .context(":restart: cannot write the bridge script")?;
        bridged = true;
        tie_to_gui = true;
        let _ = proxy.send_event(UserEvent::NvimReattached);
    }
}

enum Outcome {
    Exited(Result<Result<(), Box<nvim_rs::error::LoopError>>, tokio::task::JoinError>),
    Connect,
    Left,
}

// After :connect, Neovim closes the stdio channel of the server this window
// started, which keeps running as a plain server. Only its process is left.
struct KeptServer {
    io: tokio::task::JoinHandle<Result<(), Box<nvim_rs::error::LoopError>>>,
    child: tokio::process::Child,
}

impl KeptServer {
    // SIGTERM makes Neovim keep swap files for modified buffers before it
    // exits, which a kill on drop would not.
    async fn close(self) {
        self.io.abort();
        let mut child = self.child;
        terminate(&mut child);
        if tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .is_err()
        {
            log::warn!("the first nvim server did not exit, killing it");
        }
    }
}

#[cfg(unix)]
fn terminate(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
}

#[cfg(not(unix))]
fn terminate(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
}

const UNTIE_FROM_GUI: &str =
    "pcall(vim.api.nvim_del_augroup_by_name, 'nvright_exit_with_gui')";

// For the server this window starts. It exits by itself when its stdio
// closes, except after :connect, where Neovim closes that channel and keeps
// running. Then, if nvright dies without stopping it (killed, crashed), it
// would be left over: it checks every 2 s that nvright is still its parent.
// Windows has a job object for this.
const EXIT_WITH_PARENT: &str = r#"
local uv = vim.uv
local parent = uv.os_getppid()
local timer = uv.new_timer()
timer:start(2000, 2000, function()
  if uv.os_getppid() == parent then
    return
  end
  timer:stop()
  timer:close()
  vim.schedule(function()
    if #vim.fn.getbufinfo({ bufmodified = 1 }) == 0 then
      vim.cmd('qall!')
    else
      uv.kill(uv.os_getpid(), 'sigterm')
    end
  end)
end)
"#;

const EXIT_WITH_GUI: &str = r#"
vim.api.nvim_create_autocmd('UILeave', {
  group = vim.api.nvim_create_augroup('nvright_exit_with_gui', { clear = true }),
  desc = 'nvright: exit with the GUI',
  callback = function()
    if #vim.api.nvim_list_uis() > 0 or vim.v.exiting ~= vim.NIL then
      return
    end
    vim.schedule(function()
      if #vim.fn.getbufinfo({ bufmodified = 1 }) == 0 then
        vim.cmd('qall!')
      else
        vim.uv.kill(vim.uv.os_getpid(), 'sigterm')
      end
    end)
  end,
})
"#;


const WHEEL: &str = r#"
local chan = ...
local busy = false
local function sync()
  if busy then
    return
  end
  local s = vim.o.mousescroll
  local ver = tonumber(s:match('ver:(%d+)')) or 3
  local hor = tonumber(s:match('hor:(%d+)')) or 6
  pcall(vim.rpcnotify, chan, 'nvright_wheel', ver, hor)
  busy = true
  vim.o.mousescroll = 'ver:1,hor:1'
  busy = false
end
vim.api.nvim_create_autocmd('OptionSet', {
  group = vim.api.nvim_create_augroup('nvright_wheel', { clear = true }),
  pattern = 'mousescroll',
  desc = 'nvright: wheel multiplier',
  callback = sync,
})
sync()
"#;

const DOCK: &str = include_str!("../dock.lua");

async fn install_lua(nvim: nvim_rs::Neovim<Writer>, lua: LuaFeatures) {
    let id = match nvim.get_chan_info(0).await {
        Ok(info) => info
            .iter()
            .find(|(k, _)| k.as_str() == Some("id"))
            .and_then(|(_, v)| v.as_i64())
            .unwrap_or(0),
        Err(err) => {
            log::warn!("no channel id, nvim-side Lua not installed: {err}");
            return;
        }
    };
    if let Err(err) = nvim.exec_lua(WHEEL, vec![id.into()]).await {
        log::warn!("wheel setup not installed in nvim: {err}");
    }
    if let Err(err) = nvim.exec_lua(crate::preview::LUA, vec![id.into()]).await {
        log::warn!("markdown preview not installed in nvim: {err}");
    }
    if lua.multicursor && let Err(err) = nvim.exec_lua(MCURSOR, vec![id.into()]).await {
        log::warn!("multicursor drawing not set up: {err}");
    }
    if let Err(err) = nvim.exec_lua(crate::scrollbar::LUA, vec![id.into()]).await {
        log::warn!("scrollbar marks not set up in nvim: {err}");
    }
    let distros: Vec<rmpv::Value> = crate::distros::installed()
        .into_iter()
        .map(rmpv::Value::from)
        .collect();
    if let Err(err) = nvim.set_var("nvright_distros", rmpv::Value::Array(distros)).await {
        log::debug!("g:nvright_distros: {err}");
    }
    if let Err(err) = nvim.exec_lua(crate::distros::LUA, vec![id.into()]).await {
        log::warn!(":NvrightNew not installed: {err}");
    }
    if let Err(err) = nvim.exec_lua(crate::settings::LUA, vec![id.into()]).await {
        log::warn!(":Nvright not installed: {err}");
    }
    if let Err(err) = nvim.exec_lua(crate::jumplist::LUA, vec![id.into()]).await {
        log::warn!("recent files not tracked: {err}");
    }
    if let Err(err) = nvim.exec_lua(crate::kitty::LUA, vec![id.into()]).await {
        log::warn!("kitty graphics not set up in nvim: {err}");
    }
    if cfg!(target_os = "macos")
        && let Err(err) = nvim.exec_lua(DOCK, vec![id.into()]).await
    {
        log::warn!("Dock badge not set up: {err}");
    }
    if lua.ui_img && let Err(err) = nvim.exec_lua(crate::ui_img::LUA, vec![id.into()]).await {
        log::warn!("vim.ui.img backend not installed: {err}");
    }
}

// Returns true when it stopped because the window closed and the server is
// to be left running (`leave_on_quit`), false when the GUI side went away.
async fn command_loop(
    nvim: nvim_rs::Neovim<Writer>,
    commands: &mut UnboundedReceiver<NvimCommand>,
    size: &mut (u64, u64),
    leave_on_quit: bool,
) -> bool {
    let mut pending = Vec::new();
    while let Some(first) = commands.recv().await {
        pending.push(first);
        while let Ok(next) = commands.try_recv() {
            pending.push(next);
        }
        for cmd in coalesce(pending.drain(..)) {
            match cmd {
                NvimCommand::Quit if leave_on_quit => return true,
                NvimCommand::Resize { cols, rows } => *size = (cols, rows),
                _ => {}
            }
            execute(&nvim, cmd).await;
        }
    }
    false
}

const SLOW_RESPONSE: Duration = Duration::from_millis(50);

async fn execute(nvim: &nvim_rs::Neovim<Writer>, cmd: NvimCommand) {
    let started = Instant::now();
    let what = match &cmd {
        NvimCommand::Input(keys) => format!("nvim_input {keys:?}"),
        NvimCommand::Mouse { button, action, .. } => format!("nvim_input_mouse {button} {action}"),
        NvimCommand::Resize { cols, rows } => format!("ui_try_resize {cols}x{rows}"),
        NvimCommand::Focus(gained) => format!("ui_set_focus {gained}"),
        NvimCommand::Paste(text) => format!("nvim_paste {} bytes", text.len()),
        NvimCommand::Quit => "confirm qa".to_string(),
        NvimCommand::Lua(code, args) => format!("exec_lua {code:?} {args:?}"),
    };
    let nvim = nvim.clone();
    let mut request = Box::pin(async move {
        let result = match cmd {
            NvimCommand::Input(keys) => nvim.input(&keys).await.map(drop),
            NvimCommand::Mouse {
                button,
                action,
                modifier,
                grid,
                row,
                col,
            } => {
                nvim.input_mouse(
                    button,
                    action,
                    &modifier,
                    grid as i64,
                    row as i64,
                    col as i64,
                )
                .await
            }
            NvimCommand::Resize { cols, rows } => nvim.ui_try_resize(cols as i64, rows as i64).await,
            NvimCommand::Focus(gained) => nvim.ui_set_focus(gained).await,
            NvimCommand::Paste(text) => nvim.paste(&text, true, -1).await.map(drop),
            NvimCommand::Lua(code, args) => nvim.exec_lua(&code, args).await.map(drop),
            NvimCommand::Quit => nvim.command("confirm qa").await,
        };
        let elapsed = started.elapsed();
        if elapsed > SLOW_RESPONSE {
            log::warn!(
                "slow nvim reply to {what}: {} ms",
                elapsed.as_millis()
            );
        }
        match result {
            Err(err) if what == "confirm qa" => log::debug!("{what}: {err}"),
            Err(err) => log::warn!("nvim request failed ({what}): {err}"),
            Ok(()) => {}
        }
    });
    if tokio::time::timeout(SLOW_RESPONSE, &mut request).await.is_err() {
        // log::debug!("not waiting for nvim any longer");
        tokio::spawn(request);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LuaFeatures {
    pub ui_img: bool,
    pub multicursor: bool,
}

const MCURSOR: &str = include_str!("../mcursor.lua");

async fn forward_stderr(stderr: ChildStderr) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        log::warn!("nvim stderr: {line}");
    }
}
