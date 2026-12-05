use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use nvim_rs::compat::tokio::Compat;
use nvim_rs::{Handler, Neovim, Value};
use tokio::process::ChildStdin;
use winit::event_loop::EventLoopProxy;

use super::redraw::{RedrawEvent, parse_redraw};
use crate::app::{SettingsRequest, UserEvent};

pub type Writer = Compat<ChildStdin>;

// The server Neovim hands the window to with :restart or :connect.
#[derive(Debug, Clone, PartialEq)]
pub enum NextServer {
    Restart(String),
    Connect(String),
}

// Shared between the handler and the session loop. After :connect the old
// server keeps running and its channel stays open, so the loop is woken
// through `connected` instead of waiting for the channel to close.
#[derive(Default)]
pub struct Handoff {
    pub next: Mutex<Option<NextServer>>,
    pub connected: tokio::sync::Notify,
    detached: AtomicBool,
}

impl Handoff {
    fn detached(&self) -> bool {
        self.detached.load(Ordering::Relaxed)
    }
}

#[derive(Clone)]
pub struct RedrawHandler {
    pending: Arc<Mutex<Vec<RedrawEvent>>>,
    proxy: EventLoopProxy<UserEvent>,
    started: Instant,
    first_flush: Arc<std::sync::Once>,
    handoff: Arc<Handoff>,
}

impl RedrawHandler {
    pub fn new(
        proxy: EventLoopProxy<UserEvent>,
        started: Instant,
        handoff: Arc<Handoff>,
    ) -> Self {
        Self {
            pending: Arc::default(),
            proxy,
            started,
            first_flush: Arc::new(std::sync::Once::new()),
            handoff,
        }
    }

    fn on_redraw(&self, args: Vec<Value>) {
        if self.handoff.detached() {
            return;
        }
        let mut pending = self.pending.lock().unwrap();
        let mut scan_from = pending.len();
        parse_redraw(args, &mut pending);
        for event in &pending[scan_from..] {
            match event {
                RedrawEvent::Restart(addr) => {
                    log::info!(":restart: new server at {addr}");
                    *self.handoff.next.lock().unwrap() = Some(NextServer::Restart(addr.clone()));
                }
                RedrawEvent::Connect(addr) => {
                    log::info!(":connect: moving to {addr}");
                    *self.handoff.next.lock().unwrap() = Some(NextServer::Connect(addr.clone()));
                    self.handoff.detached.store(true, Ordering::Relaxed);
                    self.handoff.connected.notify_one();
                    pending.clear();
                    return;
                }
                _ => {}
            }
        }

        while let Some(offset) = pending[scan_from..]
            .iter()
            .position(|e| *e == RedrawEvent::Flush)
        {
            let end = scan_from + offset + 1;
            // eprintln!("batch {} events, pending {}", end, pending.len());
            let batch = if end == pending.len() {
                std::mem::take(&mut *pending)
            } else {
                pending.drain(..end).collect()
            };
            self.first_flush.call_once(|| {
                log::info!("first flush {:?} after startup", self.started.elapsed());
            });
            if self
                .proxy
                .send_event(UserEvent::Redraw(batch, Instant::now()))
                .is_err()
            {
                return;
            }
            scan_from = 0;
        }
    }
}

#[async_trait]
impl Handler for RedrawHandler {
    type Writer = Writer;

    async fn handle_request(
        &self,
        name: String,
        args: Vec<Value>,
        _nvim: Neovim<Writer>,
    ) -> Result<Value, Value> {
        if self.handoff.detached() {
            return Err("detached from this server".into());
        }
        let arg = |i: usize| {
            args.get(i)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let settings = match name.as_str() {
            "nvright_image_size" => None,
            "nvright_settings" => Some(SettingsRequest::List),
            "nvright_set" => Some(SettingsRequest::Set {
                name: arg(0),
                value: arg(1),
                distro: arg(2),
            }),
            _ => return Err(format!("unknown request {name}").into()),
        };
        if let Some(request) = settings {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.proxy
                .send_event(UserEvent::Settings(request, tx))
                .map_err(|_| Value::from("window closed"))?;
            return rx.await.map_err(|_| Value::from("no answer"));
        }
        let path = crate::kitty::host_path(&arg(1), &arg(0));
        let size = tokio::task::spawn_blocking(move || crate::kitty::dimensions(&path))
            .await
            .map_err(|e| Value::from(e.to_string()))?;
        match size {
            Ok((w, h)) => Ok(Value::Array(vec![w.into(), h.into()])),
            Err(err) => {
                log::debug!("image size: {err}");
                Ok(Value::Nil)
            }
        }
    }

    async fn handle_notify(&self, name: String, args: Vec<Value>, _nvim: Neovim<Writer>) {
        if self.handoff.detached() {
            return;
        }
        match name.as_str() {
            "redraw" => self.on_redraw(args),
            "nvright_md" => match crate::preview::parse_notification(args) {
                Some(event) => {
                    let _ = self.proxy.send_event(UserEvent::Preview(event));
                }
                None => log::debug!("preview: unrecognized notification"),
            },
            "nvright_kitty" => {
                let mut args = args.into_iter();
                let kind = args.next();
                let bytes = match args.next() {
                    Some(Value::String(s)) => s.into_bytes(),
                    Some(Value::Binary(b)) => b,
                    _ => Vec::new(),
                };
                let event = match kind.as_ref().and_then(Value::as_str) {
                    Some("data") => UserEvent::KittyData(bytes),
                    Some("distro") => {
                        UserEvent::KittyDistro(String::from_utf8_lossy(&bytes).into_owned())
                    }
                    _ => return log::debug!("kitty: unrecognized notification"),
                };
                let _ = self.proxy.send_event(event);
            }
            "nvright_marks" => match crate::scrollbar::parse_notification(args) {
                Some(event) => {
                    let _ = self.proxy.send_event(UserEvent::Marks(event));
                }
                None => log::debug!("scrollbar: unrecognized notification"),
            },
            "nvright_spawn" => {
                let distro = args.first().and_then(Value::as_str).unwrap_or_default();
                let _ = self.proxy.send_event(UserEvent::Spawn(distro.to_string()));
            }
            "nvright_recent" => {
                if let Some(event) = crate::jumplist::parse_notification(args) {
                    let _ = self.proxy.send_event(UserEvent::Recent(event));
                }
            }
            "nvright_mcursors" => {
                let flat: Vec<u32> = match args.first() {
                    Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_u64()).map(|n| n as u32).collect(),
                    _ => Vec::new(),
                };
                let cells = flat.as_chunks::<2>().0.iter().map(|&[r, c]| (r, c)).collect();
                let _ = self.proxy.send_event(UserEvent::MultiCursors(cells));
            }
            "nvright_img" => match crate::ui_img::parse_notification(args) {
                Some(event) => {
                    let _ = self.proxy.send_event(UserEvent::UiImg(event));
                }
                None => log::debug!("vim.ui.img: unrecognized notification"),
            },
            "nvright_badge" => {
                let n = |i: usize| args.get(i).and_then(Value::as_i64).unwrap_or(-1);
                let percent = u8::try_from(n(1)).ok();
                let _ = self.proxy.send_event(UserEvent::Badge(n(0).max(0) as u64, percent));
            }
            "nvright_attention" => {
                let _ = self.proxy.send_event(UserEvent::Attention);
            }
            "nvright_wheel" => {
                let n = |i: usize| args.get(i).and_then(Value::as_u64).unwrap_or(0) as f64;
                let _ = self.proxy.send_event(UserEvent::WheelLines(n(0), n(1)));
            }
            "nvim_error_event" => log::error!("nvim: {args:?}"),
            _ => log::debug!("ignored notification: {name} {args:?}"),
        }
    }
}
