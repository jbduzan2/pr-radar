pub mod config;
mod github;
pub mod i18n;
mod radar;
pub mod review;

use i18n::{current, Lang};
use radar::{Item, Pr};
use serde::Serialize;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Notify;

/// What the interface shows.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    login: String,
    fetched_at: Option<String>,
    loading: bool,
    error: Option<String>,
    required_approvals: u32,
    repos: Vec<String>,
    rate_remaining: Option<i64>,
    prs: Vec<Pr>,
    items: Vec<Item>,
    /// Keys of the entries marked as read (hidden).
    dismissed: Vec<String>,
    /// Some followed repos have more open PRs than the app reads.
    truncated: bool,
    /// Interface language: "en" or "fr".
    lang: &'static str,
}

struct AppState {
    snapshot: Mutex<Snapshot>,
    refresh: Notify,
    config_path: PathBuf,
    dismissed_path: PathBuf,
}

/// Marks entries as read (or unread). An entry comes back by itself
/// when something new happens on the PR (new key: review requested, reply, new commits…).
#[tauri::command]
fn set_read(keys: Vec<String>, read: bool, app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    apply_read(&app, &state, keys, read)
}

fn apply_read(app: &AppHandle, state: &AppState, keys: Vec<String>, read: bool) -> Result<(), String> {
    let mut snap = state.snapshot.lock().unwrap();
    let mut set: HashSet<String> = snap.dismissed.drain(..).collect();
    for k in keys {
        if read {
            set.insert(k);
        } else {
            set.remove(&k);
        }
    }
    snap.dismissed = set.into_iter().collect();
    save_dismissed(&state.dismissed_path, &snap.dismissed)?;
    update_tray(app, &snap);
    emit_snapshot(app, &snap);
    Ok(())
}

fn load_dismissed(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_dismissed(path: &std::path::Path, keys: &[String]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, serde_json::to_string_pretty(keys).unwrap()).map_err(|e| e.to_string())
}

/// Number in the menu bar: all of "To review", plus what is addressed to you
/// in the other views, except the entries marked as read.
fn update_tray(app: &AppHandle, snap: &Snapshot) {
    let Some(tray) = app.tray_by_id("radar") else { return };
    if snap.error.is_some() {
        let _ = tray.set_title(Some("!".to_string()));
        return;
    }
    let dismissed: HashSet<&String> = snap.dismissed.iter().collect();
    let count = snap
        .items
        .iter()
        .filter(|i| !dismissed.contains(&i.key))
        .filter(|i| i.view == radar::View::ToReview || i.actionable)
        .count();
    let _ = tray.set_title(if count > 0 { Some(count.to_string()) } else { None });

    // Red dot when one of your PRs needs an action ("My PRs" tab).
    let mine_alert = snap
        .items
        .iter()
        .filter(|i| !dismissed.contains(&i.key))
        .filter(|i| i.view == radar::View::Mine && i.actionable)
        .count();
    let _ = tray.set_tooltip(Some(if mine_alert > 0 {
        tr!(current(), "PR Radar: {} to handle, {} of your PRs need an action", "PR Radar : {} à traiter, {} de tes PR demandent une action", count, mine_alert)
    } else {
        tr!(current(), "PR Radar: {} to handle", "PR Radar : {} à traiter", count)
    }));
    set_tray_icon(app, &tray, mine_alert > 0);
}

/// Normal icon: a "template" (macOS adapts it to the theme). With the dot: a color icon,
/// whose variant follows the light or dark theme (a template icon cannot be red).
fn set_tray_icon(app: &AppHandle, tray: &TrayIcon, alert: bool) {
    use tauri::image::Image;
    let image = if !alert {
        Image::from_bytes(include_bytes!("../icons/tray.png"))
    } else {
        let dark = app
            .get_webview_window("main")
            .and_then(|w| w.theme().ok())
            .is_some_and(|t| t == tauri::Theme::Dark);
        if dark {
            Image::from_bytes(include_bytes!("../icons/tray-alert-dark.png"))
        } else {
            Image::from_bytes(include_bytes!("../icons/tray-alert-light.png"))
        }
    };
    let Ok(image) = image else { return };
    if alert {
        let _ = tray.set_icon(Some(image));
        // No equivalent that is not deprecated to put an icon back in color mode.
        #[allow(deprecated)]
        let _ = tray.set_icon_as_template(false);
    } else {
        let _ = tray.set_icon_templated(Some(image));
    }
}

#[tauri::command]
fn get_snapshot(state: tauri::State<'_, Arc<AppState>>) -> Snapshot {
    Snapshot { lang: current().code(), ..state.snapshot.lock().unwrap().clone() }
}

#[tauri::command]
fn refresh(state: tauri::State<'_, Arc<AppState>>) {
    state.refresh.notify_one();
}

#[tauri::command]
fn open_config(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    config::load(&state.config_path)?;
    app.opener()
        .open_path(state.config_path.to_string_lossy(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_repos() -> Result<Vec<github::RepoInfo>, String> {
    github::Client::new(github::token()?).list_repos().await
}

/// Looks up a repo typed by hand ("owner/repo").
#[tauri::command]
async fn find_repo(name: String) -> Result<github::RepoInfo, String> {
    github::Client::new(github::token()?).repo(&name).await
}

/// First launch: checks the GitHub connection and returns the login.
#[tauri::command]
async fn check_github() -> Result<String, String> {
    Ok(github::Client::new(github::token()?).whoami().await?.0)
}

/// What the settings panel needs.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsView {
    config: config::Config,
    needs_setup: bool,
    /// Language behind the "auto" setting.
    system_lang: &'static str,
    /// Built-in review prompts, by language.
    prompts: std::collections::BTreeMap<&'static str, &'static str>,
}

#[tauri::command]
fn get_settings(state: tauri::State<'_, Arc<AppState>>) -> Result<SettingsView, String> {
    let config = config::load(&state.config_path)?;
    let prompts = [Lang::En, Lang::Fr].map(|l| (l.code(), config::default_review_prompt(l))).into_iter().collect();
    Ok(SettingsView { needs_setup: config.needs_setup(), system_lang: Lang::resolve("auto").code(), config, prompts })
}

/// Saves the settings, applies the language and starts a new check.
#[tauri::command]
fn save_settings(settings: config::Settings, app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let mut cfg = config::load(&state.config_path)?;
    settings.apply(&mut cfg)?;
    config::save(&state.config_path, &cfg)?;
    i18n::set_current(cfg.lang());
    if let (Some(tray), Ok(menu)) = (app.tray_by_id("radar"), tray_menu(&app)) {
        let _ = tray.set_menu(Some(menu));
    }
    let snap = state.snapshot.lock().unwrap();
    update_tray(&app, &snap);
    emit_snapshot(&app, &snap);
    drop(snap);
    state.refresh.notify_one();
    Ok(())
}

/// Closes the first-launch setup without choosing anything.
#[tauri::command]
fn skip_setup(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let mut cfg = config::load(&state.config_path)?;
    cfg.onboarded = true;
    config::save(&state.config_path, &cfg)
}

fn emit_snapshot(app: &AppHandle, snap: &Snapshot) {
    let _ = app.emit("snapshot", Snapshot { lang: current().code(), ..snap.clone() });
}

/// Opens an interactive Claude Code session that reviews the PR, in the local clone of the repo.
/// If no clone is found, asks for the folder once and remembers it.
#[tauri::command]
async fn review_pr(repo: String, url: String, app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let dir = clone_of(&app, &state, &repo)?;
    let cfg = config::load(&state.config_path)?;
    REVIEW_BATCH.fetch_add(1, Ordering::SeqCst); // a single review replaces a running batch
    hide_panel(&app);
    review::launch(&cfg.review_app, &dir, &cfg.prompt_for(&url), &cfg.review_disallowed_tools)?;
    if cfg.review_opens_pr {
        app.opener().open_url(&url, None::<&str>).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Local clone of a repo; if it is not found, asks for the folder and remembers it.
fn clone_of(app: &AppHandle, state: &AppState, repo: &str) -> Result<PathBuf, String> {
    use tauri_plugin_dialog::DialogExt;
    let mut cfg = config::load(&state.config_path)?;
    if let Some(dir) = review::find_clone(&cfg, repo) {
        return Ok(dir);
    }
    let picked = app
        .dialog()
        .file()
        .set_title(tr!(current(), "Where is your clone of {}?", "Où est ton clone de {} ?", repo))
        .blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .ok_or_else(|| tr!(current(), "No folder chosen", "Aucun dossier choisi"))?;
    cfg.clones.insert(repo.to_string(), picked.to_string_lossy().into_owned());
    config::save(&state.config_path, &cfg)?;
    Ok(picked)
}

fn hide_panel(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
}

#[derive(serde::Deserialize)]
struct ReviewRequest {
    repo: String,
    url: String,
    /// Entries to mark as read once the review has started.
    keys: Vec<String>,
}

/// Number of the running batch: a new launch stops the previous one.
static REVIEW_BATCH: AtomicU64 = AtomicU64::new(0);

/// Starts several reviews one after the other, in the chosen app.
/// The Claude app has a single draft screen: a link opened too early replaces the previous one.
/// So wait for each review to be sent before opening the next one.
#[tauri::command]
async fn review_prs(requests: Vec<ReviewRequest>, app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    // Clones first: nothing starts if one is missing.
    let mut jobs = vec![];
    for r in requests {
        let dir = clone_of(&app, &state, &r.repo)?;
        jobs.push((r, dir));
    }
    let cfg = config::load(&state.config_path)?;
    hide_panel(&app);
    let batch = REVIEW_BATCH.fetch_add(1, Ordering::SeqCst) + 1;
    let state = state.inner().clone();
    tauri::async_runtime::spawn(async move {
        let total = jobs.len();
        let in_claude = cfg.review_app.eq_ignore_ascii_case("claude");
        for (n, (r, dir)) in jobs.into_iter().enumerate() {
            let mut prompt = cfg.prompt_for(&r.url);
            if !in_claude {
                // The Claude app isolates each session in a worktree; the terminal does not.
                prompt.push_str(review::shared_clone_rule(cfg.lang()));
            }
            let since = std::time::SystemTime::now();
            // In the background (-g), to keep the review app in front.
            if cfg.review_opens_pr {
                let _ = std::process::Command::new("open").args(["-g", &r.url]).status();
            }
            if let Err(e) = review::launch(&cfg.review_app, &dir, &prompt, &cfg.review_disallowed_tools) {
                log(&format!("batch of reviews stopped: {e}"));
                send_notification(&app, tr!(current(), "Reviews stopped ({}/{} started)", "Reviews interrompues ({}/{} lancées)", n, total), e, None);
                return;
            }
            log(&format!("review {}/{total} opened: {}", n + 1, r.url));
            if in_claude && !wait_for_review(&r.url, since, batch).await {
                if REVIEW_BATCH.load(Ordering::SeqCst) == batch {
                    log("batch of reviews dropped: not sent");
                    send_notification(&app, tr!(current(), "Reviews paused ({}/{} sent)", "Reviews en pause ({}/{} envoyées)", n, total), tr!(current(), "The remaining PRs are still in your list.", "Les PR restantes sont toujours dans ta liste."), None);
                }
                return;
            }
            if let Err(e) = apply_read(&app, &state, r.keys, true) {
                log(&format!("could not mark as read: {e}"));
            }
        }
    });
    Ok(())
}

/// Waits for the user to send the review of `url`. False after 5 min, or if another launch took over.
async fn wait_for_review(url: &str, since: std::time::SystemTime, batch: u64) -> bool {
    for _ in 0..600 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if REVIEW_BATCH.load(Ordering::SeqCst) != batch {
            return false;
        }
        if review::started_since(url, since) {
            return true;
        }
    }
    false
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![get_snapshot, refresh, open_config, list_repos, find_repo, check_github, get_settings, save_settings, skip_setup, set_read, review_pr, review_prs])
        .setup(|app| {
            // No Dock icon: the app lives in the menu bar.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            // Click on a notification: opens its PR.
            let handle = app.handle().clone();
            let _ = app.notification().on_action(move |a| on_notification_click(&handle, a));

            let dir = app.path().app_config_dir()?;
            let dismissed_path = dir.join("read.json");
            let state = Arc::new(AppState {
                snapshot: Mutex::new(Snapshot { dismissed: load_dismissed(&dismissed_path), ..Default::default() }),
                refresh: Notify::new(),
                config_path: dir.join("config.json"),
                dismissed_path,
            });
            app.manage(state.clone());

            // Reads the language before the first texts are built.
            let needs_setup = config::load(&state.config_path).map(|c| c.needs_setup()).unwrap_or(false);
            build_tray(app.handle())?;
            log("start");

            // Hide the panel when it loses focus, like a menu.
            // On opening, macOS sometimes sends a short-lived "focus lost" before it activates
            // the app: ignore a focus loss right after the opening, and check again
            // a moment later that the panel has really lost focus.
            if let Some(win) = app.get_webview_window("main") {
                let w = win.clone();
                let handle = app.handle().clone();
                win.on_window_event(move |e| {
                    // Light ↔ dark: redraw the icon (variant of the red dot).
                    if let WindowEvent::ThemeChanged(_) = e {
                        let state = handle.state::<Arc<AppState>>();
                        let snap = state.snapshot.lock().unwrap();
                        update_tray(&handle, &snap);
                    }
                    if let WindowEvent::Focused(focused) = e {
                        log(&format!("focus={focused}"));
                        if *focused {
                            return;
                        }
                        let w = w.clone();
                        tauri::async_runtime::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            let recently_shown = now_ms().saturating_sub(LAST_SHOWN_MS.load(Ordering::Relaxed)) < 500;
                            if recently_shown || w.is_focused().unwrap_or(false) {
                                log("focus loss ignored");
                                return;
                            }
                            LAST_HIDDEN_MS.store(now_ms(), Ordering::Relaxed);
                            let _ = w.hide();
                            log("panel hidden (focus lost)");
                        });
                    }
                });
            }

            let handle = app.handle().clone();
            tauri::async_runtime::spawn(poll_loop(handle, state));

            // First launch: open the panel, otherwise nothing shows that the app is running.
            if needs_setup {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    // Leaves macOS the time to place the icon.
                    tokio::time::sleep(Duration::from_millis(1000)).await;
                    open_under_tray(&handle);
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("PR Radar failed to start");
}

fn tray_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let refresh = MenuItem::with_id(app, "refresh", tr!(current(), "Refresh", "Rafraîchir"), true, None::<&str>)?;
    let config = MenuItem::with_id(app, "config", tr!(current(), "Open the config file…", "Ouvrir la configuration…"), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", tr!(current(), "Quit PR Radar", "Quitter PR Radar"), true, None::<&str>)?;
    Menu::with_items(app, &[&refresh, &config, &quit])
}

fn build_tray(app: &AppHandle) -> tauri::Result<TrayIcon> {
    let menu = tray_menu(app)?;

    TrayIconBuilder::with_id("radar")
        .icon_templated(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        .tooltip("PR Radar")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| {
            let state = app.state::<Arc<AppState>>();
            match e.id.as_ref() {
                "refresh" => state.refresh.notify_one(),
                "config" => {
                    let _ = open_config(app.clone(), state);
                }
                "quit" => app.exit(0),
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } = event {
                toggle_window(tray.app_handle(), rect);
            }
        })
        .build(app)
}

fn toggle_window(app: &AppHandle, tray_rect: tauri::Rect) {
    let Some(win) = app.get_webview_window("main") else { return };
    // A click on the icon first makes the panel lose focus (and hide):
    // without this delay, the same click would open it again at once.
    let just_hidden = now_ms().saturating_sub(LAST_HIDDEN_MS.load(Ordering::Relaxed)) < 300;
    let visible = win.is_visible().unwrap_or(false);
    log(&format!("icon click: visible={visible} just_hidden={just_hidden}"));
    if visible {
        LAST_HIDDEN_MS.store(now_ms(), Ordering::Relaxed);
        let _ = win.hide();
    } else if !just_hidden {
        LAST_SHOWN_MS.store(now_ms(), Ordering::Relaxed);
        match place_under_tray(app, &win, tray_rect) {
            Ok(msg) => log(&msg),
            Err(e) => log(&format!("could not place the panel: {e}")),
        }
        // Activate the app first (it has no Dock icon), then show the panel.
        #[cfg(target_os = "macos")]
        let _ = app.show();
        let _ = win.show();
        let _ = win.set_focus();
        let _ = app.emit("panel-opened", ());
        log("panel shown");
    }
}

/// Places the panel under the icon, on the screen that holds it, within the bounds of that screen.
/// Everything is computed in logical coordinates: with screens of different scales
/// (Retina ×2 and external ×1), physical coordinates do not share a common frame.
fn place_under_tray(app: &AppHandle, win: &tauri::WebviewWindow, rect: tauri::Rect) -> Result<String, String> {
    use tauri::{LogicalPosition, PhysicalPosition, PhysicalSize, Position as P, Size as S};
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    if monitors.is_empty() {
        return Err("no screen".into());
    }
    // Position and size of the icon, in logical units, for the scale of a given screen.
    let tray_logical = |scale: f64| -> (f64, f64, f64, f64) {
        let (x, y) = match rect.position {
            P::Physical(p) => (p.x as f64 / scale, p.y as f64 / scale),
            P::Logical(p) => (p.x, p.y),
        };
        let (w, h) = match rect.size {
            S::Physical(s) => (s.width as f64 / scale, s.height as f64 / scale),
            S::Logical(s) => (s.width, s.height),
        };
        (x, y, w, h)
    };
    let logical_bounds = |m: &tauri::Monitor| {
        let s = m.scale_factor();
        let PhysicalPosition { x, y } = *m.position();
        let PhysicalSize { width, height } = *m.size();
        (x as f64 / s, y as f64 / s, width as f64 / s, height as f64 / s)
    };
    // The screen whose logical rectangle contains the center of the icon.
    let found = monitors.iter().find_map(|m| {
        let (tx, ty, tw, th) = tray_logical(m.scale_factor());
        let (cx, cy) = (tx + tw / 2.0, ty + th / 2.0);
        let (mx, my, mw, mh) = logical_bounds(m);
        (cx >= mx && cx < mx + mw && cy >= my && cy < my + mh).then_some((m, (tx, ty, tw, th)))
    });
    let (monitor, (tx, ty, tw, th)) = match found {
        Some(f) => f,
        None => {
            let m = app.primary_monitor().ok().flatten().unwrap_or_else(|| monitors[0].clone());
            let (mx, my, mw, _) = logical_bounds(&m);
            // Icon not found: top right corner of the main screen.
            let pos = (mx + mw - 600.0, my + 30.0, 0.0, 0.0);
            return win
                .set_position(LogicalPosition::new(pos.0, pos.1))
                .map(|_| "icon off screen: panel at the top right of the main screen".into())
                .map_err(|e| e.to_string());
        }
    };
    let (mx, my, mw, mh) = logical_bounds(monitor);
    let scale = win.scale_factor().unwrap_or(1.0);
    let size = win.outer_size().map_err(|e| e.to_string())?.to_logical::<f64>(scale);
    let x = (tx + tw / 2.0 - size.width / 2.0).clamp(mx + 8.0, (mx + mw - size.width - 8.0).max(mx));
    let y = (ty + th + 6.0).clamp(my, (my + mh - size.height).max(my));
    win.set_position(LogicalPosition::new(x, y)).map_err(|e| e.to_string())?;
    Ok(format!("panel placed at ({x:.0}, {y:.0}) on screen {:?} (×{})", monitor.name(), monitor.scale_factor()))
}

async fn poll_loop(app: AppHandle, state: Arc<AppState>) {
    let mut identity: Option<(String, Vec<String>)> = None;
    // Everything already seen while the PR stays open: an entry that disappears
    // for a moment and comes back does not notify again.
    let mut seen: Option<HashSet<String>> = None;

    loop {
        let interval = match config::load(&state.config_path) {
            Ok(cfg) => {
                set_loading(&app, &state, true);
                let result = poll_once(&cfg, &mut identity).await;
                let mut snap = state.snapshot.lock().unwrap();
                snap.loading = false;
                snap.required_approvals = cfg.required_approvals;
                snap.repos = cfg.repos.clone();
                match result {
                    Ok(Check { login, prs, items, rate, truncated }) => {
                        let keys: HashSet<String> = items.iter().map(|i| i.key.clone()).collect();
                        // A key stays valid as long as its PR is open, even if a check misses it.
                        let pr_open = |k: &String| keys.contains(k) || prs.iter().any(|p| k.contains(&p.id) || k.contains(&format!("{}#", p.url)));
                        let mut dismissed_changed = false;

                        // Stay "read" as long as nothing new happens: an entry whose events
                        // were all in an entry already read (e.g. a resolved thread, 4 → 3
                        // comments) is read as well.
                        let read_facts: HashSet<String> = snap.dismissed.iter().flat_map(|k| radar::facts_of(k)).collect();
                        for i in &items {
                            if !snap.dismissed.contains(&i.key) && radar::facts_of(&i.key).iter().all(|f| read_facts.contains(f)) {
                                snap.dismissed.push(i.key.clone());
                                dismissed_changed = true;
                            }
                        }

                        // Notify only events never seen before (not a changed label or counter).
                        if let Some(prev) = &seen {
                            if cfg.notify {
                                let fresh: Vec<&Item> = items
                                    .iter()
                                    .filter(|i| !snap.dismissed.contains(&i.key))
                                    .filter(|i| radar::facts_of(&i.key).iter().any(|f| !prev.contains(f)))
                                    .filter(|i| i.actionable || radar::is_ready(i))
                                    .collect();
                                for i in &fresh {
                                    log(&format!("notified: {}", i.key));
                                }
                                notify(&app, &fresh, &prs);
                            }
                        }

                        // Forget the read marks only when the PR is gone (closed, merged).
                        let before = snap.dismissed.len();
                        snap.dismissed.retain(|k| pr_open(k));
                        if dismissed_changed || snap.dismissed.len() != before {
                            let _ = save_dismissed(&state.dismissed_path, &snap.dismissed);
                        }
                        let mut all_seen = seen.take().unwrap_or_default();
                        all_seen.retain(|k| pr_open(k));
                        all_seen.extend(items.iter().flat_map(|i| radar::facts_of(&i.key)));
                        seen = Some(all_seen);
                        *snap = Snapshot {
                            login,
                            fetched_at: Some(now_iso()),
                            prs,
                            items,
                            rate_remaining: rate,
                            truncated,
                            error: None,
                            ..snap.clone()
                        };
                    }
                    Err(e) => {
                        log(&format!("check failed: {e}"));
                        snap.error = Some(e);
                    }
                }
                update_tray(&app, &snap);
                emit_snapshot(&app, &snap);
                cfg.poll_interval_minutes.max(1)
            }
            Err(e) => {
                let mut snap = state.snapshot.lock().unwrap();
                snap.error = Some(e);
                emit_snapshot(&app, &snap);
                1
            }
        };

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(interval * 60)) => {}
            _ = state.refresh.notified() => {}
        }
    }
}

fn set_loading(app: &AppHandle, state: &AppState, loading: bool) {
    let mut snap = state.snapshot.lock().unwrap();
    snap.loading = loading;
    emit_snapshot(app, &snap);
}

/// Result of a check.
struct Check {
    login: String,
    prs: Vec<Pr>,
    items: Vec<Item>,
    rate: Option<i64>,
    truncated: bool,
}

async fn poll_once(
    cfg: &config::Config,
    identity: &mut Option<(String, Vec<String>)>,
) -> Result<Check, String> {
    let client = github::Client::new(github::token()?);
    if identity.is_none() {
        *identity = Some(client.whoami().await?);
    }
    let (login, teams) = identity.clone().unwrap();

    // The PRs that involve me, anywhere, plus all those of the followed repos.
    let base = "is:pr is:open archived:false sort:updated-desc";
    let mut searches = vec![
        format!("{base} involves:@me"),
        format!("{base} review-requested:@me"),
        format!("{base} reviewed-by:@me"),
    ];
    // One search per repo, so that a busy one does not hide the others.
    searches.extend(cfg.repos.iter().map(|r| format!("{base} repo:{r}")));
    let (found, merge) = tokio::join!(client.search_prs(&searches), client.my_merge_info());
    let github::Found { mut prs, rate, truncated } = found?;
    if truncated {
        log("too many open PRs: only the most recently updated ones were read");
    }
    // Secondary ("Status" tab): a failure here does not block the rest, no PR is then said to be ready.
    match merge {
        Ok(mut merge) => {
            for pr in &mut prs {
                pr.merge = merge.remove(&pr.id).unwrap_or_default();
            }
        }
        Err(e) => log(&format!("merge state not available: {e}")),
    }
    let (prs, items) = radar::classify(&prs, &login, &teams, cfg);
    Ok(Check { login, prs, items, rate, truncated })
}

/// For development: `cargo run --example dump` prints the result of a check.
pub async fn debug_dump(config_path: PathBuf) -> Result<String, String> {
    let cfg = config::load(&config_path)?;
    let Check { login, prs, items, rate, truncated } = poll_once(&cfg, &mut None).await?;
    let snap = Snapshot { login, prs, items, rate_remaining: rate, required_approvals: cfg.required_approvals, repos: cfg.repos.clone(), truncated, ..Default::default() };
    Ok(serde_json::to_string_pretty(&snap).unwrap())
}

/// For development: the repos offered in the settings, or the one with this name.
pub async fn debug_repos(name: Option<String>) -> Result<Vec<String>, String> {
    let repos = match name {
        Some(name) => vec![find_repo(name).await?],
        None => list_repos().await?,
    };
    Ok(repos.into_iter().map(|r| r.name).collect())
}

fn notify(app: &AppHandle, fresh: &[&Item], prs: &[Pr]) {
    // Groups the updates by PR, in order of arrival.
    let mut groups: Vec<(&str, Vec<&Item>)> = Vec::new();
    for i in fresh {
        match groups.iter_mut().find(|(id, _)| *id == i.pr_id) {
            Some((_, its)) => its.push(i),
            None => groups.push((&i.pr_id, vec![i])),
        }
    }
    if groups.is_empty() {
        return;
    }
    let title_of = |id: &str| prs.iter().find(|p| p.id == id).map(|p| format!("{}#{} {}", p.repo, p.number, p.title));
    // Up to 3 PRs: one notification per PR, which lists its reasons and opens the PR on click.
    // Beyond: a single grouped notification, which opens the panel on click.
    if groups.len() <= 3 {
        for (id, its) in &groups {
            let pr = title_of(id).unwrap_or_default();
            if let [i] = its.as_slice() {
                send_notification(app, i.reason.clone(), pr, Some(i.url.clone()));
            } else {
                let url = prs.iter().find(|p| p.id == *id).map(|p| p.url.clone()).unwrap_or_else(|| its[0].url.clone());
                let reasons = its.iter().map(|i| format!("• {}", i.reason)).collect::<Vec<_>>().join("\n");
                send_notification(app, tr!(current(), "{} updates · {}", "{} nouveautés · {}", its.len(), pr), reasons, Some(url));
            }
        }
    } else {
        let body = groups.iter().take(4).filter_map(|(id, _)| title_of(id)).collect::<Vec<_>>().join("\n");
        send_notification(app, tr!(current(), "{} PRs to look at", "{} PR à regarder", groups.len()), body, None);
    }
}

/// Clickable notification: the URL travels in `extra`, the click is handled by `on_notification_click`.
/// Without a URL, the click opens the panel.
fn send_notification(app: &AppHandle, title: String, body: String, url: Option<String>) {
    let mut n = app.notification().builder().title(title).body(body);
    if let Some(u) = url {
        n = n.extra("url", u);
    }
    if let Err(e) = n.show() {
        log(&format!("could not notify: {e}"));
    }
}

fn on_notification_click(app: &AppHandle, action: &tauri_plugin_notification::ActionPerformed) {
    if action.action_id() != "tap" {
        return;
    }
    let url = action.notification().and_then(|n| n.extra().get("url")).and_then(|v| v.as_str()).map(String::from);
    log(&format!("notification click: {}", url.as_deref().unwrap_or("panel")));
    match url {
        Some(u) => {
            let _ = app.opener().open_url(u, None::<&str>);
        }
        None => open_under_tray(app),
    }
}

/// Opens the panel without a click on the icon.
fn open_under_tray(app: &AppHandle) {
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(rect) = a.tray_by_id("radar").and_then(|t| t.rect().ok().flatten()) {
            toggle_window(&a, rect);
        }
    });
}

static LAST_HIDDEN_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SHOWN_MS: AtomicU64 = AtomicU64::new(0);

/// Small log to diagnose problems:
/// ~/Library/Logs/PR Radar/app.log (reset beyond 200 kB).
pub(crate) fn log(msg: &str) {
    use std::io::Write;
    let Ok(home) = std::env::var("HOME") else { return };
    let dir = PathBuf::from(home).join("Library/Logs/PR Radar");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("app.log");
    if std::fs::metadata(&path).map(|m| m.len() > 200_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {msg}", now_iso());
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn now_iso() -> String {
    // ISO 8601 in UTC, without an extra dependency.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Days since 1970 → date (algorithm by H. Hinnant).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}
