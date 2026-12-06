mod ext;
mod handler;
pub mod launch;
mod lifecycle;
mod login_env;
pub mod redraw;
mod session;

pub use ext::{Extension, LuaFeatures, NvimEvent, NvimRequest};
pub use login_env::{
    CHILD as CHILD_ENV, get as login_env, prefetch as prefetch_login_env, take_child_flag,
};
pub use session::run;

#[derive(Debug, Clone, PartialEq)]
pub enum NvimCommand {
    Input(String),
    Mouse {
        button: &'static str,
        action: &'static str,
        modifier: String,
        grid: u64,
        row: u64,
        col: u64,
    },
    Resize {
        cols: u64,
        rows: u64,
    },
    Focus(bool),
    Paste(String),
    Quit,
    Lua(String, Vec<rmpv::Value>),
}

pub fn coalesce(commands: impl IntoIterator<Item = NvimCommand>) -> Vec<NvimCommand> {
    let mut out: Vec<NvimCommand> = Vec::new();
    for cmd in commands {
        match (out.last_mut(), cmd) {
            (Some(NvimCommand::Input(keys)), NvimCommand::Input(more)) => keys.push_str(&more),
            (Some(last @ NvimCommand::Resize { .. }), cmd @ NvimCommand::Resize { .. }) => {
                *last = cmd
            }
            (_, cmd) => out.push(cmd),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_keeps_order() {
        use NvimCommand::*;
        let cmds = vec![
            Input("a".into()),
            Input("<C-x>".into()),
            Resize { cols: 10, rows: 5 },
            Resize { cols: 20, rows: 6 },
            Input("b".into()),
            Focus(true),
            Input("c".into()),
        ];
        assert_eq!(
            coalesce(cmds),
            vec![
                Input("a<C-x>".into()),
                Resize { cols: 20, rows: 6 },
                Input("b".into()),
                Focus(true),
                Input("c".into()),
            ]
        );
    }
}
