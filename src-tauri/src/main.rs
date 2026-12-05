#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const POLL_SECS: u64 = 120;
const TRAY_ID: &str = "meter";

const NO_LOGIN: &str = "Sign in to Claude Code first: run claude in a terminal, then type /login.";
const EXPIRED: &str = "Your Claude Code sign-in expired. Open Claude Code once to refresh it.";

#[derive(Serialize, Clone)]
struct Meter {
    key: String,
    label: String,
    short: String,
    percent: f64,
    resets_at: Option<String>,
    window_secs: Option<i64>,
}

#[derive(Serialize, Clone, Default)]
struct Snapshot {
    meters: Vec<Meter>,
    plan: Option<String>,
    error: Option<String>,
    fetched_at: Option<String>,
}

#[derive(Default)]
struct AppState {
    last: Mutex<Snapshot>,
    fired: Mutex<HashMap<String, u8>>,
}

// ---------- reading Claude Code's sign-in ----------

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn credentials_json() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", "Claude Code-credentials", "-w"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")))?;
    std::fs::read_to_string(dir.join(".credentials.json")).ok()
}

struct Creds {
    token: String,
    plan: Option<String>,
    expires_at: Option<i64>,
}

fn read_creds() -> Result<Creds, String> {
    let raw = credentials_json().ok_or(NO_LOGIN)?;
    let v: Value = serde_json::from_str(&raw).map_err(|_| NO_LOGIN.to_string())?;
    let o = v.get("claudeAiOauth").ok_or(NO_LOGIN)?;
    let token = o
        .get("accessToken")
        .and_then(Value::as_str)
        .ok_or(NO_LOGIN)?
        .to_string();
    let plan = o
        .get("subscriptionType")
        .and_then(Value::as_str)
        .map(title_case);
    let expires_at = o.get("expiresAt").and_then(Value::as_i64);
    Ok(Creds { token, plan, expires_at })
}

// ---------- fetching and parsing usage ----------

fn fetch() -> Result<(Vec<Meter>, Option<String>), String> {
    let c = read_creds()?;
    if let Some(exp) = c.expires_at {
        if exp < Utc::now().timestamp_millis() {
            return Err(EXPIRED.into());
        }
    }
    let resp = ureq::get(USAGE_URL)
        .set("Authorization", &format!("Bearer {}", c.token))
        .set("anthropic-beta", "oauth-2025-04-20")
        .set("User-Agent", "claude-usage-meter/0.1")
        .timeout(Duration::from_secs(20))
        .call();
    let v: Value = match resp {
        Ok(r) => r
            .into_json()
            .map_err(|_| "Got an unexpected reply from Claude.".to_string())?,
        Err(ureq::Error::Status(401, _)) | Err(ureq::Error::Status(403, _)) => {
            return Err(EXPIRED.into())
        }
        Err(ureq::Error::Status(429, _)) => {
            return Err("Claude is limiting usage checks. Trying again shortly.".into())
        }
        Err(ureq::Error::Status(code, _)) => {
            return Err(format!("Can't read usage right now (error {code})."))
        }
        Err(_) => return Err("Can't reach Claude. Check your internet connection.".into()),
    };
    let meters = parse(&v);
    if meters.is_empty() {
        return Err("Can't read usage right now: the reply had no meters.".into());
    }
    Ok((meters, c.plan))
}

fn parse(v: &Value) -> Vec<Meter> {
    let mut out = Vec::new();
    let Some(obj) = v.as_object() else { return out };
    for (k, val) in obj {
        if val.get("is_enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some(pct) = val.get("utilization").and_then(Value::as_f64) else {
            continue;
        };
        out.push(Meter {
            key: k.clone(),
            label: label(k),
            short: short(k),
            percent: pct.max(0.0),
            resets_at: val
                .get("resets_at")
                .and_then(Value::as_str)
                .map(String::from),
            window_secs: window_secs(k),
        });
    }
    out.sort_by_key(|m| (rank(&m.key), m.key.clone()));
    out
}

fn title_case(s: &str) -> String {
    s.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn label(k: &str) -> String {
    match k {
        "five_hour" => "Session".into(),
        "seven_day" => "Weekly".into(),
        "extra_usage" => "Extra usage".into(),
        _ => match k.strip_prefix("seven_day_") {
            Some(r) => format!("Weekly · {}", title_case(r)),
            None => title_case(k),
        },
    }
}

fn short(k: &str) -> String {
    match k {
        "five_hour" => "S".into(),
        "seven_day" => "W".into(),
        _ => title_case(k.strip_prefix("seven_day_").unwrap_or(k))
            .chars()
            .take(2)
            .collect(),
    }
}

fn rank(k: &str) -> u8 {
    match k {
        "five_hour" => 0,
        "seven_day" => 1,
        _ if k.starts_with("seven_day") => 2,
        _ => 3,
    }
}

fn window_secs(k: &str) -> Option<i64> {
    if k.starts_with("five_hour") {
        Some(5 * 3600)
    } else if k.starts_with("seven_day") {
        Some(7 * 86400)
    } else {
        None
    }
}

fn resets_in(iso: &Option<String>) -> String {
    let Some(r) = iso.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()) else {
        return String::new();
    };
    let mins = (r.with_timezone(&Utc) - Utc::now()).num_minutes().max(0);
    if mins < 60 {
        format!("Resets in {mins}m.")
    } else if mins < 24 * 60 {
        format!("Resets in {}h {}m.", mins / 60, mins % 60)
    } else {
        format!("Resets in {}d {}h.", mins / 1440, (mins % 1440) / 60)
    }
}

// ---------- refresh loop, alerts, tray ----------

fn refresh(app: &AppHandle) {
    let result = fetch();
    let state = app.state::<AppState>();
    let snap = {
        let mut last = state.last.lock().unwrap();
        match result {
            Ok((meters, plan)) => {
                *last = Snapshot {
                    meters,
                    plan,
                    error: None,
                    fetched_at: Some(Utc::now().to_rfc3339()),
                }
            }
            Err(e) => last.error = Some(e),
        }
        last.clone()
    };
    if snap.error.is_none() {
        check_alerts(app, &snap);
    }
    update_tray(app, &snap);
    let _ = app.emit("usage", &snap);
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    let _ = app.notification().builder().title(title).body(body).show();
}

fn check_alerts(app: &AppHandle, snap: &Snapshot) {
    let state = app.state::<AppState>();
    let mut fired = state.fired.lock().unwrap();
    for m in &snap.meters {
        let prev = *fired.get(&m.key).unwrap_or(&0);
        let level = if m.percent >= 95.0 {
            95
        } else if m.percent >= 80.0 {
            80
        } else {
            0
        };
        if level > prev {
            let lead = if level == 95 {
                "You're almost at this limit."
            } else {
                "You've used most of this limit."
            };
            notify(
                app,
                &format!("{} at {}%", m.label, m.percent.round()),
                &format!("{lead} {}", resets_in(&m.resets_at)),
            );
            fired.insert(m.key.clone(), level);
        } else if prev > 0 && m.percent < 50.0 {
            notify(
                app,
                &format!("{} reset", m.label),
                "This limit has reset. You're back to full.",
            );
            fired.insert(m.key.clone(), 0);
        }
    }
}

fn color_for(p: f64) -> [u8; 3] {
    if p >= 90.0 {
        [0xE2, 0x4B, 0x4A]
    } else if p >= 70.0 {
        [0xEF, 0x9F, 0x27]
    } else {
        [0x63, 0x99, 0x22]
    }
}

/// A ring that fills clockwise from the top with the highest meter's percent.
fn ring_icon(pct: Option<f64>) -> Image<'static> {
    const S: u32 = 32;
    let mut buf = vec![0u8; (S * S * 4) as usize];
    let (outer, inner) = (15.5_f64, 9.0_f64);
    let col = pct.map(color_for);
    let frac = pct.map(|p| (p / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);
    for y in 0..S {
        for x in 0..S {
            let dx = x as f64 + 0.5 - 16.0;
            let dy = y as f64 + 0.5 - 16.0;
            let r = (dx * dx + dy * dy).sqrt();
            let cover = ((outer - r).min(r - inner) + 0.5).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let ang = dx.atan2(-dy);
            let a = (if ang < 0.0 { ang + TAU } else { ang }) / TAU;
            let (rgb, alpha) = match col {
                Some(c) if a <= frac => (c, 255.0),
                _ => ([0x88, 0x87, 0x80], 150.0),
            };
            let i = ((y * S + x) * 4) as usize;
            buf[i..i + 3].copy_from_slice(&rgb);
            buf[i + 3] = (alpha * cover) as u8;
        }
    }
    Image::new_owned(buf, S, S)
}

fn update_tray(app: &AppHandle, snap: &Snapshot) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else { return };
    let top = snap
        .meters
        .iter()
        .map(|m| m.percent)
        .fold(None, |a: Option<f64>, p| Some(a.map_or(p, |x| x.max(p))));
    let _ = tray.set_icon(Some(ring_icon(top)));
    let tip = if snap.meters.is_empty() {
        snap.error.clone().unwrap_or_else(|| "Claude usage".into())
    } else {
        snap.meters
            .iter()
            .map(|m| format!("{} {}%", m.label, m.percent.round()))
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let _ = tray.set_tooltip(Some(tip));
    #[cfg(target_os = "macos")]
    let _ = tray.set_title(top.map(|p| format!("{}%", p.round())));
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_always_on_top(true);
        let _ = w.set_focus();
    }
}

fn toggle_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            show_window(app);
        }
    }
}

// ---------- commands for the window ----------

#[tauri::command]
fn get_snapshot(state: tauri::State<AppState>) -> Snapshot {
    state.last.lock().unwrap().clone()
}

#[tauri::command]
async fn refresh_now(app: AppHandle) {
    let _ = tauri::async_runtime::spawn_blocking(move || refresh(&app)).await;
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(tauri_plugin_window_state::StateFlags::POSITION)
                .build(),
        )
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![get_snapshot, refresh_now])
        .on_window_event(|w, e| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let show = MenuItem::with_id(app, "show", "Show meter", true, None::<&str>)?;
            let refresh_item = MenuItem::with_id(app, "refresh", "Refresh now", true, None::<&str>)?;
            let at_login = app.autolaunch().is_enabled().unwrap_or(false);
            let login = CheckMenuItem::with_id(app, "login", "Start at login", true, at_login, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&show, &refresh_item, &sep, &login, &quit])?;
            let login_item = login.clone();

            TrayIconBuilder::with_id(TRAY_ID)
                .icon(ring_icon(None))
                .tooltip("Claude usage")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, ev| match ev.id().as_ref() {
                    "show" => show_window(app),
                    "refresh" => {
                        let a = app.clone();
                        std::thread::spawn(move || refresh(&a));
                    }
                    "login" => {
                        let al = app.autolaunch();
                        let on = al.is_enabled().unwrap_or(false);
                        let _ = if on { al.disable() } else { al.enable() };
                        let _ = login_item.set_checked(al.is_enabled().unwrap_or(!on));
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        toggle_window(tray.app_handle());
                    }
                })
                .build(app)?;

            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                refresh(&handle);
                std::thread::sleep(Duration::from_secs(POLL_SECS));
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Claude Usage Meter");
}
