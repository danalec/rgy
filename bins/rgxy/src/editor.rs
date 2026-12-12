// SPDX-License-Identifier: Apache-2.0

//! Launch the user's configured text editor directly (`$VISUAL`, `$EDITOR`, or fallback)
//! without invoking a shell interpreter.

use std::process::{Command, Stdio};

/// Splits an editor command string into `(program, args)` with quote awareness and
/// without invoking a shell interpreter.
pub fn parse_command_spec(spec: &str) -> Option<(String, Vec<String>)> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    for ch in spec.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            in_token = true;
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            in_token = true;
        } else if ch.is_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
        } else {
            current.push(ch);
            in_token = true;
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        tokens.push(current);
    }
    let mut iter = tokens.into_iter();
    let program = iter.next()?;
    let args = iter.collect();
    Some((program, args))
}

/// Guard relative filenames starting with `-` so editors do not parse them as flags.
pub fn normalize_editor_arg(path: &str) -> String {
    if path.starts_with('-') && !std::path::Path::new(path).is_absolute() {
        format!("./{path}")
    } else {
        path.to_string()
    }
}

/// Resolves `(program, args)` from `$VISUAL`, `$EDITOR`, or platform defaults.
pub fn resolve_command(
    visual: Option<&str>,
    editor: Option<&str>,
    is_windows: bool,
) -> (String, Vec<String>) {
    for candidate in [visual, editor].into_iter().flatten() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty()
            && let Some(parsed) = parse_command_spec(trimmed)
        {
            return parsed;
        }
    }
    if is_windows {
        (String::from("notepad"), Vec::new())
    } else {
        (String::from("vi"), Vec::new())
    }
}

/// Spawns the resolved editor detached on `path` without blocking the UI thread.
pub fn launch(path: &str) -> Result<(), String> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let (program, args) = resolve_command(visual.as_deref(), editor.as_deref(), cfg!(windows));
    let safe_path = normalize_editor_arg(path);
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .arg(&safe_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
    #[cfg(unix)]
    {
        let mut child = child;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    #[cfg(not(unix))]
    drop(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_visual_editor_and_platform_fallbacks() {
        assert_eq!(
            resolve_command(Some("code --wait"), Some("vim"), false),
            ("code".to_string(), vec!["--wait".to_string()])
        );
        assert_eq!(
            resolve_command(Some("  "), Some("nvim"), false),
            ("nvim".to_string(), Vec::<String>::new())
        );
        assert_eq!(
            resolve_command(None, None, true),
            ("notepad".to_string(), Vec::<String>::new())
        );
        assert_eq!(
            resolve_command(None, None, false),
            ("vi".to_string(), Vec::<String>::new())
        );
        assert_eq!(
            parse_command_spec(r#""C:\Program Files\VS Code\code.cmd" --wait --new-window"#),
            Some((
                r"C:\Program Files\VS Code\code.cmd".to_string(),
                vec!["--wait".to_string(), "--new-window".to_string()]
            ))
        );
        assert_eq!(parse_command_spec("'unterminated"), None);
        assert_eq!(normalize_editor_arg("-rf.txt"), "./-rf.txt");
        assert_eq!(normalize_editor_arg("my file.txt"), "my file.txt");
    }
}
