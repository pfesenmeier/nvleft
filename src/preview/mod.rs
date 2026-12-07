// The markdown preview: the side pane that shows the current Markdown buffer
// rendered. Its document goes through the shared core in `crate::markdown`;
// what is here is the pane's own state and its nvim-side Lua.

pub mod pane;

use std::sync::Arc;

use rmpv::Value;

use crate::markdown::layout::Document;
use crate::markdown::parse::Highlight;
use crate::markdown::{self, Doc, DocKey};

pub const EXTENSION: crate::nvim::Extension = crate::nvim::Extension {
    name: "markdown preview",
    lua: include_str!("preview.lua"),
    notifications: &["nvright_md"],
    decode: |_, args| parse_notification(args).map(crate::nvim::NvimEvent::Preview),
    ..crate::nvim::Extension::NONE
};

pub const TOGGLE: &str = "_G.nvright_preview.toggle()";

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewEvent {
    Open(bool),
    Text {
        path: String,
        distro: String,
        text: Arc<str>,
        highlights: Arc<[Highlight]>,
    },
    View {
        topline: u32,
        botline: u32,
        lines: u32,
    },
}

pub fn parse_notification(args: Vec<Value>) -> Option<PreviewEvent> {
    let mut args = args.into_iter();
    let kind = args.next()?;
    let data = args.next().unwrap_or(Value::Nil);
    let get = |key: &str| -> Option<&Value> {
        data.as_map()?
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    };
    let num = |key: &str| get(key).and_then(Value::as_u64).unwrap_or(0) as u32;
    let string = |key: &str| get(key).and_then(Value::as_str).unwrap_or("").to_string();
    Some(match kind.as_str()? {
        "open" => PreviewEvent::Open(data.as_bool().unwrap_or(false)),
        "text" => PreviewEvent::Text {
            path: string("path"),
            distro: string("distro"),
            text: markdown::join_lines(get("lines").and_then(Value::as_array)?).into(),
            highlights: get("hl")
                .and_then(Value::as_array)
                .map(|hl| markdown::parse_highlights(hl))
                .unwrap_or_default()
                .into(),
        },
        "view" => PreviewEvent::View {
            topline: num("topline").max(1),
            botline: num("botline").max(1),
            lines: num("lines").max(1),
        },
        _ => return None,
    })
}

// The previewed document and where the pane scrolls it. `pane::Pane` is its
// interface.
struct Preview {
    open: bool,
    doc: Doc,
    view: (u32, u32, u32),
    manual_scroll: Option<f32>,
}

impl Preview {
    fn new() -> Self {
        Self {
            open: false,
            doc: Doc::new(DocKey::Pane),
            view: (1, 1, 1),
            manual_scroll: None,
        }
    }

    fn reset(&mut self) {
        self.open = false;
        self.doc.reset();
        self.view = (1, 1, 1);
        self.manual_scroll = None;
    }

    fn apply(&mut self, event: PreviewEvent) -> bool {
        match event {
            PreviewEvent::Open(open) => {
                let changed = open != self.open;
                self.open = open;
                changed
            }
            PreviewEvent::Text {
                path,
                distro,
                text,
                highlights,
            } => {
                if self.doc.set_text(path, distro, text, highlights) {
                    self.manual_scroll = None;
                }
                false
            }
            PreviewEvent::View {
                topline,
                botline,
                lines,
            } => {
                self.view = (topline, botline, lines);
                self.manual_scroll = None;
                false
            }
        }
    }

    fn laid(&self) -> Option<&Arc<Document>> {
        self.doc.laid.as_ref()
    }

    fn target_scroll(&self, panel_height: f32) -> f32 {
        let Some(doc) = self.laid() else { return 0.0 };
        let max = (doc.height - panel_height).max(0.0);
        if let Some(manual) = self.manual_scroll {
            return manual.clamp(0.0, max);
        }
        markdown::scroll_for_view(doc, self.view, max)
    }

    fn scroll_by(&mut self, current: f32, delta: f32, panel_height: f32) {
        let max = self
            .laid()
            .map_or(0.0, |d| (d.height - panel_height).max(0.0));
        let from = self.manual_scroll.unwrap_or(current);
        self.manual_scroll = Some((from + delta).clamp(0.0, max));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notifications() {
        let text = parse_notification(vec![
            "text".into(),
            Value::Map(vec![
                ("path".into(), "/home/j/a.md".into()),
                ("distro".into(), "cachyos".into()),
                ("lines".into(), Value::Array(vec!["# a".into(), "b".into()])),
            ]),
        ]);
        assert_eq!(
            text,
            Some(PreviewEvent::Text {
                path: "/home/j/a.md".into(),
                distro: "cachyos".into(),
                text: "# a\nb\n".into(),
                highlights: Arc::new([]),
            })
        );
        assert_eq!(
            parse_notification(vec!["open".into(), true.into()]),
            Some(PreviewEvent::Open(true))
        );
        let view = parse_notification(vec![
            "view".into(),
            Value::Map(vec![
                ("topline".into(), 10.into()),
                ("botline".into(), 40.into()),
                ("lines".into(), 100.into()),
            ]),
        ]);
        assert_eq!(
            view,
            Some(PreviewEvent::View {
                topline: 10,
                botline: 40,
                lines: 100
            })
        );
        assert_eq!(parse_notification(vec!["boh".into()]), None);
    }
}
