use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use nvim_rs::compat::tokio::Compat;
use nvim_rs::{Handler, Neovim, Value};
use tokio::process::ChildStdin;
use winit::event_loop::EventLoopProxy;

use super::ext::{self, NvimRequest};
use super::redraw::{RedrawEvent, parse_redraw};
use crate::app::UserEvent;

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
        let Some(ext) = ext::for_request(&name) else {
            return Err(format!("unknown request {name}").into());
        };
        let Some(request) = (ext.decode_request)(&name, args) else {
            return Err(format!("{}: bad request {name}", ext.name).into());
        };
        match request {
            NvimRequest::Settings(request) => {
                let (tx, rx) = tokio::sync::oneshot::channel();
                self.proxy
                    .send_event(UserEvent::Settings(request, tx))
                    .map_err(|_| Value::from("window closed"))?;
                rx.await.map_err(|_| Value::from("no answer"))
            }
            NvimRequest::ImageSize(path) => {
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
        }
    }

    async fn handle_notify(&self, name: String, args: Vec<Value>, _nvim: Neovim<Writer>) {
        if self.handoff.detached() {
            return;
        }
        match name.as_str() {
            "redraw" => return self.on_redraw(args),
            "nvim_error_event" => return log::error!("nvim: {args:?}"),
            _ => {}
        }
        let Some(ext) = ext::for_notification(&name) else {
            return log::debug!("ignored notification: {name} {args:?}");
        };
        match (ext.decode)(&name, args) {
            Some(event) => {
                let _ = self.proxy.send_event(UserEvent::Nvim(event));
            }
            None => log::debug!("{}: unrecognized notification {name}", ext.name),
        }
    }
}
