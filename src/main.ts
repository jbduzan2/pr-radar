import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { s, setLang, t, type Lang } from "./i18n";

type View = "toReview" | "toRereview" | "replies" | "mine" | "status" | "waiting";
type Stage = "ready" | "todo" | "waiting" | "draft";

interface Pr {
  id: string;
  number: number;
  title: string;
  url: string;
  repo: string;
  author: string;
  isDraft: boolean;
  createdAt: string;
  updatedAt: string;
  lastCommitAt: string | null;
  approvals: number;
  changesRequested: boolean;
  hasReview: boolean;
  reviewers: string[];
  ci: string | null;
  inTeamRepos: boolean;
  additions: number;
  deletions: number;
  changedFiles: number;
  base: string;
  /** Progress towards the merge, for my PRs only. */
  progress: { stage: Stage; missing: string[]; unresolvedThreads: number } | null;
}

interface Item {
  key: string;
  view: View;
  prId: string;
  reason: string;
  detail: string | null;
  url: string;
  eventAt: string;
  actionable: boolean;
}

/** One card = one PR in a tab, with all its reasons (reply, reaction…). */
interface Card extends Item {
  parts: Item[];
}

interface Snapshot {
  login: string;
  fetchedAt: string | null;
  loading: boolean;
  error: string | null;
  requiredApprovals: number;
  repos: string[];
  rateRemaining: number | null;
  prs: Pr[];
  items: Item[];
  dismissed: string[];
  truncated: boolean;
  lang: Lang;
}

interface ViewInfo {
  id: View;
  label: string;
  hint: string;
}

const views = (): ViewInfo[] => [
  {
    id: "toReview",
    label: t("To review", "À relire"),
    hint: t(
      "PRs of the team that you have not reviewed yet and that lack approvals. Those that request your review are marked.",
      "PR de l'équipe que tu n'as pas encore relues et qui manquent d'approbations. Celles où ta revue est demandée sont marquées.",
    ),
  },
  {
    id: "toRereview",
    label: t("Re-review", "À re-relire"),
    hint: t(
      "You already reviewed it, and new commits came in or a new review is requested.",
      "Tu as déjà relu, de nouveaux commits sont arrivés ou une re-relecture est demandée.",
    ),
  },
  {
    id: "replies",
    label: t("Replies", "Réponses"),
    hint: t("Replies and reactions to your comments, and unanswered mentions.", "Réponses et réactions à tes commentaires, et mentions sans réponse."),
  },
  {
    id: "mine",
    label: t("My PRs", "Mes PR"),
    hint: t("All your open PRs, those that need an action first.", "Toutes tes PR ouvertes, celles qui demandent une action en premier."),
  },
  {
    id: "status",
    label: t("Status", "Suivi"),
    hint: t(
      "Where your open PRs stand on the way to the merge. For information: no notification, no counter.",
      "Où en sont tes PR ouvertes jusqu'au merge. Pour consultation : ni notification, ni compteur.",
    ),
  },
  {
    id: "waiting",
    label: t("All waiting", "Toutes en attente"),
    hint: t(
      "Every PR of the followed repos without enough approvals, including those you already reviewed.",
      "Toutes les PR des repos suivis sans assez d'approbations, y compris celles déjà relues.",
    ),
  },
];

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const ui = {
  status: $("status"),
  tabs: $("tabs"),
  sort: $<HTMLSelectElement>("sort"),
  repo: $<HTMLSelectElement>("repo"),
  search: $<HTMLInputElement>("search"),
  group: $<HTMLInputElement>("group"),
  banner: $("banner"),
  list: $("list"),
  batch: $("batch"),
  launch: $<HTMLButtonElement>("batch-launch"),
};

let snap: Snapshot | null = null;
/** Tabs in which opening an entry in the browser marks it as read. */
const MARK_ON_OPEN: View[] = ["toRereview", "replies", "mine"];
/** Tabs in which several PRs can be ticked to start their reviews at once. */
const PICKABLE: View[] = ["toReview", "toRereview"];
const picked = new Set<string>(); // ids of the ticked PRs
let showRead = false; // show the entries marked as read
let current: View = (localStorage.getItem("view") as View) || "toReview";
ui.sort.value = localStorage.getItem("sort") || "priority";
ui.group.checked = localStorage.getItem("group") !== "false";

function ago(iso: string | null): string {
  if (!iso) return "";
  const sec = (Date.now() - new Date(iso).getTime()) / 1000;
  if (sec < 60) return t("just now", "à l'instant");
  const [n, unit] = sec < 3600 ? [sec / 60, "min"] : sec < 86400 ? [sec / 3600, "h"] : [sec / 86400, t("d", "j")];
  return t(`${Math.floor(n)} ${unit} ago`, `il y a ${Math.floor(n)} ${unit}`);
}

function esc(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
}

function sortItems(items: Card[], prs: Map<string, Pr>): Card[] {
  const mode = ui.sort.value;
  const date = (i: Item) => prs.get(i.prId)?.createdAt ?? "";
  const cmp: Record<string, (a: Item, b: Item) => number> = {
    // Closest to the merge first (to unblock them), then the oldest.
    priority: (a, b) => {
      if (current === "replies") return b.eventAt.localeCompare(a.eventAt);
      // What is addressed to you (review requested, action on your PRs) comes first.
      if (a.actionable !== b.actionable) return a.actionable ? -1 : 1;
      const pa = prs.get(a.prId);
      const pb = prs.get(b.prId);
      const approvals = (pb?.approvals ?? 0) - (pa?.approvals ?? 0);
      const reviewed = Number(pb?.hasReview ?? false) - Number(pa?.hasReview ?? false);
      return approvals || reviewed || date(a).localeCompare(date(b));
    },
    oldest: (a, b) => date(a).localeCompare(date(b)),
    newest: (a, b) => date(b).localeCompare(date(a)),
    activity: (a, b) => b.eventAt.localeCompare(a.eventAt),
  };
  return [...items].sort(cmp[mode] ?? cmp.priority);
}

function render() {
  renderList();
  renderBatch();
}

/** Ticked and visible cards: what the group button will start. */
function pickedCards(): HTMLElement[] {
  return [...ui.list.querySelectorAll<HTMLInputElement>("input.pick:checked")].map((c) => c.closest("article")!);
}

function renderBatch() {
  const n = pickedCards().length;
  ui.batch.hidden = n === 0;
  ui.launch.textContent = t(`✦ Start ${n} review${s(n)}`, `✦ Lancer ${n} review${s(n)}`);
}

function renderList() {
  if (!snap) return;
  const prs = new Map(snap.prs.map((p) => [p.id, p]));
  const read = new Set(snap.dismissed);

  // Status
  const when = snap.fetchedAt ? t(`updated ${ago(snap.fetchedAt)}`, `mis à jour ${ago(snap.fetchedAt)}`) : "";
  ui.status.textContent = snap.loading ? t("refreshing…", "actualisation…") : `${snap.login ? "@" + snap.login + " · " : ""}${when}`;

  // Error or help banner
  ui.banner.innerHTML = snap.error
    ? `<div class="error">${esc(snap.error)}</div>`
    : snap.repos.length === 0 && snap.fetchedAt
      ? `<div class="info">${t("No repo followed: you only see the PRs that involve you. Add repos with ⚙.", "Aucun repo suivi : tu ne vois que les PR qui t'impliquent. Ajoute des repos via ⚙.")}</div>`
      : snap.truncated
        ? `<div class="info">${t("Some repos have too many open PRs: only the most recently updated ones are shown.", "Certains repos ont trop de PR ouvertes : seules les dernières mises à jour sont affichées.")}</div>`
        : "";

  // Tabs with counters
  ui.tabs.innerHTML = views().map((v) => {
    const items = snap!.items.filter((i) => i.view === v.id && !read.has(i.key));
    const n = new Set((v.id === "mine" ? items.filter((i) => i.actionable) : items).map((i) => i.prId)).size;
    const badge = n > 0 ? `<span class="count ${v.id === "waiting" ? "quiet" : ""}">${n}</span>` : "";
    return `<button data-view="${v.id}" class="${v.id === current ? "active" : ""}" title="${esc(v.hint)}">${v.label}${badge}</button>`;
  }).join("");

  // Repo filter
  const repos = [...new Set(snap.prs.map((p) => p.repo))].sort();
  const selected = ui.repo.value;
  ui.repo.innerHTML = `<option value="">${t("All repos", "Tous les repos")}</option>` + repos.map((r) => `<option ${r === selected ? "selected" : ""}>${esc(r)}</option>`).join("");

  // List
  const q = ui.search.value.trim().toLowerCase();
  // "Status" is grouped by stage, not by repo.
  ui.group.parentElement!.style.display = current === "status" ? "none" : "";
  if (current === "status") {
    renderStatus(q, prs);
    return;
  }
  const visible = snap.items.filter((i) => {
    if (i.view !== current) return false;
    const p = prs.get(i.prId);
    if (!p) return false;
    if (ui.repo.value && p.repo !== ui.repo.value) return false;
    if (q && !`${p.title} ${p.author} ${p.repo} #${p.number} ${i.reason}`.toLowerCase().includes(q)) return false;
    return true;
  });
  // Groups the reasons of the same PR in a single card.
  const byPr = new Map<string, Item[]>();
  for (const i of visible) byPr.set(i.prId, [...(byPr.get(i.prId) ?? []), i]);
  let cards: Card[] = [...byPr.values()].map((parts) => {
    parts.sort((a, b) => b.eventAt.localeCompare(a.eventAt));
    const unread = parts.filter((i) => !read.has(i.key));
    const lead = unread[0] ?? parts[0];
    return { ...lead, eventAt: parts[0].eventAt, actionable: unread.some((i) => i.actionable), parts };
  });
  const isRead = (c: Card) => c.parts.every((i) => read.has(i.key));
  const readCount = cards.filter(isRead).length;
  if (!showRead) cards = cards.filter((c) => !isRead(c));
  const items = sortItems(cards, prs);

  // Link to show or hide the entries marked as read.
  const readToggle = readCount
    ? `<button class="read-toggle">${showRead ? t("Hide read ones", "Masquer les lues") : t(`${readCount} marked as read · show`, `${readCount} marquée${s(readCount)} comme lue${s(readCount)} · afficher`)}</button>`
    : "";

  if (items.length === 0) {
    const hint = views().find((v) => v.id === current)!.hint;
    ui.list.innerHTML = `<div class="empty">${snap.loading && !snap.fetchedAt ? t("Loading…", "Chargement…") : t("Nothing here 🎉", "Rien ici 🎉")}<small>${esc(hint)}</small></div>${readToggle}`;
    return;
  }

  const required = snap.requiredApprovals;
  const cardOf = (c: Card) => card(c, prs.get(c.prId)!, required, read);
  if (!ui.group.checked) {
    ui.list.innerHTML = items.map(cardOf).join("") + readToggle;
    return;
  }
  // Groups by repo (alphabetical), the chosen sort applies within each group.
  const groups = new Map<string, Card[]>();
  for (const i of items) {
    const repo = prs.get(i.prId)!.repo;
    groups.set(repo, [...(groups.get(repo) ?? []), i]);
  }
  ui.list.innerHTML = [...groups.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([repo, its]) => `
      <section>
        <h3>
          <span>${esc(repo.split("/").pop()!)} <span class="muted">${its.length}</span></span>
          ${its.some((c) => !isRead(c)) ? `<button class="mark-group" data-keys="${esc(its.flatMap((c) => c.parts).filter((i) => !read.has(i.key)).map((i) => i.key).join("\n"))}">${t("mark all as read", "tout marquer comme lu")}</button>` : ""}
        </h3>
        ${its.map(cardOf).join("")}
      </section>`)
    .join("") + readToggle;
}

const stages = (): { id: Stage; label: string }[] => [
  { id: "ready", label: t("Ready to merge", "Prêtes à merger") },
  { id: "todo", label: t("Your turn", "À toi de jouer") },
  { id: "waiting", label: t("Waiting", "En attente") },
  { id: "draft", label: t("Drafts", "Brouillons") },
];

/** "Status" tab: my PRs by stage. Built from the PRs, with no entry to mark as read. */
function renderStatus(q: string, prs: Map<string, Pr>) {
  const mine = snap!.prs.filter(
    (p) =>
      p.progress &&
      (!ui.repo.value || p.repo === ui.repo.value) &&
      (!q || `${p.title} ${p.repo} #${p.number} ${p.base} ${p.progress.missing.join(" ")}`.toLowerCase().includes(q)),
  );
  if (mine.length === 0) {
    const text = !snap!.fetchedAt ? t("Loading…", "Chargement…") : q || ui.repo.value ? t("No PR matches the filter", "Aucune PR ne correspond au filtre") : t("No open PR", "Aucune PR ouverte");
    ui.list.innerHTML = `<div class="empty">${text}</div>`;
    return;
  }
  const cards = mine.map((p): Card => ({ key: "", view: "status", prId: p.id, reason: "", detail: null, url: p.url, eventAt: p.updatedAt, actionable: false, parts: [] }));
  const sorted = sortItems(cards, prs).map((c) => prs.get(c.prId)!);
  ui.list.innerHTML = stages().map(({ id, label }) => {
    const its = sorted.filter((p) => p.progress!.stage === id);
    if (its.length === 0) return "";
    return `<section><h3><span>${label} <span class="muted">${its.length}</span></span></h3>${its.map(statusCard).join("")}</section>`;
  }).join("");
}

function statusCard(p: Pr): string {
  const { stage, missing, unresolvedThreads: threads } = p.progress!;
  const badges = [`<span class="badge ${p.approvals >= snap!.requiredApprovals ? "ok" : ""}" title="${t("Approvals", "Approbations")}">✓ ${p.approvals}/${snap!.requiredApprovals}</span>`];
  if (p.ci === "SUCCESS") badges.push(`<span class="badge ok">CI ✓</span>`);
  else if (p.ci === "FAILURE" || p.ci === "ERROR") badges.push(`<span class="badge bad">CI ✗</span>`);
  else if (p.ci) badges.push(`<span class="badge">CI …</span>`);
  if (threads) badges.push(`<span class="badge warn">${t(`${threads} unresolved thread${s(threads)}`, `${threads} fil${s(threads)} non résolu${s(threads)}`)}</span>`);
  badges.push(`<span class="badge base" title="${t("Target branch: ", "Branche cible : ")}${esc(p.base)}">→ ${esc(p.base)}</span>`, sizeBadge(p));
  return `
    <article class="stage-${stage}" data-url="${esc(p.url)}">
      <div class="meta">
        <span>${esc(p.repo)} #${p.number}</span>
        <span>${t("opened", "ouverte")} ${ago(p.createdAt)} · ${t("activity", "activité")} ${ago(p.updatedAt)}</span>
      </div>
      <div class="pr-title">${esc(p.title)}</div>
      ${missing.length ? `<div class="reason">${esc(missing.join(" · "))}</div>` : ""}
      <div class="badges">${badges.join("")}</div>
    </article>`;
}

/** Size of the PR: XS–XL label from the changed lines, details on hover. */
function sizeBadge(p: Pr): string {
  const lines = p.additions + p.deletions;
  const [label, cls] =
    lines < 10 ? ["XS", "ok"] : lines < 100 ? ["S", "ok"] : lines < 400 ? ["M", ""] : lines < 1000 ? ["L", "warn"] : ["XL", "bad"];
  const files = `${p.changedFiles} ${t("file", "fichier")}${s(p.changedFiles)}`;
  return `<span class="badge size ${cls}" title="${lines} ${t("changed lines", "lignes modifiées")} · ${files}">${label} · <span class="add">+${p.additions}</span> <span class="del">−${p.deletions}</span> · ${files}</span>`;
}

function card(i: Card, p: Pr, required: number, read: Set<string>): string {
  const unread = i.parts.filter((x) => !read.has(x.key));
  const isRead = unread.length === 0;
  // "✓ read" marks the unread reasons; "↺ restore" puts them all back.
  const keys = (isRead ? i.parts : unread).map((x) => x.key).join("\n");
  const reasons = i.parts
    .map((x) => `
      <div class="part ${!isRead && read.has(x.key) ? "part-read" : ""}" data-url="${esc(x.url)}">
        <div class="reason">${esc(x.reason)} <span class="muted">· ${ago(x.eventAt)}</span></div>
        ${x.detail ? `<div class="detail">${esc(x.detail)}</div>` : ""}
      </div>`)
    .join("");
  const badges: string[] = [];
  if (i.actionable && (i.view === "toReview" || i.view === "toRereview")) badges.push(`<span class="badge asked">${t("for you", "pour toi")}</span>`);
  badges.push(`<span class="badge ${p.approvals >= required ? "ok" : ""}" title="${t("Approvals", "Approbations")}">✓ ${p.approvals}/${required}</span>`);
  if (p.changesRequested) badges.push(`<span class="badge warn">${t("changes requested", "changements demandés")}</span>`);
  if (p.hasReview && current !== "mine") badges.push(`<span class="badge" title="${esc(p.reviewers.join(", "))}">${t("reviewed", "déjà relue")}</span>`);
  if (p.ci === "FAILURE" || p.ci === "ERROR") badges.push(`<span class="badge bad">CI ✗</span>`);
  else if (p.ci === "PENDING") badges.push(`<span class="badge">CI …</span>`);
  if (p.isDraft) badges.push(`<span class="badge">${t("draft", "brouillon")}</span>`);
  badges.push(sizeBadge(p));

  return `
    <article class="${i.actionable ? "actionable" : ""} ${isRead ? "read" : ""}" data-url="${esc(i.url)}" data-keys="${esc(unread.map((x) => x.key).join("\n"))}">
      ${PICKABLE.includes(i.view) ? `<label class="pick-zone" title="${t("Tick to start several reviews at once", "Cocher pour lancer plusieurs reviews d'un coup")}"><input type="checkbox" class="pick" data-pr="${esc(p.id)}" ${picked.has(p.id) ? "checked" : ""} /></label>` : ""}
      <div class="card-actions">
        <button class="review" data-repo="${esc(p.repo)}" data-url="${esc(p.url)}" data-keys="${esc(unread.map((x) => x.key).join("\n"))}" title="${t("Starts a Claude Code review in your local clone and marks the PR as read", "Lance une review Claude Code dans ton clone local et marque la PR comme lue")}">✦ review</button>
        <button class="mark" data-keys="${esc(keys)}" data-read="${isRead}" title="${isRead ? t("Put back in the list", "Remettre dans la liste") : t("Mark as read: the PR is hidden until something new happens", "Marquer comme lue : la PR disparaît jusqu'à ce que sa situation change")}">${isRead ? t("↺ restore", "↺ remettre") : t("✓ read", "✓ lue")}</button>
      </div>
      <div class="meta">
        <span>${ui.group.checked ? "" : esc(p.repo) + " "}#${p.number}</span>
        <span>${esc(p.author)} · ${t("opened", "ouverte")} ${ago(p.createdAt)}</span>
      </div>
      <div class="pr-title">${esc(p.title)}</div>
      ${reasons}
      <div class="badges">${badges.join("")}</div>
    </article>`;
}

// ----- Events -----

ui.tabs.addEventListener("click", (e) => {
  const b = (e.target as HTMLElement).closest("button");
  if (!b) return;
  current = b.dataset.view as View;
  picked.clear();
  localStorage.setItem("view", current);
  render();
});
ui.list.addEventListener("click", (e) => {
  const target = e.target as HTMLElement;
  if (target instanceof HTMLInputElement && target.classList.contains("pick")) {
    if (target.checked) picked.add(target.dataset.pr!);
    else picked.delete(target.dataset.pr!);
    renderBatch();
    return;
  }
  // Click next to the checkbox, in its strip: the browser ticks the box, the PR does not open.
  if (target.closest(".pick-zone")) return;
  const review = target.closest<HTMLElement>("button.review");
  if (review) {
    review.textContent = t("opening…", "ouverture…");
    const keys = review.dataset.keys ? review.dataset.keys.split("\n") : [];
    invoke("review_pr", { repo: review.dataset.repo, url: review.dataset.url })
      .then(() => {
        // Besides the review, the PR is marked as read (and opens in the browser, depending on the settings).
        if (keys.length) invoke("set_read", { keys, read: true });
      })
      .catch((err) => showToast(String(err)))
      .finally(() => (review.textContent = "✦ review"));
    return;
  }
  const mark = target.closest<HTMLElement>("button.mark");
  if (mark) {
    invoke("set_read", { keys: mark.dataset.keys!.split("\n"), read: mark.dataset.read !== "true" });
    return;
  }
  const group = target.closest<HTMLElement>("button.mark-group");
  if (group) {
    invoke("set_read", { keys: group.dataset.keys!.split("\n"), read: true });
    return;
  }
  if (target.closest("button.read-toggle")) {
    showRead = !showRead;
    render();
    return;
  }
  // Click on a reason: opens its comment; elsewhere on the card: the latest one.
  const a = (e.target as HTMLElement).closest<HTMLElement>(".part, article");
  if (!a?.dataset.url) return;
  openUrl(a.dataset.url);
  // Opening the entry marks the whole PR as read, even with a click on a single reason.
  const keys = a.closest<HTMLElement>("article")!.dataset.keys;
  if (MARK_ON_OPEN.includes(current) && keys) invoke("set_read", { keys: keys.split("\n"), read: true });
});
ui.launch.addEventListener("click", () => {
  const requests = pickedCards().map((a) => {
    const { repo, url, keys } = a.querySelector<HTMLElement>("button.review")!.dataset;
    return { repo, url, keys: keys ? keys.split("\n") : [] };
  });
  ui.launch.disabled = true;
  invoke("review_prs", { requests })
    .then(() => {
      picked.clear();
      render();
    })
    .catch((err) => showToast(String(err)))
    .finally(() => (ui.launch.disabled = false));
});
$("batch-clear").addEventListener("click", () => {
  picked.clear();
  render();
});

// Review from a pasted URL, even for a PR that is not in the lists.
const urlForm = $<HTMLFormElement>("url-form");
const urlInput = $<HTMLInputElement>("url-input");
$("from-url").addEventListener("click", () => {
  urlForm.hidden = !urlForm.hidden;
  if (!urlForm.hidden) urlInput.focus();
});
urlForm.addEventListener("submit", (e) => {
  e.preventDefault();
  // Also accepts links to /files, /commits or a comment: only the address of the PR is kept.
  const m = urlInput.value.trim().match(/^(?:https?:\/\/)?(?:www\.)?github\.com\/([\w.-]+\/[\w.-]+)\/pull\/(\d+)(?![\w-])/i);
  if (!m) {
    showToast(t("A PR URL is expected, such as https://github.com/owner/repo/pull/123", "URL de PR attendue, par exemple https://github.com/owner/repo/pull/123"));
    return;
  }
  const pr = snap?.prs.find((p) => p.repo.toLowerCase() === m[1].toLowerCase() && p.number === Number(m[2]));
  const repo = pr?.repo ?? m[1];
  const button = urlForm.querySelector("button")!;
  button.disabled = true;
  invoke("review_pr", { repo, url: pr?.url ?? `https://github.com/${repo}/pull/${m[2]}` })
    .then(() => {
      // Like the "✦ review" button: if the PR is in a review list, it is marked as read.
      const keys = snap!.items.filter((i) => i.prId === pr?.id && PICKABLE.includes(i.view)).map((i) => i.key);
      if (keys.length) invoke("set_read", { keys, read: true });
      urlInput.value = "";
      urlForm.hidden = true;
    })
    .catch((err) => showToast(String(err)))
    .finally(() => (button.disabled = false));
});
ui.sort.addEventListener("change", () => {
  localStorage.setItem("sort", ui.sort.value);
  render();
});
ui.repo.addEventListener("change", render);
ui.group.addEventListener("change", () => {
  localStorage.setItem("group", String(ui.group.checked));
  render();
});
ui.search.addEventListener("input", render);
$("refresh").addEventListener("click", () => invoke("refresh"));
$("config").addEventListener("click", openSettings);
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") invoke("plugin:window|hide", { label: "main" }).catch(() => {});
});

listen<Snapshot>("snapshot", (e) => {
  show(e.payload);
});
listen("panel-opened", render); // updates the "… ago"

invoke<Snapshot>("get_snapshot").then(show);

function show(next: Snapshot) {
  if (next.lang !== snap?.lang) setLang(next.lang);
  snap = next;
  render();
}

// ----- Settings -----

interface RepoInfo {
  name: string;
  description: string | null;
  pushedAt: string | null;
  openPrs: number;
}

/** The settings that the panel edits, named as in the settings file. */
interface Settings {
  language: string;
  repos: string[];
  required_approvals: number;
  poll_interval_minutes: number;
  include_team_requests: boolean;
  show_drafts: boolean;
  notify: boolean;
  ignore_authors: string[];
  review_prompt: string;
  review_app: string;
  review_opens_pr: boolean;
  clone_roots: string[];
}

interface SettingsView {
  config: Settings;
  needsSetup: boolean;
  systemLang: Lang;
  prompts: Record<Lang, string>;
}

const st = {
  panel: $("settings"),
  tabs: $("settings-tabs"),
  list: $("repo-list"),
  count: $("settings-count"),
  search: $<HTMLInputElement>("repo-search"),
  onlySelected: $<HTMLInputElement>("repo-only-selected"),
  language: $<HTMLSelectElement>("set-language"),
  approvals: $<HTMLInputElement>("set-approvals"),
  interval: $<HTMLInputElement>("set-interval"),
  notify: $<HTMLInputElement>("set-notify"),
  teams: $<HTMLInputElement>("set-teams"),
  drafts: $<HTMLInputElement>("set-drafts"),
  ignored: $<HTMLInputElement>("set-ignored"),
  app: $<HTMLSelectElement>("set-app"),
  appNote: $("set-app-note"),
  opensPr: $<HTMLInputElement>("set-opens-pr"),
  roots: $<HTMLTextAreaElement>("set-roots"),
  prompt: $<HTMLTextAreaElement>("set-prompt"),
};
let allRepos: RepoInfo[] | null = null;
let reposError = "";
let selected = new Set<string>();
let prompts: Record<Lang, string> = { en: "", fr: "" };
let systemLang: Lang = "en";

function showPage(id: string) {
  for (const el of st.panel.querySelectorAll<HTMLElement>(".page")) el.hidden = el.dataset.page !== id;
  for (const b of st.tabs.querySelectorAll("button")) b.classList.toggle("active", b.dataset.page === id);
}
st.tabs.addEventListener("click", (e) => {
  const page = (e.target as HTMLElement).closest("button")?.dataset.page;
  if (page) showPage(page);
});

function renderAppNote() {
  const inTerminal = t("The commands that write to GitHub are blocked.", "Les commandes qui écrivent sur GitHub sont interdites.");
  const notes: Record<string, string> = {
    claude: t(
      "Opens a Code session in the Claude app, on your clone, with the prompt prefilled. Beware: the commands that write to GitHub are not blocked in this mode.",
      "Ouvre une session Code dans l'app Claude, sur ton clone, avec le prompt prérempli. Attention : les commandes qui écrivent sur GitHub ne sont pas interdites dans ce mode.",
    ),
    iterm: `${t("New iTerm2 tab.", "Nouvel onglet iTerm2.")} ${inTerminal}`,
    terminal: `${t("New Terminal window.", "Nouvelle fenêtre du Terminal.")} ${inTerminal}`,
  };
  st.appNote.textContent = notes[st.app.value] ?? "";
  st.appNote.classList.toggle("warn", st.app.value === "claude");
}
st.app.addEventListener("change", renderAppNote);

/** Built-in prompt in the language picked in the panel. */
const builtinPrompt = () => prompts[st.language.value === "auto" ? systemLang : (st.language.value as Lang)];
st.language.addEventListener("change", () => {
  // A built-in prompt follows the language; a custom one is left alone.
  if (Object.values(prompts).includes(st.prompt.value.trim())) st.prompt.value = builtinPrompt();
});
$("set-prompt-reset").addEventListener("click", () => (st.prompt.value = builtinPrompt()));

async function openSettings() {
  let view: SettingsView;
  try {
    view = await invoke<SettingsView>("get_settings");
  } catch (e) {
    showToast(String(e));
    return;
  }
  const cfg = view.config;
  prompts = view.prompts;
  systemLang = view.systemLang;
  st.language.value = cfg.language;
  st.approvals.value = String(cfg.required_approvals);
  st.interval.value = String(cfg.poll_interval_minutes);
  st.notify.checked = cfg.notify;
  st.teams.checked = cfg.include_team_requests;
  st.drafts.checked = cfg.show_drafts;
  st.ignored.value = cfg.ignore_authors.join(", ");
  st.app.value = cfg.review_app;
  renderAppNote();
  st.opensPr.checked = cfg.review_opens_pr;
  st.roots.value = cfg.clone_roots.join("\n");
  st.prompt.value = cfg.review_prompt || builtinPrompt();
  selected = new Set(cfg.repos);
  st.search.value = "";
  st.onlySelected.checked = false;
  showPage("repos");
  st.panel.hidden = false;
  st.search.focus();
  renderRepos();
  if (allRepos) return;
  reposError = "";
  try {
    allRepos = await invoke<RepoInfo[]>("list_repos");
  } catch (e) {
    reposError = String(e);
  }
  renderRepos();
}

/** Repo named in the search field ("owner/repo" or its URL), if it is not in the list. */
function typedRepo(): string | null {
  const name = st.search.value.trim().match(/^(?:(?:https?:\/\/)?(?:www\.)?github\.com\/)?([\w-]+\/[\w.-]+?)(?:\.git)?(?:\/.*)?$/i)?.[1];
  if (!name) return null;
  const known = [...selected, ...(allRepos ?? []).map((r) => r.name)];
  return known.some((r) => r.toLowerCase() === name.toLowerCase()) ? null : name;
}

function renderRepos() {
  st.count.textContent = String(selected.size);
  const typed = typedRepo();
  const add = typed ? `<button class="add-repo" data-repo="${esc(typed)}">+ ${t("Follow", "Suivre")} ${esc(typed)}</button>` : "";
  if (!allRepos && !reposError) {
    st.list.innerHTML = `${add}<div class="empty">${t("Loading your repos…", "Chargement de tes repos…")}</div>`;
    return;
  }
  const error = reposError ? `<div class="empty">${t("Could not load your repos", "Impossible de charger tes repos")}<small>${esc(reposError)}</small></div>` : "";
  // For a pasted URL, search for the repo it names.
  const q = st.search.value.trim().toLowerCase().replace(/^(https?:\/\/)?(www\.)?github\.com\//, "");
  // Ticked repos first, then the most active ones (last push).
  const repos = allRepos ?? [];
  const known = new Set(repos.map((r) => r.name));
  const extra: RepoInfo[] = [...selected].filter((n) => !known.has(n)).map((name) => ({ name, description: null, pushedAt: null, openPrs: 0 }));
  const rows = [...extra, ...repos]
    .filter((r) => !st.onlySelected.checked || selected.has(r.name))
    .filter((r) => !q || `${r.name} ${r.description ?? ""}`.toLowerCase().includes(q))
    .sort((a, b) => Number(selected.has(b.name)) - Number(selected.has(a.name)));
  const list = rows.map((r) => `
      <label>
        <input type="checkbox" data-repo="${esc(r.name)}" ${selected.has(r.name) ? "checked" : ""} />
        <span class="name"><span class="muted">${esc(r.name.split("/")[0])}/</span>${esc(r.name.split("/").pop()!)}</span>
        <span class="stats">${r.pushedAt ? `${r.openPrs} ${t(`PR${s(r.openPrs)}`, "PR")} · ${ago(r.pushedAt)}` : ""}</span>
        ${r.description ? `<span class="desc">${esc(r.description)}</span>` : ""}
      </label>`).join("");
  st.list.innerHTML = add + error + (list || (add || error ? "" : `<div class="empty">${t("No repo", "Aucun repo")}</div>`));
}

st.list.addEventListener("change", (e) => {
  const box = e.target as HTMLInputElement;
  const repo = box.dataset.repo;
  if (!repo) return;
  if (box.checked) selected.add(repo);
  else selected.delete(repo);
  st.count.textContent = String(selected.size);
});
st.list.addEventListener("click", async (e) => {
  const button = (e.target as HTMLElement).closest<HTMLButtonElement>("button.add-repo");
  if (!button) return;
  button.disabled = true;
  try {
    const repo = await invoke<RepoInfo>("find_repo", { name: button.dataset.repo });
    allRepos = [repo, ...(allRepos ?? []).filter((r) => r.name !== repo.name)];
    selected.add(repo.name);
    st.search.value = "";
    renderRepos();
  } catch (err) {
    button.disabled = false;
    showToast(String(err));
  }
});
st.search.addEventListener("input", renderRepos);
st.onlySelected.addEventListener("change", renderRepos);

const closeSettings = () => (st.panel.hidden = true);
$("settings-close").addEventListener("click", closeSettings);
$("settings-cancel").addEventListener("click", closeSettings);
$("settings-save").addEventListener("click", async () => {
  const settings: Settings = {
    language: st.language.value,
    repos: [...selected],
    required_approvals: Math.round(Number(st.approvals.value)) || 0,
    poll_interval_minutes: Math.round(Number(st.interval.value)) || 0,
    include_team_requests: st.teams.checked,
    show_drafts: st.drafts.checked,
    notify: st.notify.checked,
    ignore_authors: st.ignored.value.split(/[\s,]+/),
    review_prompt: st.prompt.value,
    review_app: st.app.value,
    review_opens_pr: st.opensPr.checked,
    clone_roots: st.roots.value.split("\n"),
  };
  try {
    await invoke("save_settings", { settings });
    closeSettings();
    setup.panel.hidden = true;
  } catch (e) {
    showToast(String(e));
  }
});
$("open-file").addEventListener("click", () => invoke("open_config"));

// ----- First launch -----

const setup = { panel: $("setup"), github: $("setup-github"), help: $("setup-help"), repos: $<HTMLButtonElement>("setup-repos") };

async function checkGithub() {
  setup.github.textContent = t("Checking…", "Vérification…");
  setup.github.className = "";
  setup.help.hidden = true;
  setup.repos.disabled = true;
  try {
    const login = await invoke<string>("check_github");
    setup.github.textContent = t(`✓ Signed in as @${login}`, `✓ Connecté en tant que @${login}`);
    setup.github.className = "ok";
    setup.repos.disabled = false;
  } catch (e) {
    setup.github.textContent = String(e);
    setup.github.className = "bad";
    setup.help.hidden = false;
  }
}
$("setup-retry").addEventListener("click", checkGithub);
setup.repos.addEventListener("click", openSettings);
$("setup-skip").addEventListener("click", () => {
  setup.panel.hidden = true;
  invoke("skip_setup").then(() => invoke("refresh")).catch((e) => showToast(String(e)));
});
invoke<SettingsView>("get_settings")
  .then((view) => {
    if (!view.needsSetup) return;
    setup.panel.hidden = false;
    checkGithub();
  })
  .catch(() => {}); // an invalid file is already reported by the check

function showToast(message: string) {
  const t = document.createElement("div");
  t.className = "toast";
  t.textContent = message;
  document.body.appendChild(t);
  setTimeout(() => t.remove(), 5000);
}
