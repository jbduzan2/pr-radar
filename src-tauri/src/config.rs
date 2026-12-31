use crate::i18n::{self, Lang};
use crate::tr;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// User settings: a JSON file, read again at each check.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// "en", "fr" or "auto" (the system language).
    pub language: String,
    /// The first-launch setup was completed or skipped.
    pub onboarded: bool,
    /// Followed repos, as "owner/repo". Empty = only the PRs that involve you.
    pub repos: Vec<String>,
    /// Number of approvals from which a PR no longer needs you.
    pub required_approvals: u32,
    /// Time between two checks.
    pub poll_interval_minutes: u64,
    /// Also count reviews requested from one of your GitHub teams.
    pub include_team_requests: bool,
    /// Show drafts in the lists of PRs to review.
    pub show_drafts: bool,
    /// macOS notifications when a PR enters a view.
    pub notify: bool,
    /// Ignored authors (bots, etc.), except for your own PRs.
    pub ignore_authors: Vec<String>,
    /// Prompt sent to Claude Code to review a PR ({url} = link to the PR).
    /// Empty = the built-in prompt, in the current language.
    pub review_prompt: String,
    /// Where to open the review: "claude" (Claude app, Code tab), "iterm" (iTerm2)
    /// or "terminal" (macOS Terminal).
    #[serde(alias = "review_terminal")]
    pub review_app: String,
    /// Also open the PR in the browser when its review starts.
    pub review_opens_pr: bool,
    /// Commands forbidden during a review (Claude Code `--disallowedTools` rules): everything that
    /// writes to GitHub. Only applies to reviews opened in a terminal.
    pub review_disallowed_tools: Vec<String>,
    /// Folders in which to look for local clones.
    pub clone_roots: Vec<String>,
    /// Clones picked by hand: "owner/repo" → folder.
    pub clones: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            onboarded: false,
            repos: vec![],
            required_approvals: 2,
            poll_interval_minutes: 5,
            include_team_requests: true,
            show_drafts: false,
            notify: true,
            ignore_authors: vec!["dependabot".into(), "renovate".into()],
            review_prompt: String::new(),
            review_app: "claude".into(),
            review_opens_pr: true,
            review_disallowed_tools: default_review_deny(),
            clone_roots: ["~/Developer", "~/Projects", "~/code", "~/src", "~/workspace"].map(String::from).to_vec(),
            clones: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn lang(&self) -> Lang {
        Lang::resolve(&self.language)
    }

    /// First launch: nothing chosen yet.
    pub fn needs_setup(&self) -> bool {
        !self.onboarded && self.repos.is_empty()
    }

    /// The review prompt for a PR.
    pub fn prompt_for(&self, url: &str) -> String {
        let prompt = if self.review_prompt.trim().is_empty() { default_review_prompt(self.lang()) } else { &self.review_prompt };
        prompt.replace("{url}", url)
    }
}

pub fn default_review_prompt(lang: Lang) -> &'static str {
    match lang {
        Lang::En => include_str!("../prompts/review.en.txt").trim_end(),
        Lang::Fr => include_str!("../prompts/review.fr.txt").trim_end(),
    }
}

/// The settings that the panel edits. The rest is only in the file.
#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    pub language: String,
    pub repos: Vec<String>,
    pub required_approvals: u32,
    pub poll_interval_minutes: u64,
    pub include_team_requests: bool,
    pub show_drafts: bool,
    pub notify: bool,
    pub ignore_authors: Vec<String>,
    pub review_prompt: String,
    pub review_app: String,
    pub review_opens_pr: bool,
    pub clone_roots: Vec<String>,
}

impl Settings {
    /// Copies the settings into `cfg`, or says what is wrong and changes nothing.
    pub fn apply(self, cfg: &mut Config) -> Result<(), String> {
        let lang = Lang::resolve(&self.language);
        if self.required_approvals == 0 || self.poll_interval_minutes == 0 {
            return Err(tr!(lang, "Approvals and check interval must be at least 1.", "Les approbations et l'intervalle doivent valoir au moins 1."));
        }
        let prompt = self.review_prompt.trim();
        // The built-in prompt is stored as empty: it then follows the language and the app updates.
        let builtin = [Lang::En, Lang::Fr].iter().any(|l| prompt == default_review_prompt(*l));
        if !builtin && !prompt.is_empty() && !prompt.contains("{url}") {
            return Err(tr!(lang, "The review prompt must contain {{url}}, which is replaced by the link to the PR.", "Le prompt de review doit contenir {{url}}, remplacé par le lien de la PR."));
        }
        cfg.review_prompt = if builtin { String::new() } else { prompt.to_string() };
        cfg.language = self.language;
        cfg.repos = clean(self.repos);
        cfg.repos.sort_by_key(|r| r.to_lowercase());
        cfg.required_approvals = self.required_approvals;
        cfg.poll_interval_minutes = self.poll_interval_minutes;
        cfg.include_team_requests = self.include_team_requests;
        cfg.show_drafts = self.show_drafts;
        cfg.notify = self.notify;
        cfg.ignore_authors = clean(self.ignore_authors);
        cfg.review_app = self.review_app;
        cfg.review_opens_pr = self.review_opens_pr;
        cfg.clone_roots = clean(self.clone_roots);
        cfg.onboarded = true;
        Ok(())
    }
}

/// Trims the entries and drops the empty ones.
fn clean(list: Vec<String>) -> Vec<String> {
    list.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

/// Reads the config; creates it with the default values if it does not exist.
pub fn load(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        save(path, &Config::default())?;
    }
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let cfg: Config = serde_json::from_str(&raw)
        .map_err(|e| tr!(i18n::current(), "Invalid config ({}): {}", "Config invalide ({}) : {}", path.display(), e))?;
    i18n::set_current(cfg.lang());
    Ok(cfg)
}

pub fn save(path: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(cfg).unwrap();
    std::fs::write(path, json).map_err(|e| e.to_string())
}

/// Blocks writes to GitHub, not reads: the review must be able to read the PR and its comments.
pub fn default_review_deny() -> Vec<String> {
    let mut rules: Vec<String> = [
        // gh commands that change a PR or an issue.
        "gh pr comment *", "gh pr review *", "gh pr edit *", "gh pr merge *", "gh pr close *",
        "gh pr ready *", "gh issue comment *",
        // gh api with an explicit method (POST, PATCH, PUT, DELETE…).
        "gh api *-X *", "gh api *--method *",
        // GraphQL mutations (read queries stay allowed).
        "gh api graphql *mutation*",
    ]
    .iter()
    .map(|r| format!("Bash({r})"))
    .collect();
    // gh api REST with fields or a body: an implicit POST.
    for path in ["repos/", "/repos/"] {
        for flag in ["-f", "-F", "--field", "--raw-field", "--input"] {
            rules.push(format!("Bash(gh api {path}* {flag} *)"));
        }
    }
    // Tools of a GitHub MCP server, if there is one.
    rules.push("mcp__github__*".into());
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(prompt: &str) -> Settings {
        Settings {
            language: "en".into(),
            repos: vec![" b/two ".into(), "".into(), "A/one".into()],
            required_approvals: 1,
            poll_interval_minutes: 5,
            include_team_requests: true,
            show_drafts: false,
            notify: true,
            ignore_authors: vec![],
            review_prompt: prompt.into(),
            review_app: "terminal".into(),
            review_opens_pr: true,
            clone_roots: vec!["~/code".into()],
        }
    }

    #[test]
    fn settings_are_cleaned_and_end_the_setup() {
        let mut cfg = Config::default();
        assert!(cfg.needs_setup());
        settings("Review {url}").apply(&mut cfg).unwrap();
        assert_eq!(cfg.repos, vec!["A/one", "b/two"]);
        assert_eq!(cfg.prompt_for("U"), "Review U");
        assert!(!cfg.needs_setup());
    }

    #[test]
    fn invalid_settings_change_nothing() {
        let mut cfg = Config::default();
        assert!(settings("no link here").apply(&mut cfg).is_err());
        assert!(Settings { required_approvals: 0, ..settings("") }.apply(&mut cfg).is_err());
        assert!(cfg.needs_setup());
    }

    #[test]
    fn builtin_prompt_follows_the_language() {
        let mut cfg = Config::default();
        settings(default_review_prompt(Lang::Fr)).apply(&mut cfg).unwrap();
        assert_eq!(cfg.review_prompt, "");
        assert!(cfg.prompt_for("U").starts_with("Review the PR U."));
        cfg.language = "fr".into();
        assert!(cfg.prompt_for("U").starts_with("Fais la review de la PR U."));
        // A line break would send the message too early in a terminal.
        for l in [Lang::En, Lang::Fr] {
            assert!(!default_review_prompt(l).contains('\n') && default_review_prompt(l).contains("{url}"));
        }
    }

    #[test]
    fn old_config_files_still_load() {
        let cfg: Config = serde_json::from_str(r#"{"repos":["o/r"],"review_terminal":"iterm"}"#).unwrap();
        assert_eq!((cfg.review_app.as_str(), cfg.language.as_str(), cfg.needs_setup()), ("iterm", "auto", false));
    }
}
