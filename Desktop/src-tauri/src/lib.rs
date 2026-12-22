use ncut_core::{parse_portal_address, Engine, LoginBackoff, Settings, Status};
use serde::Serialize;
use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State,
};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

#[cfg(windows)]
const WINDOWS_DISCOVERY_URL: &str = "http://www.msftconnecttest.com/connecttest.txt";

#[derive(Clone, Serialize)]
struct Activity {
    at: u64,
    status: Status,
    message: String,
}
#[derive(Clone, Serialize)]
struct Snapshot {
    settings: Settings,
    status: Status,
    history: Vec<Activity>,
    has_password: bool,
}
struct Data {
    settings: Settings,
    status: Status,
    history: VecDeque<Activity>,
    has_password: bool,
    next_renewal: Option<Instant>,
}
struct AppState {
    data: Mutex<Data>,
    /// Serializes network operations and paces logins from the monitor.
    operation: tokio::sync::Mutex<LoginBackoff>,
    generation: AtomicU64,
    wake: tokio::sync::Notify,
    path: PathBuf,
}

fn credential(username: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("tw.edu.ncut.autologin", username).map_err(|_| "無法存取系統憑證庫".into())
}
fn snapshot(state: &AppState) -> Snapshot {
    let data = state.data.lock().unwrap();
    Snapshot {
        settings: data.settings.clone(),
        status: data.status,
        history: data.history.iter().cloned().collect(),
        has_password: data.has_password,
    }
}
fn publish(app: &AppHandle, status: Status, message: &str) {
    let state = app.state::<AppState>();
    {
        let mut data = state.data.lock().unwrap();
        data.status = status;
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if status != Status::Checking
            && data
                .history
                .back()
                .map(|event| event.status != status || event.message != message)
                .unwrap_or(true)
        {
            data.history.push_back(Activity {
                at,
                status,
                message: message.into(),
            });
            if data.history.len() > 100 {
                data.history.pop_front();
            }
        }
    }
    let _ = app.emit("network-status", snapshot(&state));
}
fn status_message(status: Status) -> &'static str {
    match status {
        Status::Online => "網路連線正常",
        Status::NeedsLogin => "偵測到校園登入頁面",
        Status::Unstable => "無法確認網路連線，稍後重試",
        Status::Authenticating => "正在登入校園網路",
        Status::Checking => "正在檢查網路連線",
        Status::Stopped => "自動連線已暫停",
        Status::MissingCredentials => "請設定帳號與密碼",
        Status::LoginFailed => "登入未完成，請確認帳號與網路",
    }
}

#[tauri::command]
fn get_snapshot(state: State<'_, AppState>) -> Snapshot {
    snapshot(&state)
}

#[tauri::command]
async fn save_settings(
    app: AppHandle,
    mut settings: Settings,
    password: Option<String>,
) -> Result<Snapshot, String> {
    settings
        .validate()
        .map_err(|_| "檢查間隔須介於 5 至 3600 秒".to_string())?;
    if settings.renewal_minutes > 1440 {
        return Err("在線續登間隔須介於 0 至 1440 分鐘".into());
    }
    if settings.username.trim().is_empty() {
        return Err("請輸入帳號".into());
    }
    settings.portal_url = parse_portal_address(&settings.portal_url)
        .map_err(|_| "請輸入完整的 HTTP 或 HTTPS 校園入口網址".to_string())?
        .map(|url| url.to_string())
        .unwrap_or_default();
    let state = app.state::<AppState>();
    let _operation = state.operation.lock().await;
    let old = snapshot(&state);
    settings.discovered_portal_url = old.settings.discovered_portal_url;
    let entry = credential(&settings.username)?;
    if let Some(password) = password.as_ref() {
        if password.is_empty() {
            return Err("密碼不可為空白".into());
        }
        entry
            .set_password(password)
            .map_err(|_| "無法儲存密碼至系統憑證庫".to_string())?;
    }
    let has_password = entry.get_password().map(|s| !s.is_empty()).unwrap_or(false);
    if !has_password {
        return Err("請輸入密碼；Linux 請確認 Secret Service 已啟動".into());
    }
    let startup = app.autolaunch();
    let was_enabled = startup.is_enabled().unwrap_or(old.settings.start_at_login);
    let startup_changed = settings.start_at_login != was_enabled;
    if startup_changed {
        if settings.start_at_login {
            startup.enable()
        } else {
            startup.disable()
        }
        .map_err(|_| "無法更新開機啟動設定".to_string())?;
    }
    {
        let mut data = state.data.lock().unwrap();
        if write_settings(&state.path, &settings).is_err() {
            if startup_changed {
                let _ = if was_enabled {
                    startup.enable()
                } else {
                    startup.disable()
                };
            }
            return Err("無法寫入設定檔".into());
        }
        state.generation.fetch_add(1, Ordering::SeqCst);
        data.settings = settings;
        data.has_password = has_password;
        data.next_renewal = None;
    }
    state.wake.notify_one();
    publish(
        &app,
        if snapshot(&state).settings.auto_connect {
            Status::Checking
        } else {
            Status::Stopped
        },
        "設定已儲存",
    );
    Ok(snapshot(&state))
}

#[tauri::command]
async fn set_monitoring(app: AppHandle, enabled: bool) -> Result<Snapshot, String> {
    let state = app.state::<AppState>();
    {
        let mut data = state.data.lock().unwrap();
        if enabled && !data.has_password {
            return Err("請先儲存帳號與密碼".into());
        }
        let mut settings = data.settings.clone();
        settings.auto_connect = enabled;
        write_settings(&state.path, &settings).map_err(|_| "無法寫入設定檔".to_string())?;
        data.settings = settings;
        data.next_renewal = None;
        state.generation.fetch_add(1, Ordering::SeqCst);
    }
    let status = if enabled {
        Status::Checking
    } else {
        Status::Stopped
    };
    publish(&app, status, status_message(status));
    state.wake.notify_one();
    Ok(snapshot(&state))
}

fn write_settings(path: &std::path::Path, settings: &Settings) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(settings).map_err(std::io::Error::other)?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, path)
}

#[derive(Clone, Copy)]
enum NetworkAction {
    Check,
    Connect,
    Monitor,
}

fn renewal_interval(settings: &Settings) -> Option<Duration> {
    (settings.auto_connect
        && !settings.portal_url.is_empty()
        && (1..=1440).contains(&settings.renewal_minutes))
    .then(|| Duration::from_secs(settings.renewal_minutes * 60))
}

fn renewal_due(data: &mut Data, now: Instant) -> bool {
    let Some(interval) = renewal_interval(&data.settings) else {
        return false;
    };
    match data.next_renewal {
        Some(deadline) if deadline > now => false,
        deadline => {
            data.next_renewal = Some(now + interval);
            deadline.is_some() && data.status == Status::Online
        }
    }
}

async fn perform(app: &AppHandle, action: NetworkAction) -> Snapshot {
    let state = app.state::<AppState>();
    let mut backoff = state.operation.lock().await;
    let (generation, settings, renew, show_progress) = {
        let mut data = state.data.lock().unwrap();
        let monitor = matches!(action, NetworkAction::Monitor);
        if monitor && !data.settings.auto_connect {
            drop(data);
            return snapshot(&state);
        }
        let renew = monitor && renewal_due(&mut data, Instant::now());
        // Keep the last result on screen while the monitor checks in the background.
        let show_progress = !monitor || data.status == Status::Stopped;
        (
            state.generation.load(Ordering::SeqCst),
            data.settings.clone(),
            renew,
            show_progress,
        )
    };
    let engine = Engine::with_portal(&settings.portal_url, &settings.discovered_portal_url);
    #[cfg(windows)]
    let engine = engine.and_then(|engine| engine.with_fallback_discovery(WINDOWS_DISCOVERY_URL));
    let engine = match engine {
        Ok(e) => e,
        Err(_) => {
            publish(app, Status::Unstable, "無法使用校園入口網址，請檢查設定");
            return snapshot(&state);
        }
    };
    backoff.sync(generation);
    if show_progress {
        publish(app, Status::Checking, status_message(Status::Checking));
    }
    let mut attempted_login = false;
    let credentials = || {
        let password = credential(&settings.username).ok()?.get_password().ok()?;
        if generation != state.generation.load(Ordering::SeqCst) {
            return None;
        }
        attempted_login = true;
        publish(
            app,
            Status::Authenticating,
            status_message(Status::Authenticating),
        );
        Some((settings.username.clone(), password))
    };
    let (result, renewed) = match action {
        NetworkAction::Check => (engine.check().await, None),
        NetworkAction::Monitor if renew => {
            let renewed = engine.renew(credentials).await;
            (engine.check().await, Some(renewed))
        }
        NetworkAction::Monitor => (engine.monitor(&mut backoff, credentials).await, None),
        NetworkAction::Connect => (engine.reconnect(credentials).await, None),
    };
    let status = result.status;
    let cache_error = {
        let mut data = state.data.lock().unwrap();
        if generation != state.generation.load(Ordering::SeqCst) {
            drop(data);
            return snapshot(&state);
        }
        let mut cache_error = false;
        if let Some(portal) = result.discovered_portal_url {
            let mut settings = data.settings.clone();
            settings.discovered_portal_url = portal;
            if write_settings(&state.path, &settings).is_ok() {
                data.settings = settings;
                data.next_renewal = None;
            } else {
                cache_error = true;
            }
        }
        if attempted_login && status == Status::Online {
            if let Some(interval) = renewal_interval(&data.settings) {
                data.next_renewal = Some(Instant::now() + interval);
            }
        }
        cache_error
    };
    if generation == state.generation.load(Ordering::SeqCst) {
        let message = match (status, renewed) {
            _ if cache_error => "已找到校園入口，但無法寫入設定檔",
            (Status::Online, Some(true)) => "校園登入已續期",
            (Status::Online, Some(false)) => "網路連線正常，續期尚未確認",
            (Status::Unstable, _) if settings.portal_url.trim().is_empty() => {
                "外網探測未找到校園登入頁，請在設定填入校園入口網址"
            }
            (Status::Unstable, _) => "無法取得校園登入表單，請檢查入口網址與校園網路",
            _ => status_message(status),
        };
        publish(app, status, message);
    }
    snapshot(&state)
}
#[tauri::command]
async fn check_now(app: AppHandle) -> Snapshot {
    perform(&app, NetworkAction::Check).await
}
#[tauri::command]
async fn connect_now(app: AppHandle) -> Snapshot {
    perform(&app, NetworkAction::Connect).await
}
#[tauri::command]
fn clear_history(app: AppHandle) -> Snapshot {
    let state = app.state::<AppState>();
    state.data.lock().unwrap().history.clear();
    let result = snapshot(&state);
    let _ = app.emit("network-status", &result);
    result
}

async fn find_update(app: &AppHandle) -> tauri_plugin_updater::Result<Option<Update>> {
    app.updater_builder()
        .timeout(Duration::from_secs(15))
        .build()?
        .check()
        .await
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<String>, String> {
    find_update(&app)
        .await
        .map(|update| update.map(|update| update.version))
        .map_err(|_| "無法檢查更新，請稍後重試".into())
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    let update = find_update(&app)
        .await
        .map_err(|_| "無法檢查更新，請稍後重試".to_string())?
        .ok_or("目前已是最新版本")?;
    // Monitoring continues during the download, which also verifies the signature.
    let installer = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|_| "無法下載更新，請稍後重試".to_string())?;
    let state = app.state::<AppState>();
    let _operation = state.operation.lock().await;
    update
        .install(installer)
        .map_err(|_| "無法安裝更新，請至下載頁面手動更新".to_string())?;
    // The Windows installer has already closed the app and will reopen it.
    app.restart()
}

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == "--background") {
                show(app);
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--background"]),
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            save_settings,
            set_monitoring,
            check_now,
            connect_now,
            clear_history,
            check_update,
            install_update
        ])
        .setup(|app| {
            let dir = app.path().app_config_dir()?;
            fs::create_dir_all(&dir)?;
            let path = dir.join("settings.json");
            let mut settings: Settings = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            if settings.validate().is_err() {
                settings = Settings::default();
            }
            settings.start_at_login = app.autolaunch().is_enabled().unwrap_or(false);
            let has_password = !settings.username.is_empty()
                && credential(&settings.username)
                    .and_then(|e| e.get_password().map_err(|_| String::new()))
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
            app.manage(AppState {
                data: Mutex::new(Data {
                    settings,
                    status: Status::Stopped,
                    history: VecDeque::new(),
                    has_password,
                    next_renewal: None,
                }),
                operation: tokio::sync::Mutex::default(),
                generation: AtomicU64::new(0),
                wake: tokio::sync::Notify::new(),
                path,
            });
            let open = MenuItem::with_id(app, "open", "開啟 NCUT 校園網路", true, None::<&str>)?;
            let pause = MenuItem::with_id(app, "pause", "暫停自動連線", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "結束", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &pause, &quit])?;
            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("NCUT 校園網路")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show(app),
                    "pause" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = set_monitoring(app, false).await;
                        });
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(event, TrayIconEvent::DoubleClick { .. }) {
                        show(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            if std::env::args().any(|arg| arg == "--background") {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let state = handle.state::<AppState>();
                    perform(&handle, NetworkAction::Monitor).await;
                    let delay = {
                        let data = state.data.lock().unwrap();
                        let interval = Duration::from_secs(data.settings.interval_seconds);
                        data.next_renewal.map_or(interval, |deadline| {
                            interval.min(deadline.saturating_duration_since(Instant::now()))
                        })
                    };
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {},
                        _ = state.wake.notified() => {}
                    }
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("Unable to run NCUT desktop app");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_waits_for_its_deadline_and_an_online_status() {
        let start = Instant::now();
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        let mut data = Data {
            settings: Settings {
                auto_connect: true,
                portal_url: "http://127.0.0.1:1000/".into(),
                renewal_minutes: 5,
                ..Settings::default()
            },
            status: Status::Online,
            history: VecDeque::new(),
            has_password: true,
            next_renewal: None,
        };
        assert!(!renewal_due(&mut data, start));
        assert!(!renewal_due(&mut data, start + minutes(4)));
        assert!(renewal_due(&mut data, start + minutes(5)));
        assert!(!renewal_due(&mut data, start + minutes(5)));
        data.status = Status::Unstable;
        assert!(!renewal_due(&mut data, start + minutes(10)));
        data.status = Status::Online;
        data.settings.renewal_minutes = 0;
        assert!(!renewal_due(&mut data, start + minutes(15)));
    }
}
