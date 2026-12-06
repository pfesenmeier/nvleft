// What happens to each nvim server as the window starts, :restart-s,
// :connect-s, leaves and quits. Pure: `session.rs` starts the processes and
// carries out the steps this returns.
//
// The servers involved:
// - the *first server*, started by this window over stdio. After :connect it
//   keeps running as a plain server, and this window keeps its process so
//   that it can stop it when the window goes away;
// - a server reached through the *bridge* after :restart or :connect. A
//   :restart-ed server is tied to the window and exits with it; a server
//   reached with :connect is not ours, so closing the window only leaves it.

use std::fmt;

use super::handler::NextServer;

// How the window reached the server it is attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Start,
    Restart,
    Connect,
}

impl fmt::Display for Via {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Via::Start => "start",
            Via::Restart => ":restart",
            Via::Connect => ":connect",
        })
    }
}

// Hooks to install in a server once the window is attached to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ties {
    // Exit when nvright's process goes away (the first server; on Windows a
    // job object does this instead).
    pub to_parent: bool,
    // Exit when the last UI leaves (a :restart-ed server).
    pub to_gui: bool,
}

// How the attachment to a server ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ended {
    // The window closed and the server is to be left running.
    Left,
    // The channel closed or Neovim handed the window on.
    Closed(Option<NextServer>),
}

// What to do with the server the window was attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    // Remove the exit-with-GUI hook, then disconnect: the server keeps running.
    Untie,
    // Keep the process (the first server after :connect).
    Keep,
    // The server has exited or is exiting: wait for its process.
    Reap,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    // Attach to the server at `addr` through the bridge.
    Attach {
        release: Release,
        via: Via,
        addr: String,
    },
    // The session is over. `close_first`: stop the first server, kept since
    // a :connect.
    Finish {
        release: Release,
        close_first: bool,
    },
}

impl Step {
    pub fn release(&self) -> Release {
        match self {
            Step::Attach { release, .. } | Step::Finish { release, .. } => *release,
        }
    }
}

#[derive(Debug)]
pub struct Lifecycle {
    via: Via,
    first_kept: bool,
}

impl Lifecycle {
    pub fn new() -> Self {
        Self {
            via: Via::Start,
            first_kept: false,
        }
    }

    pub fn ties(&self) -> Ties {
        Ties {
            to_parent: self.via == Via::Start,
            to_gui: self.via == Via::Restart,
        }
    }

    // Whether closing the window leaves the server instead of quitting it.
    pub fn leave_on_quit(&self) -> bool {
        self.via == Via::Connect
    }

    pub fn ended(&mut self, ended: Ended) -> Step {
        let next = match ended {
            Ended::Left => return self.finish(Release::Untie),
            Ended::Closed(next) => next,
        };
        match next {
            // Neovim has already detached the window, and the old server goes
            // on. The first server is kept; any other one is untied, so that
            // one we :restart-ed does not exit when the window leaves it.
            Some(NextServer::Connect(addr)) => {
                let release = if self.via == Via::Start {
                    self.first_kept = true;
                    Release::Keep
                } else {
                    Release::Untie
                };
                self.via = Via::Connect;
                Step::Attach {
                    release,
                    via: Via::Connect,
                    addr,
                }
            }
            Some(NextServer::Restart(addr)) => {
                self.via = Via::Restart;
                Step::Attach {
                    release: Release::Reap,
                    via: Via::Restart,
                    addr,
                }
            }
            None => self.finish(Release::Reap),
        }
    }

    fn finish(&mut self, release: Release) -> Step {
        Step::Finish {
            release,
            close_first: std::mem::take(&mut self.first_kept),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: Ties = Ties {
        to_parent: true,
        to_gui: false,
    };
    const NONE: Ties = Ties {
        to_parent: false,
        to_gui: false,
    };
    const GUI: Ties = Ties {
        to_parent: false,
        to_gui: true,
    };

    fn connect(addr: &str) -> Ended {
        Ended::Closed(Some(NextServer::Connect(addr.into())))
    }

    fn restart(addr: &str) -> Ended {
        Ended::Closed(Some(NextServer::Restart(addr.into())))
    }

    const QUIT: Ended = Ended::Closed(None);

    fn attach(release: Release, via: Via, addr: &str) -> Step {
        Step::Attach {
            release,
            via,
            addr: addr.into(),
        }
    }

    fn finish(release: Release, close_first: bool) -> Step {
        Step::Finish {
            release,
            close_first,
        }
    }

    // Each row: what ends the attachment, the step that follows, then the
    // ties and leave_on_quit of the server attached next (unchecked after a
    // Finish).
    fn run(rows: &[(Ended, Step, Ties, bool)]) {
        let mut life = Lifecycle::new();
        assert_eq!(life.ties(), START);
        assert!(!life.leave_on_quit());
        for (i, (ended, step, ties, leave)) in rows.iter().enumerate() {
            assert_eq!(life.ended(ended.clone()), *step, "row {i}: step");
            if let Step::Attach { .. } = step {
                assert_eq!(life.ties(), *ties, "row {i}: ties");
                assert_eq!(life.leave_on_quit(), *leave, "row {i}: leave_on_quit");
            }
        }
    }

    #[test]
    fn quitting_the_first_server_waits_for_it() {
        run(&[(QUIT, finish(Release::Reap, false), NONE, false)]);
    }

    #[test]
    fn connect_keeps_the_first_server_and_closing_stops_it() {
        run(&[
            (
                connect("a"),
                attach(Release::Keep, Via::Connect, "a"),
                NONE,
                true,
            ),
            (Ended::Left, finish(Release::Untie, true), NONE, false),
        ]);
    }

    #[test]
    fn connect_back_then_close_stops_the_first_server() {
        run(&[
            (
                connect("a"),
                attach(Release::Keep, Via::Connect, "a"),
                NONE,
                true,
            ),
            (
                connect("first"),
                attach(Release::Untie, Via::Connect, "first"),
                NONE,
                true,
            ),
            (Ended::Left, finish(Release::Untie, true), NONE, false),
        ]);
    }

    #[test]
    fn restart_ties_the_new_server_to_the_window() {
        run(&[
            (
                restart("a"),
                attach(Release::Reap, Via::Restart, "a"),
                GUI,
                false,
            ),
            (
                restart("b"),
                attach(Release::Reap, Via::Restart, "b"),
                GUI,
                false,
            ),
            (QUIT, finish(Release::Reap, false), NONE, false),
        ]);
    }

    #[test]
    fn restart_then_connect_unties_and_keeps_it_running() {
        run(&[
            (
                restart("a"),
                attach(Release::Reap, Via::Restart, "a"),
                GUI,
                false,
            ),
            (
                connect("b"),
                attach(Release::Untie, Via::Connect, "b"),
                NONE,
                true,
            ),
            (Ended::Left, finish(Release::Untie, false), NONE, false),
        ]);
    }

    #[test]
    fn a_connected_server_that_quits_still_stops_the_first() {
        run(&[
            (
                connect("a"),
                attach(Release::Keep, Via::Connect, "a"),
                NONE,
                true,
            ),
            (QUIT, finish(Release::Reap, true), NONE, false),
        ]);
    }

    #[test]
    fn restarting_a_connected_server_keeps_the_first_until_the_end() {
        run(&[
            (
                connect("a"),
                attach(Release::Keep, Via::Connect, "a"),
                NONE,
                true,
            ),
            (
                restart("b"),
                attach(Release::Reap, Via::Restart, "b"),
                GUI,
                false,
            ),
            (QUIT, finish(Release::Reap, true), NONE, false),
        ]);
    }

    #[test]
    fn the_first_server_is_kept_once() {
        run(&[
            (
                connect("a"),
                attach(Release::Keep, Via::Connect, "a"),
                NONE,
                true,
            ),
            (
                connect("b"),
                attach(Release::Untie, Via::Connect, "b"),
                NONE,
                true,
            ),
            (
                connect("c"),
                attach(Release::Untie, Via::Connect, "c"),
                NONE,
                true,
            ),
            (Ended::Left, finish(Release::Untie, true), NONE, false),
        ]);
    }
}
