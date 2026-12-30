pub mod atomic_file;
pub mod file_cache;
pub mod format;
#[cfg(feature = "logging")]
pub mod logging;
#[cfg(feature = "paths")]
pub mod paths;
#[cfg(feature = "watch")]
pub mod resource_registry;
#[cfg(feature = "shell")]
pub mod shell;

#[cfg(feature = "shell")]
pub use self::shell::{
    get_default_system_shell, get_default_system_shell_preferring_bash, get_system_shell,
};

pub trait ResultExt<T> {
    fn log_err(self) -> Option<T>;
}

impl<T, E> ResultExt<T> for Result<T, E>
where
    E: std::fmt::Display,
{
    fn log_err(self) -> Option<T> {
        match self {
            Ok(value) => Some(value),
            Err(error) => {
                log::error!("{error}");
                None
            }
        }
    }
}

pub fn truncate_and_trailoff(s: &str, max_chars: usize) -> String {
    debug_assert!(max_chars >= 5);

    if s.len() <= max_chars {
        return s.to_string();
    }

    match s.char_indices().map(|(i, _)| i).nth(max_chars) {
        Some(index) => s[..index].to_string() + "…",
        None => s.to_string(),
    }
}

pub fn strip_json_comments(content: &str) -> String {
    let mut without_comments = String::with_capacity(content.len());
    let mut chars = content.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    let mut pending_comma: Option<String> = None;

    while let Some(ch) = chars.next() {
        if in_string {
            without_comments.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if let Some(comma) = pending_comma.as_mut() {
            if ch.is_whitespace() {
                comma.push(ch);
                continue;
            }

            if ch == '/' {
                match chars.peek() {
                    Some('/') => {
                        chars.next();
                        for comment_ch in chars.by_ref() {
                            if comment_ch == '\n' {
                                comma.push('\n');
                                break;
                            }
                        }
                        continue;
                    }
                    Some('*') => {
                        chars.next();
                        let mut previous = '\0';
                        for comment_ch in chars.by_ref() {
                            if comment_ch == '\n' {
                                comma.push('\n');
                            }
                            if previous == '*' && comment_ch == '/' {
                                break;
                            }
                            previous = comment_ch;
                        }
                        continue;
                    }
                    _ => {}
                }
            }

            if matches!(ch, '}' | ']') {
                pending_comma = None;
                without_comments.push(ch);
                continue;
            }

            without_comments.push_str(&pending_comma.take().unwrap());
        }

        if ch == '"' {
            in_string = true;
            without_comments.push(ch);
            continue;
        }

        if ch == ',' {
            pending_comma = Some(ch.to_string());
            continue;
        }

        if ch == '/' {
            match chars.peek() {
                Some('/') => {
                    chars.next();
                    for comment_ch in chars.by_ref() {
                        if comment_ch == '\n' {
                            without_comments.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    let mut previous = '\0';
                    for comment_ch in chars.by_ref() {
                        if comment_ch == '\n' {
                            without_comments.push('\n');
                        }
                        if previous == '*' && comment_ch == '/' {
                            break;
                        }
                        previous = comment_ch;
                    }
                    continue;
                }
                _ => {}
            }
        }

        without_comments.push(ch);
    }

    if let Some(comma) = pending_comma {
        without_comments.push_str(&comma);
    }

    without_comments
}
pub mod secret;
