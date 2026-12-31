//! The rules: which PRs deserve your attention, and in which view.

use crate::config::Config;
use crate::i18n::Lang;
use crate::tr;
use crate::github::{login_of, Comment, PullRequest, Reviewer};
use serde::Serialize;

/// Summary of a PR, sent to the interface.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pr {
    pub id: String,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub repo: String,
    pub author: String,
    pub is_draft: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_commit_at: Option<String>,
    pub approvals: u32,
    pub changes_requested: bool,
    /// At least one review by someone other than the author (to unblock those first).
    pub has_review: bool,
    pub reviewers: Vec<String>,
    pub ci: Option<String>,
    pub in_team_repos: bool,
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
    pub base: String,
    /// Progress towards the merge, for my PRs only ("Status" tab).
    pub progress: Option<Progress>,
}

/// Where one of my PRs stands. For information only: no entry, no notification, no counter.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub stage: Stage,
    /// What is missing before the merge.
    pub missing: Vec<String>,
    pub unresolved_threads: usize,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    Ready,
    /// My turn: conflicts, failing CI, changes requested… Not the discussion threads,
    /// which are only displayed.
    Todo,
    /// Waiting for a review, the CI or GitHub.
    Waiting,
    Draft,
}

/// An entry in a view. A PR can appear in several views.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    /// Stable identifier: a new key triggers a notification.
    pub key: String,
    pub view: View,
    pub pr_id: String,
    pub reason: String,
    pub detail: Option<String>,
    pub url: String,
    /// Date of the event that put the PR here.
    pub event_at: String,
    /// Does it need an action (counted in the menu bar)?
    pub actionable: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum View {
    ToReview,
    ToRereview,
    Replies,
    Mine,
    Waiting,
}

pub fn classify(prs: &[PullRequest], me: &str, my_teams: &[String], cfg: &Config) -> (Vec<Pr>, Vec<Item>) {
    let me_l = me.to_lowercase();
    let is_me = |l: &str| l.to_lowercase() == me_l;
    let lang = cfg.lang();
    let repos: Vec<String> = cfg.repos.iter().map(|r| r.to_lowercase()).collect();
    let ignored: Vec<String> = cfg.ignore_authors.iter().map(|a| a.to_lowercase()).collect();

    let mut out_prs = vec![];
    let mut items = vec![];

    for pr in prs {
        let author = login_of(&pr.author).to_string();
        let mine = is_me(&author);
        let repo = pr.repository.name_with_owner.clone();
        let in_team_repos = repos.is_empty() || repos.contains(&repo.to_lowercase());
        let author_l = author.to_lowercase().replace("[bot]", "");
        if !mine && ignored.iter().any(|i| author_l == *i) {
            continue;
        }

        // Current opinions (last one of each reviewer), author excluded.
        let opinions: Vec<_> = pr
            .latest_opinionated_reviews
            .nodes
            .iter()
            .filter(|r| login_of(&r.author) != author)
            .collect();
        let approvals = opinions.iter().filter(|r| r.state == "APPROVED").count() as u32;
        let changes_requested = opinions.iter().any(|r| r.state == "CHANGES_REQUESTED");
        let submitted: Vec<_> = pr
            .reviews
            .nodes
            .iter()
            .filter(|r| r.state != "PENDING" && login_of(&r.author) != author)
            .collect();
        let has_review = !opinions.is_empty() || !submitted.is_empty();
        let mut reviewers: Vec<String> = submitted.iter().map(|r| login_of(&r.author).to_string()).collect();
        reviewers.sort();
        reviewers.dedup();

        let last_commit = pr.commits.nodes.last().map(|c| &c.commit);
        let last_commit_at = last_commit.map(|c| c.committed_date.clone());
        let ci = last_commit.and_then(|c| c.status_check_rollup.as_ref()).map(|r| r.state.clone());

        let my_last_review = submitted
            .iter()
            .filter(|r| is_me(login_of(&r.author)))
            .filter_map(|r| r.submitted_at.as_ref().map(|d| (d.clone(), r.state.clone())))
            .max_by(|a, b| a.0.cmp(&b.0));

        // Requested from me directly, or from one of my teams.
        let mut requested_me = false;
        let mut via_team = None;
        for req in &pr.review_requests.nodes {
            match &req.requested_reviewer {
                Some(Reviewer::User { login }) if is_me(login) => requested_me = true,
                Some(Reviewer::Team { slug, organization }) if cfg.include_team_requests => {
                    let t = format!("{}/{}", organization.login, slug);
                    if my_teams.iter().any(|m| m.eq_ignore_ascii_case(&t)) {
                        via_team.get_or_insert(slug.clone());
                    }
                }
                _ => {}
            }
        }

        let mut p = Pr {
            id: pr.id.clone(),
            number: pr.number,
            title: pr.title.clone(),
            url: pr.url.clone(),
            repo,
            author: author.clone(),
            is_draft: pr.is_draft,
            created_at: pr.created_at.clone(),
            updated_at: pr.updated_at.clone(),
            last_commit_at: last_commit_at.clone(),
            approvals,
            changes_requested,
            has_review,
            reviewers,
            ci: ci.clone(),
            in_team_repos,
            additions: pr.additions,
            deletions: pr.deletions,
            changed_files: pr.changed_files,
            base: pr.base_ref_name.clone(),
            progress: None,
        };
        let mut push = |view: View, key: String, reason: String, detail: Option<String>, url: &str, at: &str, actionable: bool| {
            items.push(Item {
                key,
                view,
                pr_id: pr.id.clone(),
                reason,
                detail,
                url: url.to_string(),
                event_at: at.to_string(),
                actionable,
            });
        };

        // Other people's reactions to my comments (review threads and conversation), on any PR.
        let my_comments = pr
            .review_threads
            .nodes
            .iter()
            .flat_map(|t| t.comments.nodes.iter())
            .chain(pr.comments.nodes.iter())
            .filter(|c| is_me(login_of(&c.author)));
        for c in my_comments {
            if let Some((summary, at)) = reactions_by_others(c) {
                // The key changes with each new reaction: new notification.
                push(View::Replies, format!("reaction:{}:{summary}", c.url), tr!(lang, "Reactions to your comment: {}", "Réactions à ton commentaire : {}", summary), Some(excerpt(&c.body_text)), &c.url, &at, true);
            }
        }

        if mine {
            let requested: Vec<String> = pr
                .review_requests
                .nodes
                .iter()
                .filter_map(|r| match &r.requested_reviewer {
                    Some(Reviewer::User { login }) => Some(login.clone()),
                    Some(Reviewer::Team { slug, .. }) => Some(slug.clone()),
                    _ => None,
                })
                .collect();
            let facts = MergeFacts {
                draft: p.is_draft,
                conflicting: pr.merge.mergeable.as_deref() == Some("CONFLICTING"),
                merge_state: pr.merge.merge_state_status.as_deref().unwrap_or("UNKNOWN"),
                review_required: pr.merge.review_decision.as_deref() == Some("REVIEW_REQUIRED"),
                changes_requested,
                ci: p.ci.as_deref(),
                missing_approvals: cfg.required_approvals.saturating_sub(approvals),
                requested: &requested,
                unresolved: pr.review_threads.nodes.iter().filter(|t| !t.is_resolved).count(),
            };
            p.progress = Some(progress(&facts, lang));
            // The key of an entry must not depend on the language.
            let missing = progress(&facts, Lang::En).missing.join(", ");
            mine_items(pr, &p, me, cfg, &missing, &mut push);
            out_prs.push(p);
            continue;
        }

        // To review: not enough approvals, and not a draft (unless the settings show them).
        let missing_approvals = approvals < cfg.required_approvals && (!pr.is_draft || cfg.show_drafts);

        // Overview: every PR of the followed repos without enough approvals.
        if missing_approvals && in_team_repos {
            let reason = if pr.is_draft { tr!(lang, "Draft", "Brouillon") } else { tr!(lang, "Waiting for review", "En attente de revue") };
            push(View::Waiting, format!("waiting:{}", pr.id), reason, None, &pr.url, &pr.created_at, false);
        }

        if missing_approvals {
            // `actionable` = it is addressed to you: counted in the menu bar and notified.
            let explicitly = requested_me || via_team.is_some();
            let team = via_team.as_ref().filter(|_| !requested_me).map(|t| tr!(lang, " (team {})", " (équipe {})", t)).unwrap_or_default();
            match &my_last_review {
                Some((at, state)) => {
                    let commits_since = last_commit_at.as_ref().is_some_and(|c| c > at);
                    let commit_at = last_commit_at.clone().unwrap_or(pr.updated_at.clone());
                    if explicitly {
                        push(View::ToRereview, format!("rereview:{}:{commit_at}", pr.id), tr!(lang, "New review requested{}", "Re-relecture demandée{}", team), None, &pr.url, &commit_at, true);
                    } else if state != "APPROVED" && commits_since {
                        push(View::ToRereview, format!("rereview:{}:{commit_at}", pr.id), tr!(lang, "New commits since your review", "Nouveaux commits depuis ta revue"), None, &pr.url, &commit_at, true);
                    }
                    // Else: already reviewed, nothing new, it is the author's turn.
                }
                None if explicitly => {
                    // Separate key for a draft: the PR shows up again when it becomes ready.
                    let kind = if pr.is_draft { "review-asked-draft" } else { "review-asked" };
                    push(View::ToReview, format!("{kind}:{}", pr.id), tr!(lang, "Review requested{}", "Revue demandée{}", team), None, &pr.url, &pr.created_at, true);
                }
                None if in_team_repos => {
                    push(View::ToReview, format!("review:{}", pr.id), tr!(lang, "Not reviewed by you yet", "Pas encore relue par toi"), None, &pr.url, &pr.created_at, false);
                }
                None => {}
            }
        }

        // Replies to my review comments (unresolved threads, last message by someone else).
        for th in &pr.review_threads.nodes {
            if th.is_resolved {
                continue;
            }
            let cs = &th.comments.nodes;
            let i_participated = cs.iter().any(|c| is_me(login_of(&c.author)));
            if let Some(last) = cs.last() {
                if i_participated && !is_me(login_of(&last.author)) {
                    let place = th.path.as_ref().map(|p| tr!(lang, " on {}", " sur {}", p)).unwrap_or_default();
                    let reason = tr!(lang, "{} replied{}", "{} a répondu{}", login_of(&last.author), place);
                    push(View::Replies, format!("reply:{}", last.url), reason, Some(excerpt(&last.body_text)), &last.url, &last.created_at, true);
                }
            }
        }
        // Mentions in the conversation, without a later reply from me.
        let mention = format!("@{}", me_l);
        let cs = &pr.comments.nodes;
        if let Some((idx, c)) = cs.iter().enumerate().rev().find(|(_, c)| !is_me(login_of(&c.author)) && c.body_text.to_lowercase().contains(&mention)) {
            let answered = cs[idx + 1..].iter().any(|c| is_me(login_of(&c.author)));
            if !answered {
                push(View::Replies, format!("reply:{}", c.url), tr!(lang, "{} mentioned you", "{} t'a mentionné", login_of(&c.author)), Some(excerpt(&c.body_text)), &c.url, &c.created_at, true);
            }
        }

        out_prs.push(p);
    }
    (out_prs, items)
}

struct MergeFacts<'a> {
    draft: bool,
    conflicting: bool,
    merge_state: &'a str,
    review_required: bool,
    changes_requested: bool,
    ci: Option<&'a str>,
    missing_approvals: u32,
    requested: &'a [String],
    unresolved: usize,
}

fn progress(f: &MergeFacts, lang: Lang) -> Progress {
    let plural = |n: usize| if n > 1 { "s" } else { "" };
    let mut todo = vec![];
    if f.conflicting {
        todo.push(tr!(lang, "Conflicts to resolve", "Conflits à résoudre"));
    }
    if f.changes_requested {
        todo.push(tr!(lang, "Changes requested", "Changements demandés"));
    }
    if matches!(f.ci, Some("FAILURE") | Some("ERROR")) {
        todo.push(tr!(lang, "CI failing", "CI en échec"));
    }
    if f.merge_state == "BEHIND" {
        todo.push(tr!(lang, "Branch to update", "Branche à mettre à jour"));
    }

    let mut waiting = vec![];
    if f.missing_approvals > 0 {
        let n = f.missing_approvals as usize;
        let who = if f.requested.is_empty() { String::new() } else { tr!(lang, " (requested from {})", " (demandé à {})", f.requested.join(", ")) };
        waiting.push(tr!(lang, "{} approval{} missing{}", "{0} approbation{1} manquante{1}{2}", n, plural(n), who));
    } else if f.review_required {
        waiting.push(tr!(lang, "GitHub still requires a review", "GitHub exige encore une revue"));
    }
    if matches!(f.ci, Some("PENDING") | Some("EXPECTED")) {
        waiting.push(tr!(lang, "CI running", "CI en cours"));
    }

    // Nothing known is missing: GitHub decides.
    if todo.is_empty() && waiting.is_empty() && !f.draft {
        match f.merge_state {
            "BLOCKED" if f.unresolved > 0 => waiting.push(tr!(lang, "{} thread{} to resolve", "{} fil{} à résoudre", f.unresolved, plural(f.unresolved))),
            "BLOCKED" => todo.push(tr!(lang, "Blocked by a GitHub rule", "Bloquée par une règle GitHub")),
            "UNKNOWN" => waiting.push(tr!(lang, "GitHub is checking whether it can be merged", "GitHub vérifie si elle peut être mergée")),
            _ => {}
        }
    }

    let stage = if f.draft {
        Stage::Draft
    } else if !todo.is_empty() {
        Stage::Todo
    } else if !waiting.is_empty() {
        Stage::Waiting
    } else {
        Stage::Ready
    };
    todo.extend(waiting);
    Progress { stage, missing: todo, unresolved_threads: f.unresolved }
}

/// My PRs: all listed, with what needs my action.
fn mine_items(pr: &PullRequest, p: &Pr, me: &str, cfg: &Config, missing: &str, push: &mut impl FnMut(View, String, String, Option<String>, &str, &str, bool)) {
    let is_me = |l: &str| l.eq_ignore_ascii_case(me);
    let lang = cfg.lang();
    let mut reasons = vec![];
    let mut latest = pr.updated_at.clone();
    let mut detail = None;
    let mut url = pr.url.clone();

    // Exact events behind the reasons: they make up the key, so that only a new event
    // (not a changed counter or label) triggers a notification.
    let mut facts: Vec<String> = vec![];
    if p.changes_requested {
        reasons.push(tr!(lang, "Changes requested", "Changements demandés"));
        let at = pr.latest_opinionated_reviews.nodes.iter().filter(|r| r.state == "CHANGES_REQUESTED").filter_map(|r| r.submitted_at.clone()).max().unwrap_or_default();
        facts.push(format!("changes@{at}"));
    }
    if matches!(p.ci.as_deref(), Some("FAILURE") | Some("ERROR")) {
        reasons.push(tr!(lang, "CI failing", "CI en échec"));
        facts.push(format!("ci@{}", p.last_commit_at.clone().unwrap_or_default()));
    }
    // Unresolved threads whose last message is not mine.
    let pending: Vec<_> = pr
        .review_threads
        .nodes
        .iter()
        .filter(|t| !t.is_resolved)
        .filter_map(|t| t.comments.nodes.last())
        .filter(|c| !is_me(login_of(&c.author)))
        .collect();
    facts.extend(pending.iter().map(|c| format!("thread@{}", c.url)));
    if let Some(c) = pending.iter().max_by(|a, b| a.created_at.cmp(&b.created_at)) {
        let s = if pending.len() > 1 { "s" } else { "" };
        reasons.push(tr!(lang, "{} comment{} without a reply", "{} commentaire{} sans réponse", pending.len(), s));
        detail = Some(tr!(lang, "{}: {}", "{} : {}", login_of(&c.author), excerpt(&c.body_text)));
        url = c.url.clone();
        latest = c.created_at.clone();
    }
    // Last message of the conversation, if it comes from someone else.
    if let Some(c) = pr.comments.nodes.last() {
        let author = login_of(&c.author);
        if !is_me(author) && !author.ends_with("[bot]") {
            reasons.push(tr!(lang, "New comment from {}", "Nouveau commentaire de {}", author));
            facts.push(format!("comment@{}", c.url));
            if detail.is_none() {
                detail = Some(excerpt(&c.body_text));
                url = c.url.clone();
                latest = c.created_at.clone();
            }
        }
    }
    let actionable = !reasons.is_empty();
    if !actionable {
        // Same verdict as the "Status" tab: "Ready" only if GitHub allows the merge.
        let progress = p.progress.as_ref();
        let (state, reason) = if p.is_draft {
            ("draft".to_string(), tr!(lang, "Draft", "Brouillon"))
        } else if progress.is_some_and(|g| g.stage == Stage::Ready) {
            ("ready".into(), tr!(lang, "Ready to merge", "Prête à merger"))
        } else if let Some(g) = progress.filter(|_| p.approvals >= cfg.required_approvals) {
            (missing.into(), g.missing.join(" · "))
        } else {
            let count = format!("{}/{}", p.approvals, cfg.required_approvals);
            (count.clone(), tr!(lang, "Waiting ({} approvals)", "En attente ({} approbations)", count))
        };
        facts.push(format!("{STATE_FACT}{state}"));
        reasons.push(reason);
    }
    let reason = reasons.join(" · ");
    facts.sort();
    push(View::Mine, format!("mine:{}:{}", pr.id, facts.join(FACT_SEP)), reason, detail, &url, &latest, actionable);
}

const FACT_SEP: &str = " | ";
const STATE_FACT: &str = "state@";

/// One of my PRs has just become ready to merge.
pub fn is_ready(item: &Item) -> bool {
    item.view == View::Mine && item.key.ends_with(&format!(":{STATE_FACT}ready"))
}

/// The events behind an entry, prefixed by its PR to be unique.
/// A "My PRs" entry holds several; any other entry is its own event.
pub fn facts_of(key: &str) -> Vec<String> {
    match key.strip_prefix("mine:").and_then(|r| r.split_once(':')) {
        Some((pr_id, facts)) => facts.split(FACT_SEP).map(|f| format!("{pr_id}/{f}")).collect(),
        None => vec![key.to_string()],
    }
}

/// Summary of other people's reactions ("👍 2 · 🎉 1") and date of the latest one.
/// My own reaction is not counted.
fn reactions_by_others(c: &Comment) -> Option<(String, String)> {
    let mut parts = vec![];
    let mut latest = String::new();
    for g in &c.reaction_groups {
        let n = g.reactors.total_count.saturating_sub(g.viewer_has_reacted as u32);
        if n == 0 {
            continue;
        }
        parts.push(format!("{} {n}", emoji(&g.content)));
        if let Some(at) = g.created_at.as_ref().filter(|at| **at > latest) {
            latest = at.clone();
        }
    }
    if parts.is_empty() {
        return None;
    }
    if latest.is_empty() {
        latest = c.created_at.clone();
    }
    Some((parts.join(" · "), latest))
}

fn emoji(content: &str) -> &str {
    match content {
        "THUMBS_UP" => "👍",
        "THUMBS_DOWN" => "👎",
        "LAUGH" => "😄",
        "HOORAY" => "🎉",
        "CONFUSED" => "😕",
        "HEART" => "❤️",
        "ROCKET" => "🚀",
        "EYES" => "👀",
        other => other,
    }
}

fn excerpt(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 160 {
        format!("{}…", flat.chars().take(160).collect::<String>())
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::{Count, ReactionGroup};

    fn group(content: &str, n: u32, mine: bool, at: &str) -> ReactionGroup {
        ReactionGroup { content: content.into(), created_at: Some(at.into()), viewer_has_reacted: mine, reactors: Count { total_count: n } }
    }

    fn comment(groups: Vec<ReactionGroup>) -> Comment {
        Comment { author: None, created_at: "2026-01-01T00:00:00Z".into(), url: "u".into(), body_text: "b".into(), reaction_groups: groups }
    }

    #[test]
    fn other_peoples_reactions_without_mine() {
        let c = comment(vec![
            group("THUMBS_UP", 2, true, "2026-01-02T00:00:00Z"),
            group("HEART", 1, true, "2026-01-05T00:00:00Z"),
            group("ROCKET", 3, false, "2026-01-03T00:00:00Z"),
            group("EYES", 0, false, "2026-01-09T00:00:00Z"),
        ]);
        let (summary, at) = reactions_by_others(&c).unwrap();
        assert_eq!(summary, "👍 1 · 🚀 3");
        assert_eq!(at, "2026-01-03T00:00:00Z");
    }

    #[test]
    fn facts_of_a_my_prs_key() {
        let key = format!("mine:PR_1:{}", ["ci@2026-01-01T00:00:00Z", "thread@https://github.com/o/r/pull/1#discussion_r9"].join(FACT_SEP));
        assert_eq!(facts_of(&key), vec!["PR_1/ci@2026-01-01T00:00:00Z", "PR_1/thread@https://github.com/o/r/pull/1#discussion_r9"]);
        assert_eq!(facts_of("reply:https://x#y"), vec!["reply:https://x#y"]);
    }

    #[test]
    fn drafts_follow_the_settings() {
        let pr = |draft: bool| -> PullRequest {
            serde_json::from_value(serde_json::json!({
                "id": "PR_1", "number": 1, "title": "t", "url": "u", "isDraft": draft,
                "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z",
                "author": { "login": "someone" }, "repository": { "nameWithOwner": "o/r" },
                "reviewRequests": { "nodes": [] }, "latestOpinionatedReviews": { "nodes": [] }, "reviews": { "nodes": [] },
                "commits": { "nodes": [] }, "reviewThreads": { "nodes": [] }, "comments": { "nodes": [] }
            }))
            .unwrap()
        };
        let views = |draft: bool, show_drafts: bool| {
            let cfg = Config { show_drafts, language: "en".into(), ..Config::default() };
            classify(&[pr(draft)], "me", &[], &cfg).1.iter().map(|i| i.view).collect::<Vec<_>>()
        };
        assert_eq!(views(false, false), vec![View::Waiting, View::ToReview]);
        assert_eq!(views(true, true), vec![View::Waiting, View::ToReview]);
        assert!(views(true, false).is_empty());
    }

    fn ready() -> MergeFacts<'static> {
        MergeFacts {
            draft: false,
            conflicting: false,
            merge_state: "CLEAN",
            review_required: false,
            changes_requested: false,
            ci: Some("SUCCESS"),
            missing_approvals: 0,
            requested: &[],
            unresolved: 0,
        }
    }

    #[test]
    fn progress_towards_the_merge() {
        let stage = |f: MergeFacts| progress(&f, Lang::En).stage;
        assert_eq!(progress(&ready(), Lang::En), Progress { stage: Stage::Ready, missing: vec![], unresolved_threads: 0 });
        // Approved but with conflicts: not ready.
        assert_eq!(stage(MergeFacts { conflicting: true, merge_state: "DIRTY", ..ready() }), Stage::Todo);
        assert_eq!(stage(MergeFacts { ci: Some("FAILURE"), merge_state: "UNSTABLE", ..ready() }), Stage::Todo);
        assert_eq!(stage(MergeFacts { merge_state: "BEHIND", ..ready() }), Stage::Todo);
        assert_eq!(stage(MergeFacts { ci: Some("PENDING"), merge_state: "BLOCKED", ..ready() }), Stage::Waiting);
        assert_eq!(stage(MergeFacts { merge_state: "UNKNOWN", ..ready() }), Stage::Waiting);
        assert_eq!(stage(MergeFacts { draft: true, merge_state: "DRAFT", ..ready() }), Stage::Draft);
        // All looks good but GitHub blocks it: not announced as ready.
        let p = progress(&MergeFacts { merge_state: "BLOCKED", unresolved: 2, ..ready() }, Lang::En);
        assert_eq!((p.stage, p.missing), (Stage::Waiting, vec!["2 threads to resolve".to_string()]));
        // Open threads that GitHub does not require to resolve do not hold the PR back.
        assert_eq!(stage(MergeFacts { unresolved: 2, ..ready() }), Stage::Ready);
        // What I have to do comes before the waiting, but both are listed.
        let p = progress(&MergeFacts { merge_state: "BLOCKED", missing_approvals: 1, conflicting: true, ..ready() }, Lang::En);
        assert_eq!((p.stage, p.missing), (Stage::Todo, vec!["Conflicts to resolve".to_string(), "1 approval missing".to_string()]));
    }

    #[test]
    fn nothing_if_only_my_reaction() {
        assert!(reactions_by_others(&comment(vec![group("HEART", 1, true, "2026-01-02T00:00:00Z")])).is_none());
    }

    #[test]
    fn keys_do_not_depend_on_the_language() {
        let pr: PullRequest = serde_json::from_value(serde_json::json!({
            "id": "PR_1", "number": 1, "title": "t", "url": "u", "isDraft": false,
            "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z",
            "author": { "login": "me" }, "repository": { "nameWithOwner": "o/r" },
            "reviewRequests": { "nodes": [] }, "latestOpinionatedReviews": { "nodes": [
                { "author": { "login": "someone" }, "state": "APPROVED", "submittedAt": "2026-01-01T00:00:00Z" }] },
            "reviews": { "nodes": [] }, "commits": { "nodes": [] }, "reviewThreads": { "nodes": [] }, "comments": { "nodes": [] }
        }))
        .unwrap();
        let mine = |language: &str, merge: &str, required: u32| {
            let mut pr = pr.clone();
            pr.merge.merge_state_status = Some(merge.into());
            let cfg = Config { language: language.into(), required_approvals: required, ..Config::default() };
            classify(&[pr], "me", &[], &cfg).1.remove(0)
        };
        for (merge, required) in [("CLEAN", 1), ("CLEAN", 2), ("BEHIND", 1)] {
            let (en, fr) = (mine("en", merge, required), mine("fr", merge, required));
            assert_eq!(en.key, fr.key);
            assert_ne!(en.reason, fr.reason);
            assert_eq!(is_ready(&en), (merge, required) == ("CLEAN", 1));
        }
    }
}
