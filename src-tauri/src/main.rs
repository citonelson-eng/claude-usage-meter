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

const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";

const NO_LOGIN: &str = "Sign in to Claude Code first: run claude in a terminal, then type /login.";
const EXPIRED: &str = "Your Claude Code sign-in expired. Open Claude Code once to refresh it.";
const SIGNED_OUT: &str = "Claude Code is signed out. Run claude in a terminal, then type /login.";

#[derive(Serialize, Clone)]
struct Meter {
    key: String,
    label: String,
    short: String,
    percent: f64,
    resets_at: Option<String>,
    window_secs: Option<i64>,
}

#[derive(Serialize, Clone)]
struct Share {
    name: String,
    percent: f64,
}

#[derive(Serialize, Clone, Default)]
struct Snapshot {
    meters: Vec<Meter>,
    weekly_shares: Vec<Share>,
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

#[derive(Clone)]
enum Store {
    #[cfg(target_os = "macos")]
    Keychain,
    File(PathBuf),
}

fn credentials_file() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")))
        .map(|d| d.join(".credentials.json"))
}

fn credentials_json() -> Option<(String, Store)> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-w"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    return Some((s, Store::Keychain));
                }
            }
        }
    }
    let path = credentials_file()?;
    let s = std::fs::read_to_string(&path).ok()?;
    Some((s, Store::File(path)))
}

#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

fn save_credentials(json: &str, store: &Store) -> Result<(), String> {
    match store {
        #[cfg(target_os = "macos")]
        Store::Keychain => {
            let user = std::env::var("USER").unwrap_or_default();
            let ok = std::process::Command::new("/usr/bin/security")
                .args(["add-generic-password", "-U", "-a", &user, "-s", KEYCHAIN_SERVICE, "-w", json])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if ok { Ok(()) } else { Err("keychain write failed".into()) }
        }
        Store::File(path) => {
            let tmp = path.with_extension("json.meter-tmp");
            std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, path).map_err(|e| e.to_string())
        }
    }
}

struct Creds {
    token: String,
    plan: Option<String>,
    expires_at: Option<i64>,
    doc: Value,
    store: Store,
}

fn read_creds() -> Result<Creds, String> {
    let (raw, store) = credentials_json().ok_or(NO_LOGIN)?;
    let doc: Value = serde_json::from_str(&raw).map_err(|_| NO_LOGIN.to_string())?;
    let o = doc.get("claudeAiOauth").ok_or(NO_LOGIN)?;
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
    Ok(Creds { token, plan, expires_at, doc, store })
}

/// Renews an expired sign-in the same way Claude Code does, and saves the result
/// back where Claude Code keeps it, so Claude Code stays signed in too.
fn renew(c: &mut Creds) -> Result<(), String> {
    let o = c.doc.get("claudeAiOauth").ok_or(NO_LOGIN)?;
    let refresh = o
        .get("refreshToken")
        .and_then(Value::as_str)
        .ok_or(EXPIRED)?
        .to_string();
    let scope = o
        .get("scopes")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let mut body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh,
        "client_id": CLIENT_ID,
    });
    if !scope.is_empty() {
        body["scope"] = Value::String(scope);
    }
    let resp = ureq::post(TOKEN_URL)
        .set("User-Agent", "claude-usage-meter/0.1")
        .timeout(Duration::from_secs(30))
        .send_json(body);
    let r: Value = match resp {
        Ok(r) => r.into_json().map_err(|_| EXPIRED.to_string())?,
        Err(ureq::Error::Status(_, _)) => return Err(SIGNED_OUT.into()),
        Err(_) => return Err("Can't reach Claude. Check your internet connection.".into()),
    };
    let access = r
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or(EXPIRED)?
        .to_string();
    let new_refresh = r
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or(refresh);
    let expires_at = Utc::now().timestamp_millis()
        + r.get("expires_in").and_then(Value::as_i64).unwrap_or(3600) * 1000;
    let oauth = c.doc["claudeAiOauth"].as_object_mut().ok_or(NO_LOGIN)?;
    oauth.insert("accessToken".into(), Value::String(access.clone()));
    oauth.insert("refreshToken".into(), Value::String(new_refresh));
    oauth.insert("expiresAt".into(), Value::from(expires_at));
    save_credentials(&c.doc.to_string(), &c.store)?;
    c.token = access;
    c.expires_at = Some(expires_at);
    Ok(())
}

// ---------- fetching and parsing usage ----------

enum CallErr {
    Status(u16),
    BadReply,
    Network,
}

fn call_usage(token: &str) -> Result<Value, CallErr> {
    match ureq::get(USAGE_URL)
        .set("Authorization", &format!("Bearer {token}"))
        .set("anthropic-beta", "oauth-2025-04-20")
        .set("User-Agent", "claude-usage-meter/0.1")
        .timeout(Duration::from_secs(20))
        .call()
    {
        Ok(r) => r.into_json().map_err(|_| CallErr::BadReply),
        Err(ureq::Error::Status(code, _)) => Err(CallErr::Status(code)),
        Err(_) => Err(CallErr::Network),
    }
}

fn fetch() -> Result<(Vec<Meter>, Vec<Share>, Option<String>), String> {
    let mut c = read_creds()?;
    // Claude Code renews its own sign-in while it runs. Only step in once it has
    // actually expired, so the two never renew at the same time.
    if c.expires_at.is_some_and(|exp| exp < Utc::now().timestamp_millis()) {
        renew(&mut c)?;
    }
    let mut resp = call_usage(&c.token);
    if matches!(resp, Err(CallErr::Status(401))) && renew(&mut c).is_ok() {
        resp = call_usage(&c.token);
    }
    let v: Value = match resp {
        Ok(v) => v,
        Err(CallErr::Status(401)) | Err(CallErr::Status(403)) => return Err(EXPIRED.into()),
        Err(CallErr::Status(429)) => {
            return Err("Claude is limiting usage checks. Trying again shortly.".into())
        }
        Err(CallErr::Status(code)) => {
            return Err(format!("Can't read usage right now (error {code})."))
        }
        Err(CallErr::BadReply) => return Err("Got an unexpected reply from Claude.".into()),
        Err(CallErr::Network) => {
            return Err("Can't reach Claude. Check your internet connection.".into())
        }
    };
    let meters = parse(&v);
    if meters.is_empty() {
        return Err("Can't read usage right now: the reply had no meters.".into());
    }
    Ok((meters, parse_shares(&v), c.plan))
}

/// The weekly limit split by product (Cowork, Chats, Claude Code...), largest first.
fn parse_shares(v: &Value) -> Vec<Share> {
    let mut out: Vec<Share> = v
        .pointer("/seven_day_breakdown/rows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    Some(Share {
                        name: r.get("display_name")?.as_str()?.to_string(),
                        percent: r.get("percent_of_limit")?.as_f64()?,
                    })
                })
                .filter(|s| s.percent >= 1.0)
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| b.percent.total_cmp(&a.percent));
    out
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
            Ok((meters, weekly_shares, plan)) => {
                *last = Snapshot {
                    meters,
                    weekly_shares,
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

/// 3x5 pixel digits, one row per byte (bits 2..0 = left..right).
fn glyph(c: char) -> [u8; 5] {
    match c {
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 6, 2, 2, 7],
        '2' => [7, 1, 7, 4, 7],
        '3' => [7, 1, 7, 1, 7],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 7, 1, 7],
        '6' => [7, 4, 7, 5, 7],
        '7' => [7, 1, 1, 1, 1],
        '8' => [7, 5, 7, 5, 7],
        '9' => [7, 5, 7, 1, 7],
        _ => [0, 0, 7, 0, 0],
    }
}

/// Signed distance from a pixel centre to a rounded rectangle.
fn rect_dist(px: f64, py: f64, x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> f64 {
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
    let qx = ((px - cx).abs() - (hw - r)).max(0.0);
    let qy = ((py - cy).abs() - (hh - r)).max(0.0);
    (qx * qx + qy * qy).sqrt() - r
}

/// One tray icon with both numbers: Session on the top half, Weekly on the
/// bottom half, each half coloured green / amber / red by its own value.
/// Windows tends to hide a second tray icon, so both live in one.
fn split_icon(session: Option<f64>, weekly: Option<f64>) -> Image<'static> {
    const S: u32 = 32;
    let mut buf = vec![0u8; (S * S * 4) as usize];
    for (half, pct) in [(0u32, session), (1u32, weekly)] {
        let col = pct.map(color_for).unwrap_or([0x88, 0x87, 0x80]);
        let ink: [u8; 3] = if pct.is_some_and(|p| (70.0..90.0).contains(&p)) {
            [0x41, 0x24, 0x02]
        } else {
            [0xFF, 0xFF, 0xFF]
        };
        let (top, bottom) = if half == 0 { (0.0, 15.25) } else { (16.75, 32.0) };
        for y in 0..S {
            for x in 0..S {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let cover = (0.5 - rect_dist(px, py, 0.0, top, 32.0, bottom, 4.0)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    let i = ((y * S + x) * 4) as usize;
                    buf[i..i + 3].copy_from_slice(&col);
                    buf[i + 3] = (cover * 255.0) as u8;
                }
            }
        }
        let text = match pct {
            Some(p) => format!("{}", p.round().clamp(0.0, 999.0) as i64),
            None => "-".into(),
        };
        let n = text.chars().count() as u32;
        let (sx, sy) = (if n <= 2 { 3 } else { 2 }, 2u32);
        let gap = if n <= 2 { 2 } else { 1 };
        let width = n * 3 * sx + (n - 1) * gap;
        let x0 = (S - width) / 2;
        let y0 = if half == 0 { 3 } else { 19 };
        for (i, c) in text.chars().enumerate() {
            let cx = x0 + i as u32 * (3 * sx + gap);
            for (row, bits) in glyph(c).iter().enumerate() {
                for colx in 0..3u32 {
                    if bits & (4 >> colx) == 0 {
                        continue;
                    }
                    for dy in 0..sy {
                        for dx in 0..sx {
                            let (x, y) = (cx + colx * sx + dx, y0 + row as u32 * sy + dy);
                            let i = ((y * S + x) * 4) as usize;
                            buf[i..i + 3].copy_from_slice(&ink);
                            buf[i + 3] = 255;
                        }
                    }
                }
            }
        }
    }
    Image::new_owned(buf, S, S)
}

fn tip_for(m: Option<&Meter>, name: &str, snap: &Snapshot) -> String {
    match m {
        Some(m) => format!("{name} {}% · {}", m.percent.round(), resets_in(&m.resets_at)),
        None => snap.error.clone().unwrap_or_else(|| format!("{name}: no data yet")),
    }
}

fn update_tray(app: &AppHandle, snap: &Snapshot) {
    let session = snap.meters.iter().find(|m| m.key == "five_hour");
    let weekly = snap.meters.iter().find(|m| m.key == "seven_day");

    #[cfg(target_os = "macos")]
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let top = snap
            .meters
            .iter()
            .map(|m| m.percent)
            .fold(None, |a: Option<f64>, p| Some(a.map_or(p, |x| x.max(p))));
        let _ = tray.set_icon(Some(ring_icon(top)));
        let fmt = |m: Option<&Meter>| m.map_or("–".to_string(), |m| format!("{}%", m.percent.round()));
        let _ = tray.set_title(Some(format!("S {}  W {}", fmt(session), fmt(weekly))));
        let _ = tray.set_tooltip(Some(format!(
            "{}\n{}",
            tip_for(session, "Session", snap),
            tip_for(weekly, "Weekly", snap)
        )));
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(tray) = app.tray_by_id(TRAY_ID) {
            let _ = tray.set_icon(Some(split_icon(
                session.map(|m| m.percent),
                weekly.map(|m| m.percent),
            )));
            let _ = tray.set_tooltip(Some(format!(
                "{}\n{}",
                tip_for(session, "Session (top)", snap),
                tip_for(weekly, "Weekly (bottom)", snap)
            )));
        }
    }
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

/// Puts the window in the bottom-right corner of the main screen, just above
/// the taskbar (or dock). Done twice: moving to a screen with a different
/// display scaling resizes the window, so the second pass uses the new size.
#[tauri::command]
async fn park_window(window: tauri::WebviewWindow) {
    for pass in 0..2 {
        let Ok(Some(m)) = window.primary_monitor() else { return };
        let Ok(size) = window.outer_size() else { return };
        let area = m.work_area();
        let margin = (8.0 * m.scale_factor()) as i32;
        let x = area.position.x + area.size.width as i32 - size.width as i32 - margin;
        let y = area.position.y + area.size.height as i32 - size.height as i32 - margin;
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
        if pass == 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}

#[tauri::command]
async fn refresh_now(app: AppHandle) {
    let _ = tauri::async_runtime::spawn_blocking(move || refresh(&app)).await;
}

fn main() {
    tauri::Builder::default()
        // Opening the app again while it's running just shows the meter card.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(tauri_plugin_window_state::StateFlags::POSITION)
                .build(),
        )
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![get_snapshot, refresh_now, park_window])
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

            app.handle().on_menu_event(move |app, ev| match ev.id().as_ref() {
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
            });

            // On a Mac one menu bar item shows both numbers as text. Windows tray
            // icons can't show text, so it gets two icons with the numbers drawn in.
            #[cfg(target_os = "macos")]
            let trays = [(TRAY_ID, ring_icon(None), "Claude usage")];
            #[cfg(not(target_os = "macos"))]
            let trays = [(TRAY_ID, split_icon(None, None), "Claude usage")];
            for (id, icon, tip) in trays {
                TrayIconBuilder::with_id(id)
                    .icon(icon)
                    .tooltip(tip)
                    .menu(&menu)
                    .show_menu_on_left_click(false)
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
            }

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
