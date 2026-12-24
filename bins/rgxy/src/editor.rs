// SPDX-License-Identifier: AGPL-3.0-only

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

/// Returns whether `(program, args)` invokes a terminal-bound text editor
/// that needs the TUI to suspend raw mode and leave the alternate screen.
pub fn is_terminal_editor_cmd(program: &str, args: &[String]) -> bool {
    let file_name = std::path::Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program);
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".cmd"))
        .unwrap_or(file_name)
        .to_ascii_lowercase();
    match stem.as_str() {
        "vi" | "vim" | "nvim" | "nano" | "hx" | "helix" | "micro" | "joe" | "pico" | "kak"
        | "ed" | "ne" | "mcedit" => true,
        "emacs" => args.iter().any(|a| a == "-nw" || a == "--no-window-system"),
        _ => false,
    }
}

/// Returns whether the currently configured `$VISUAL`/`$EDITOR` command is terminal-bound.
pub fn is_current_terminal_editor() -> bool {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let (program, args) = resolve_command(visual.as_deref(), editor.as_deref(), cfg!(windows));
    is_terminal_editor_cmd(&program, &args)
}

/// Build editor-specific arguments to open `safe_path` at 1-based `line`.
pub fn editor_line_args(program: &str, safe_path: &str, line: u32) -> Vec<String> {
    if line <= 1 {
        return vec![safe_path.to_string()];
    }
    let file_name = std::path::Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program);
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".cmd"))
        .unwrap_or(file_name)
        .to_ascii_lowercase();
    match stem.as_str() {
        "code" | "code-insiders" | "cursor" | "codium" | "windsurf" => {
            vec![String::from("--goto"), format!("{safe_path}:{line}")]
        }
        "zed" | "subl" | "sublime_text" | "hx" | "helix" | "kate" | "lapce" => {
            vec![format!("{safe_path}:{line}")]
        }
        "vi" | "vim" | "nvim" | "nano" | "emacs" | "micro" | "kak" | "joe" => {
            vec![format!("+{line}"), safe_path.to_string()]
        }
        "notepad++" => vec![format!("-n{line}"), safe_path.to_string()],
        _ => vec![safe_path.to_string()],
    }
}

/// Spawns the resolved editor detached on `path` at 1-based `line` without blocking the UI thread.
pub fn launch_at_line(path: &str, line: u32) -> Result<(), String> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let (program, args) = resolve_command(visual.as_deref(), editor.as_deref(), cfg!(windows));
    let safe_path = normalize_editor_arg(path);
    let target_args = editor_line_args(&program, &safe_path, line);
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .args(&target_args)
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

/// Spawns the resolved editor detached on `path` without blocking the UI thread.
pub fn launch(path: &str) -> Result<(), String> {
    launch_at_line(path, 0)
}

/// Runs the configured editor in the foreground inheriting the terminal's stdio.
pub fn launch_foreground(path: &str) -> Result<(), String> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let (program, args) = resolve_command(visual.as_deref(), editor.as_deref(), cfg!(windows));
    let safe_path = normalize_editor_arg(path);
    let status = Command::new(&program)
        .args(&args)
        .arg(&safe_path)
        .status()
        .map_err(|e| format!("{program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program}: exited with {status}"))
    }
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
        assert!(is_terminal_editor_cmd("vim", &[]));
        assert!(is_terminal_editor_cmd("/usr/bin/nvim", &[]));
        assert!(is_terminal_editor_cmd("emacs", &[String::from("-nw")]));
        assert!(!is_terminal_editor_cmd("emacs", &[]));
        assert!(!is_terminal_editor_cmd("code", &[String::from("--wait")]));
        assert_eq!(
            editor_line_args("code.cmd", "foo.rs", 42),
            vec!["--goto".to_string(), "foo.rs:42".to_string()]
        );
        assert_eq!(
            editor_line_args("/usr/bin/nvim", "foo.rs", 42),
            vec!["+42".to_string(), "foo.rs".to_string()]
        );
        assert_eq!(
            editor_line_args("zed", "foo.rs", 42),
            vec!["foo.rs:42".to_string()]
        );
        assert_eq!(
            editor_line_args("notepad", "foo.rs", 42),
            vec!["foo.rs".to_string()]
        );
    }
}
