// Requests from the OS outside the window: files opened from the Finder or the
// Dock, nvright:// links, and menu bar items. Only macOS sends them for now.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    pub path: String,
    pub line: Option<u64>,
    pub column: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    NewWindow,
    Settings,
    Preview,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Paste,
    // Keys sent to Neovim, so the user's own mappings for them apply.
    Keys(&'static str),
}

// A URL from the OS: `file:///path`, or the TextMate/MacVim style
// `nvright://open?url=file:///path&line=N&column=N`.
pub fn parse_url(url: &str) -> Option<OpenRequest> {
    if let Some(rest) = url.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        let path = percent_decode(rest.split(['?', '#']).next().unwrap_or(rest));
        let path = match path.trim_end_matches('/') {
            "" => "/".to_string(),
            trimmed => trimmed.to_string(),
        };
        return Some(OpenRequest {
            path,
            line: None,
            column: None,
        });
    }
    let rest = url.strip_prefix("nvright://")?;
    let (action, query) = rest.split_once('?')?;
    if action.trim_end_matches('/') != "open" {
        return None;
    }
    let mut target = None;
    let (mut line, mut column) = (None, None);
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode(value);
        match key {
            "url" => target = Some(value),
            "line" => line = value.parse().ok().filter(|&n| n > 0),
            "column" => column = value.parse().ok().filter(|&n| n > 0),
            _ => {}
        }
    }
    let target = target?;
    let mut request = if target.starts_with('/') {
        OpenRequest {
            path: target,
            line: None,
            column: None,
        }
    } else {
        parse_url(&target).filter(|_| target.starts_with("file://"))?
    };
    request.line = line;
    request.column = column;
    Some(request)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(path: &str, line: Option<u64>, column: Option<u64>) -> Option<OpenRequest> {
        Some(OpenRequest {
            path: path.into(),
            line,
            column,
        })
    }

    #[test]
    fn file_urls() {
        assert_eq!(
            parse_url("file:///Users/me/a%20b.txt"),
            req("/Users/me/a b.txt", None, None)
        );
        assert_eq!(
            parse_url("file://localhost/tmp/x"),
            req("/tmp/x", None, None)
        );
        assert_eq!(
            parse_url("file:///Users/me/dev/"),
            req("/Users/me/dev", None, None)
        );
        assert_eq!(parse_url("file:///"), req("/", None, None));
        assert_eq!(
            parse_url("file:///caf%C3%A9.md"),
            req("/café.md", None, None)
        );
        assert_eq!(parse_url("https://example.com"), None);
    }

    #[test]
    fn nvright_urls() {
        assert_eq!(
            parse_url("nvright://open?url=file:///tmp/a.rs&line=12&column=3"),
            req("/tmp/a.rs", Some(12), Some(3))
        );
        // Characters in the file URL are encoded twice, as MacVim expects.
        assert_eq!(
            parse_url("nvright://open?url=file%3A%2F%2F%2Ftmp%2Fa%2520b.rs&line=5"),
            req("/tmp/a b.rs", Some(5), None)
        );
        assert_eq!(
            parse_url("nvright://open/?url=/tmp/a.rs"),
            req("/tmp/a.rs", None, None)
        );
        assert_eq!(
            parse_url("nvright://open?url=file:///x&line=0"),
            req("/x", None, None)
        );
        assert_eq!(parse_url("nvright://open?line=3"), None);
        assert_eq!(parse_url("nvright://open?url=https://evil.example/x"), None);
        assert_eq!(parse_url("nvright://run?url=file:///x"), None);
    }

    #[test]
    fn bad_percent_sequences_stay() {
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("%41%"), "A%");
    }
}
