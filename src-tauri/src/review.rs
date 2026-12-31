//! Starts an interactive Claude Code review of a PR, in the local clone of its repo.

use crate::config::Config;
use crate::i18n::{current, Lang};
use crate::tr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// Looks for the local clone of a repo ("owner/repo"): first in the config,
/// then in the git folders under `clone_roots` (up to 3 levels deep).
pub fn find_clone(cfg: &Config, repo: &str) -> Option<PathBuf> {
    if let Some((_, p)) = cfg.clones.iter().find(|(r, _)| r.eq_ignore_ascii_case(repo)) {
        let p = expand(p);
        if p.is_dir() {
            return Some(p);
        }
    }
    cfg.clone_roots.iter().find_map(|root| search(&expand(root), repo, 3))
}

fn search(dir: &Path, repo: &str, depth: u32) -> Option<PathBuf> {
    if dir.join(".git").exists() && origin_matches(dir, repo) {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !name.starts_with('.') && !matches!(name, "node_modules" | "vendor" | "target" | "dist" | "build")
        })
        .collect();
    subdirs.sort();
    subdirs.into_iter().find_map(|d| search(&d, repo, depth - 1))
}

/// Reads the URL of the `origin` remote in `.git/config`, without running git.
fn origin_matches(dir: &Path, repo: &str) -> bool {
    let Ok(cfg) = std::fs::read_to_string(dir.join(".git/config")) else { return false };
    let mut in_origin = false;
    for line in cfg.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line == r#"[remote "origin"]"#;
        } else if in_origin {
            if let Some(url) = line.strip_prefix("url").map(|r| r.trim_start_matches([' ', '='])) {
                let url = url.trim().trim_end_matches('/').trim_end_matches(".git").to_lowercase();
                let repo = repo.to_lowercase();
                return url.ends_with(&format!("/{repo}")) || url.ends_with(&format!(":{repo}"));
            }
        }
    }
    false
}

fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => PathBuf::from(p),
    }
}

/// Starts the review in the chosen app: "claude", "iterm" or "terminal".
pub fn launch(app: &str, dir: &Path, prompt: &str, deny: &[String]) -> Result<(), String> {
    match app.to_lowercase().as_str() {
        "claude" => open_in_claude_app(dir, prompt),
        "terminal" => open_in_terminal("terminal", dir, prompt, deny),
        _ => open_in_terminal("iterm", dir, prompt, deny),
    }
}

/// Added to the prompt of grouped reviews in a terminal, which all work in the same folder.
pub fn shared_clone_rule(lang: Lang) -> &'static str {
    match lang {
        Lang::En => {
            " Important: other reviews are running at the same time in this same clone. Never switch branches \
             (no gh pr checkout) and do not change any file: read the code of the PR with gh pr diff, or git fetch then git show."
        }
        Lang::Fr => {
            " Important : d'autres reviews tournent en parallèle dans ce même clone. Ne change jamais de branche \
             (ni gh pr checkout) et ne modifie aucun fichier : lis le code de la PR avec gh pr diff, ou git fetch puis git show."
        }
    }
}

/// Has a Claude Code session on this PR started since `since`?
/// Claude Code creates the transcript as soon as the prompt is sent, with the prompt in its first lines.
pub fn started_since(url: &str, since: SystemTime) -> bool {
    started_in(&expand("~/.claude/projects"), url, since)
}

fn started_in(projects: &Path, url: &str, since: SystemTime) -> bool {
    let dirs = std::fs::read_dir(projects).into_iter().flatten().flatten();
    dirs.flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
        .filter(|f| f.path().extension().is_some_and(|e| e == "jsonl"))
        .filter(|f| f.metadata().and_then(|m| m.created()).is_ok_and(|c| c >= since))
        .any(|f| {
            let mut head = vec![];
            let _ = std::fs::File::open(f.path()).and_then(|h| h.take(64 * 1024).read_to_end(&mut head));
            mentions(&String::from_utf8_lossy(&head), url)
        })
}

/// L'URL exacte : « …/pull/12 » ne doit pas reconnaître « …/pull/123 ».
fn mentions(text: &str, url: &str) -> bool {
    text.match_indices(url).any(|(i, _)| !text[i + url.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// Opens a new Code session in the Claude app, on `dir`, with the prompt prefilled.
/// Link `claude://code/new?q=…&folder=…`: supported by the app but not documented.
/// The `--disallowedTools` rules cannot go through this link.
fn open_in_claude_app(dir: &Path, prompt: &str) -> Result<(), String> {
    let url = format!(
        "claude://code/new?q={}&folder={}",
        percent_encode(prompt),
        percent_encode(&dir.to_string_lossy())
    );
    let out = Command::new("open").arg(&url).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(tr!(current(), "Could not open the Claude app: {}", "Impossible d'ouvrir l'app Claude : {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Opens a new tab (iTerm2 or Terminal) in `dir` and starts the review there.
/// `deny`: rules given to `--disallowedTools`, after the prompt (the option takes several values).
fn open_in_terminal(terminal: &str, dir: &Path, prompt: &str, deny: &[String]) -> Result<(), String> {
    // A line break would send the message too early.
    let prompt = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut shell = format!("cd {} && claude {}", sh_quote(&dir.to_string_lossy()), sh_quote(&prompt));
    if !deny.is_empty() {
        shell.push_str(" --disallowedTools");
        for rule in deny {
            shell.push(' ');
            shell.push_str(&sh_quote(rule));
        }
    }
    let cmd = shell.replace('\\', "\\\\").replace('"', "\\\"");
    let script = if terminal.eq_ignore_ascii_case("terminal") {
        format!("tell application \"Terminal\"\n  activate\n  do script \"{cmd}\"\nend tell")
    } else {
        // iTerm2: new tab in the current window, or a new window if there is none.
        format!(
            "tell application \"iTerm\"\n  activate\n  if (count of windows) = 0 then\n    create window with default profile\n  else\n    tell current window to create tab with default profile\n  end if\n  tell current session of current window to write text \"{cmd}\"\nend tell"
        )
    };
    let out = Command::new("osascript").arg("-e").arg(script).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(tr!(current(), "Could not open {}: {}", "Impossible d'ouvrir {} : {}", terminal, String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'\''"#))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn detects_the_sent_review() {
        let root = std::env::temp_dir().join(format!("pr-radar-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("projet")).unwrap();
        let before = SystemTime::now() - Duration::from_secs(5);
        std::fs::write(root.join("projet/s.jsonl"), "{}\n{\"content\":\"/code-review https://github.com/o/r/pull/123 Consignes\"}").unwrap();
        let found = |url: &str, since| started_in(&root, url, since);
        assert!(found("https://github.com/o/r/pull/123", before));
        assert!(!found("https://github.com/o/r/pull/12", before));
        // An older session on the same PR does not count.
        assert!(!found("https://github.com/o/r/pull/123", SystemTime::now() + Duration::from_secs(5)));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
