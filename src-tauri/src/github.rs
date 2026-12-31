//! Access to the GitHub GraphQL API, with the token of the `gh` CLI.

use crate::i18n::current;
use crate::tr;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::process::Command;

const ENDPOINT: &str = "https://api.github.com/graphql";
/// At most 300 PRs per search (3 pages of 100), the most recently updated ones.
const MAX_PAGES: usize = 3;
/// PRs whose details are read by one query, and queries sent at the same time.
const DETAILS_BATCH: usize = 20;
const PARALLEL: usize = 6;
const REPO_FIELDS: &str = "nameWithOwner description pushedAt pullRequests(states: OPEN) { totalCount }";
const REPO_PAGE: &str =
    "pageInfo { hasNextPage endCursor } nodes { nameWithOwner description pushedAt pullRequests(states: OPEN) { totalCount } }";

/// Gets the token: environment variables, else `gh auth token`.
/// An app started from the Finder does not have the shell's PATH, hence the fixed paths.
pub fn token() -> Result<String, String> {
    for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(t) = std::env::var(var) {
            if !t.trim().is_empty() {
                return Ok(t.trim().to_string());
            }
        }
    }
    let mut installed = false;
    for gh in ["gh", "/opt/homebrew/bin/gh", "/usr/local/bin/gh"] {
        if let Ok(out) = Command::new(gh).args(["auth", "token"]).output() {
            installed = true;
            if out.status.success() {
                let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !t.is_empty() {
                    return Ok(t);
                }
            }
        }
    }
    Err(if installed {
        tr!(current(), "Not signed in to GitHub: run `gh auth login` in a terminal.", "Pas connecté à GitHub : lance `gh auth login` dans un terminal.")
    } else {
        tr!(current(), "GitHub CLI not found: install it (`brew install gh`), then run `gh auth login`.", "GitHub CLI introuvable : installe-la (`brew install gh`), puis lance `gh auth login`.")
    })
}

pub struct Client {
    http: reqwest::Client,
    token: String,
}

impl Client {
    pub fn new(token: String) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("pr-radar")
            .timeout(std::time::Duration::from_secs(60))
            // Do not reuse a connection left idle (sleep, network change).
            .pool_idle_timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("HTTP client");
        Self { http, token }
    }

    /// GraphQL query, with up to 3 tries on transient errors
    /// (network, timeout, GitHub 502/503/504…).
    async fn query(&self, query: &str, variables: Value) -> Result<Value, String> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.query_once(query, &variables).await {
                Ok(v) => return Ok(v),
                Err((msg, transient)) if transient && attempt < 3 => {
                    crate::log(&format!("try {attempt} failed, trying again: {msg}"));
                    tokio::time::sleep(std::time::Duration::from_secs(2 * attempt)).await;
                }
                Err((msg, _)) => return Err(msg),
            }
        }
    }

    /// One query. On error, also says whether it is worth retrying.
    async fn query_once(&self, query: &str, variables: &Value) -> Result<Value, (String, bool)> {
        let res = self
            .http
            .post(ENDPOINT)
            .bearer_auth(&self.token)
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .map_err(|e| (tr!(current(), "Network: {}", "Réseau : {}", error_chain(&e)), !is_cert_error(&e)))?;
        let status = res.status();
        let body: Value = res.json().await.map_err(|e| (tr!(current(), "Unreadable response: {}", "Réponse illisible : {}", e), true))?;
        if !status.is_success() {
            return Err((format!("GitHub {status}: {}", body["message"]), status.is_server_error()));
        }
        if let Some(errors) = body.get("errors").and_then(|e| e.as_array()) {
            if !errors.is_empty() && body["data"].is_null() {
                return Err((format!("GraphQL: {}", errors[0]["message"]), false));
            }
        }
        Ok(body["data"].clone())
    }

    pub async fn whoami(&self) -> Result<(String, Vec<String>), String> {
        let data = self.query("query { viewer { login } }", json!({})).await?;
        let login = data["viewer"]["login"].as_str().unwrap_or_default().to_string();
        let teams_q = r#"query($login: String!) {
          viewer { organizations(first: 50) { nodes { login
            teams(first: 100, userLogins: [$login]) { nodes { slug } } } } } }"#;
        let mut teams = vec![];
        // Teams are a bonus: ignore the error if the organization restricts access.
        if let Ok(d) = self.query(teams_q, json!({ "login": login })).await {
            for org in d["viewer"]["organizations"]["nodes"].as_array().into_iter().flatten() {
                let o = org["login"].as_str().unwrap_or_default();
                for t in org["teams"]["nodes"].as_array().into_iter().flatten() {
                    teams.push(format!("{o}/{}", t["slug"].as_str().unwrap_or_default()));
                }
            }
        }
        Ok((login, teams))
    }

    /// Every repo the user can pick from: their own, those they collaborate on, and those of their
    /// organizations. Not archived, most active first.
    pub async fn list_repos(&self) -> Result<Vec<RepoInfo>, String> {
        let mine = format!(
            r#"query($cursor: String) {{ viewer {{
              repositories(first: 100, after: $cursor, isArchived: false, affiliations: [OWNER, COLLABORATOR],
                ownerAffiliations: [OWNER, COLLABORATOR], orderBy: {{ field: PUSHED_AT, direction: DESC }}) {{ {REPO_PAGE} }} }} }}"#
        );
        let of_org = format!(
            r#"query($org: String!, $cursor: String) {{ organization(login: $org) {{
              repositories(first: 100, after: $cursor, isArchived: false, orderBy: {{ field: PUSHED_AT, direction: DESC }}) {{ {REPO_PAGE} }} }} }}"#
        );
        let mut repos = self.repo_pages(&mine, "viewer", None).await?;
        let orgs = self.query("query { viewer { organizations(first: 50) { nodes { login } } } }", json!({})).await?;
        for org in orgs["viewer"]["organizations"]["nodes"].as_array().into_iter().flatten() {
            let login = org["login"].as_str().unwrap_or_default();
            // One organization that refuses access (SSO, restricted token) must not hide the others.
            match self.repo_pages(&of_org, "organization", Some(login)).await {
                Ok(found) => repos.extend(found),
                Err(e) => crate::log(&format!("repos of {login} not available: {e}")),
            }
        }
        repos.sort_by(|a, b| b.pushed_at.cmp(&a.pushed_at));
        let mut known = std::collections::HashSet::new();
        repos.retain(|r| known.insert(r.name.to_lowercase()));
        Ok(repos)
    }

    async fn repo_pages(&self, query: &str, root: &str, org: Option<&str>) -> Result<Vec<RepoInfo>, String> {
        let mut repos = vec![];
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let vars = match org {
                Some(org) => json!({ "org": org, "cursor": cursor }),
                None => json!({ "cursor": cursor }),
            };
            let d = self.query(query, vars).await?;
            let r = &d[root]["repositories"];
            repos.extend(r["nodes"].as_array().into_iter().flatten().filter_map(RepoInfo::from_node));
            if r["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
                break;
            }
            cursor = r["pageInfo"]["endCursor"].as_str().map(String::from);
        }
        Ok(repos)
    }

    /// Any repo by name ("owner/repo"), to follow one that is not in `list_repos`.
    pub async fn repo(&self, name: &str) -> Result<RepoInfo, String> {
        let not_found = || tr!(current(), "Repo not found, or no access: {}", "Repo introuvable, ou sans accès : {}", name);
        let (owner, repo) = name.split_once('/').ok_or_else(not_found)?;
        let q = format!("query($owner: String!, $repo: String!) {{ repository(owner: $owner, name: $repo) {{ {REPO_FIELDS} }} }}");
        // GitHub answers with `repository: null` and an error: `query` returns the data as is.
        let d = self.query(&q, json!({ "owner": owner, "repo": repo })).await?;
        RepoInfo::from_node(&d["repository"]).ok_or_else(not_found)
    }

    /// Merge state of my open PRs, by id. A separate query: GitHub computes these fields
    /// on demand, and asking for them on every followed PR would double the length of a check.
    pub async fn my_merge_info(&self) -> Result<HashMap<String, MergeInfo>, String> {
        let q = r#"query($cursor: String) {
          search(query: "is:pr is:open archived:false author:@me", type: ISSUE, first: 50, after: $cursor) {
            pageInfo { hasNextPage endCursor }
            nodes { ... on PullRequest { id mergeable mergeStateStatus reviewDecision } } } }"#;
        let mut out = HashMap::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let d = self.query(q, json!({ "cursor": cursor })).await?;
            for n in d["search"]["nodes"].as_array().into_iter().flatten() {
                if let (Some(id), Ok(info)) = (n["id"].as_str(), serde_json::from_value(n.clone())) {
                    out.insert(id.to_string(), info);
                }
            }
            if d["search"]["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
                break;
            }
            cursor = d["search"]["pageInfo"]["endCursor"].as_str().map(String::from);
        }
        Ok(out)
    }

    /// Runs the searches and merges their PRs without duplicates. In two steps, because the details are
    /// slow to compute for GitHub: the ids first, then the details by batches, several at a time.
    pub async fn search_prs(&self, searches: &[String]) -> Result<Found, String> {
        let found: Vec<(Vec<String>, bool)> =
            stream::iter(searches.to_vec()).map(|q| self.search_ids(q)).buffer_unordered(PARALLEL).try_collect().await?;
        let truncated = found.iter().any(|(_, more)| *more);
        let ids: BTreeSet<String> = found.into_iter().flat_map(|(ids, _)| ids).collect();
        let ids: Vec<String> = ids.into_iter().collect();

        let batches: Vec<Vec<String>> = ids.chunks(DETAILS_BATCH).map(<[String]>::to_vec).collect();
        let batches: Vec<Value> = stream::iter(batches)
            .map(|ids| self.query(PR_QUERY, json!({ "ids": ids })))
            .buffer_unordered(PARALLEL)
            .try_collect()
            .await?;
        let mut prs = vec![];
        for node in batches.iter().flat_map(|d| d["nodes"].as_array().into_iter().flatten()) {
            // Null when the PR is out of reach.
            if node.get("id").is_none() {
                continue;
            }
            match serde_json::from_value::<PullRequest>(node.clone()) {
                Ok(pr) => prs.push(pr),
                Err(e) => crate::log(&format!("PR skipped: {e}")),
            }
        }
        let rate = batches.iter().filter_map(|d| d["rateLimit"]["remaining"].as_i64()).min();
        Ok(Found { prs, rate, truncated })
    }

    /// Ids of the PRs of a search, and whether it had more than the limit.
    async fn search_ids(&self, search: String) -> Result<(Vec<String>, bool), String> {
        let q = r#"query($q: String!, $cursor: String) { search(query: $q, type: ISSUE, first: 100, after: $cursor) {
          pageInfo { hasNextPage endCursor } nodes { ... on PullRequest { id } } } }"#;
        let mut ids = vec![];
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let d = self.query(q, json!({ "q": search, "cursor": cursor })).await?;
            let found = &d["search"];
            ids.extend(found["nodes"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str().map(String::from)));
            if found["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
                return Ok((ids, false));
            }
            cursor = found["pageInfo"]["endCursor"].as_str().map(String::from);
        }
        Ok((ids, true))
    }
}

const PR_QUERY: &str = r#"
query($ids: [ID!]!) {
  rateLimit { remaining }
  nodes(ids: $ids) {
    ... on PullRequest {
      id number title url isDraft createdAt updatedAt additions deletions changedFiles
      baseRefName
      author { login }
      repository { nameWithOwner }
      reviewRequests(first: 20) { nodes { requestedReviewer {
        __typename
        ... on User { login }
        ... on Team { slug organization { login } }
      } } }
      latestOpinionatedReviews(first: 30) { nodes { author { login } state submittedAt } }
      reviews(last: 40) { nodes { author { login } state submittedAt } }
      commits(last: 1) { nodes { commit { committedDate statusCheckRollup { state } } } }
      reviewThreads(first: 60) { nodes {
        isResolved path
        comments(first: 40) { nodes { author { login } createdAt url bodyText reactionGroups { content createdAt viewerHasReacted reactors { totalCount } } } }
      } }
      comments(last: 30) { nodes { author { login } createdAt url bodyText reactionGroups { content createdAt viewerHasReacted reactors { totalCount } } } }
    }
  }
}"#;

/// Result of the searches.
pub struct Found {
    pub prs: Vec<PullRequest>,
    /// GitHub requests left this hour.
    pub rate: Option<i64>,
    /// A search had more PRs than the limit.
    pub truncated: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    pub name: String,
    pub description: Option<String>,
    pub pushed_at: Option<String>,
    pub open_prs: i64,
}

impl RepoInfo {
    fn from_node(n: &Value) -> Option<Self> {
        Some(RepoInfo {
            name: n["nameWithOwner"].as_str()?.to_string(),
            description: n["description"].as_str().map(String::from),
            pushed_at: n["pushedAt"].as_str().map(String::from),
            open_prs: n["pullRequests"]["totalCount"].as_i64().unwrap_or(0),
        })
    }
}

// ----- Model (deserialized from the GraphQL response) -----

#[derive(Debug, Clone, Deserialize)]
pub struct Actor {
    pub login: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Nodes<T> {
    pub nodes: Vec<T>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeInfo {
    /// MERGEABLE, CONFLICTING ou UNKNOWN (calcul en cours chez GitHub).
    pub mergeable: Option<String>,
    /// CLEAN, BLOCKED, BEHIND, UNSTABLE…
    pub merge_state_status: Option<String>,
    pub review_decision: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub id: String,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub is_draft: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub additions: u32,
    #[serde(default)]
    pub deletions: u32,
    #[serde(default)]
    pub changed_files: u32,
    /// Filled separately, for my PRs only (see `my_merge_info`).
    #[serde(skip)]
    pub merge: MergeInfo,
    #[serde(default)]
    pub base_ref_name: String,
    pub author: Option<Actor>,
    pub repository: Repo,
    pub review_requests: Nodes<ReviewRequest>,
    pub latest_opinionated_reviews: Nodes<Review>,
    pub reviews: Nodes<Review>,
    pub commits: Nodes<CommitNode>,
    pub review_threads: Nodes<Thread>,
    pub comments: Nodes<Comment>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    pub name_with_owner: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewRequest {
    pub requested_reviewer: Option<Reviewer>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "__typename")]
pub enum Reviewer {
    User { login: String },
    Team { slug: String, organization: Actor },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub author: Option<Actor>,
    pub state: String,
    pub submitted_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitNode {
    pub commit: Commit,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub committed_date: String,
    pub status_check_rollup: Option<Rollup>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rollup {
    pub state: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub is_resolved: bool,
    pub path: Option<String>,
    pub comments: Nodes<Comment>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub author: Option<Actor>,
    pub created_at: String,
    pub url: String,
    pub body_text: String,
    #[serde(default)]
    pub reaction_groups: Vec<ReactionGroup>,
}

/// Reactions of one type (👍, ❤️…) on a comment.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactionGroup {
    pub content: String,
    pub created_at: Option<String>,
    pub viewer_has_reacted: bool,
    pub reactors: Count,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Count {
    pub total_count: u32,
}

pub fn login_of(a: &Option<Actor>) -> &str {
    a.as_ref().map(|a| a.login.as_str()).unwrap_or("ghost")
}

/// Certificate error: retrying is useless.
fn is_cert_error(e: &reqwest::Error) -> bool {
    let m = error_chain(e).to_lowercase();
    m.contains("certificate") || m.contains("certificat")
}

/// Error message with its causes (reqwest hides the real one: DNS, TLS, timeout…).
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        msg.push_str(&format!(" → {s}"));
        src = s.source();
    }
    msg
}
