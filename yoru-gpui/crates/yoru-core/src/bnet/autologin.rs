use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Sleeps for a pseudo-random duration in `[min_ms, max_ms]` so input timing feels human-like.
fn sleep_jitter_ms(min_ms: u64, max_ms: u64) {
    let span = max_ms.saturating_sub(min_ms).max(1);
    let mut x = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    let ms = min_ms + (x % (span + 1));
    std::thread::sleep(Duration::from_millis(ms));
}

const KEYRING_SERVICE: &str = "yoru-bnet";
const KEYRING_EMAIL_ACCOUNT: &str = "email";
const KEYRING_PASS_ACCOUNT: &str = "password";

/// Stores Battle.net email & password securely in the Linux Secret Service keyring (`secret-tool`).
/// Credentials are NEVER stored in SQLite or synced via Git Sync.
pub fn save_credentials(email: &str, password: &str) -> Result<(), String> {
    store_secret(KEYRING_EMAIL_ACCOUNT, "Yoru Battle.net Email", email.trim())?;
    if !password.is_empty() {
        store_secret(KEYRING_PASS_ACCOUNT, "Yoru Battle.net Password", password)?;
    }
    Ok(())
}

/// Clears stored Battle.net credentials from the Linux Secret Service keyring.
pub fn clear_credentials() -> Result<(), String> {
    let _ = Command::new("secret-tool")
        .args(["clear", "service", KEYRING_SERVICE, "account", KEYRING_EMAIL_ACCOUNT])
        .status();
    let _ = Command::new("secret-tool")
        .args(["clear", "service", KEYRING_SERVICE, "account", KEYRING_PASS_ACCOUNT])
        .status();
    Ok(())
}

/// Reads stored `(email, password)` from the Linux Secret Service keyring.
pub fn load_credentials() -> (Option<String>, Option<String>) {
    let email = lookup_secret(KEYRING_EMAIL_ACCOUNT);
    let pass = lookup_secret(KEYRING_PASS_ACCOUNT);
    (email, pass)
}

pub fn has_saved_password() -> bool {
    lookup_secret(KEYRING_PASS_ACCOUNT)
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

fn store_secret(account: &str, label: &str, value: &str) -> Result<(), String> {
    let mut child = Command::new("secret-tool")
        .args([
            "store",
            &format!("--label={label}"),
            "service",
            KEYRING_SERVICE,
            "account",
            account,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Не удалось запустить secret-tool: {e}"))?;

    if let Some(ref mut stdin) = child.stdin {
        stdin
            .write_all(value.as_bytes())
            .map_err(|e| format!("Ошибка записи в secret-tool: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("Ошибка secret-tool: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "secret-tool ошибка: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn lookup_secret(account: &str) -> Option<String> {
    let out = Command::new("secret-tool")
        .args(["lookup", "service", KEYRING_SERVICE, "account", account])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

/// Returns `true` ONLY if the currently focused window on `niri` belongs to a Battle.net game
/// (prevents credentials from ever being pasted into a browser, chat, or terminal).
pub fn is_bnet_game_focused_on_niri() -> bool {
    let Ok(out) = Command::new("niri")
        .args(["msg", "-j", "focused-window"])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return false;
    };
    let app_id = val
        .get("app_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let title = val
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let hay = format!("{app_id} {title}");
    [
        "overwatch",
        "world of warcraft",
        "wow.exe",
        "wowclassic",
        "hearthstone",
        "diablo",
        "starcraft",
        "heroes of the storm",
        "warcraft",
        "battle.net",
    ]
    .iter()
    .any(|kw| hay.contains(kw))
}

fn ydotool_env_cmd() -> Command {
    let mut cmd = Command::new("ydotool");
    if std::env::var_os("YDOTOOL_SOCKET").is_none() {
        if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
            let sock = format!("{rt}/.ydotool_socket");
            if std::path::Path::new(&sock).exists() {
                cmd.env("YDOTOOL_SOCKET", sock);
            }
        }
    }
    cmd
}

fn paste_text_layout_safe(text: &str) -> Result<(), String> {
    let mut cp = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("wl-copy error: {e}"))?;
    if let Some(ref mut stdin) = cp.stdin {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("wl-copy write error: {e}"))?;
    }
    let _ = cp.wait();
    sleep_jitter_ms(110, 240);

    // Linux input keycodes: 29 = KEY_LEFTCTRL, 47 = KEY_V
    let st = ydotool_env_cmd()
        .args(["key", "29:1", "47:1", "47:0", "29:0"])
        .status()
        .map_err(|e| format!("ydotool paste error: {e}"))?;
    if !st.success() {
        return Err("ydotool не смог отправить Ctrl+V (проверь ydotoold)".to_string());
    }
    sleep_jitter_ms(180, 340);
    Ok(())
}

fn send_key(code: u32) -> Result<(), String> {
    let down = format!("{code}:1");
    let up = format!("{code}:0");
    let st = ydotool_env_cmd()
        .args(["key", &down, &up])
        .status()
        .map_err(|e| format!("ydotool key error: {e}"))?;
    if !st.success() {
        return Err(format!("ydotool error sending key {code}"));
    }
    sleep_jitter_ms(220, 440);
    Ok(())
}

fn clear_clipboard() {
    let _ = Command::new("wl-copy").arg("--clear").status();
}

/// Performs the layout-safe, `niri`-focused-window-guarded login paste macro.
/// If `password_only` is true, pastes only the password and presses Enter.
/// Otherwise selects all (`Ctrl+A`), pastes email, presses `Tab`, pastes password, presses `Enter`,
/// and immediately clears the clipboard.
pub fn perform_guarded_bnet_login(password_only: bool) -> Result<(), String> {
    if !is_bnet_game_focused_on_niri() {
        return Err("Окно игры Battle.net не в фокусе — ввод отменён для безопасности".to_string());
    }
    let (email_opt, pass_opt) = load_credentials();
    let pass = pass_opt
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Пароль Battle.net не задан в Настройки → Аккаунты".to_string())?;

    sleep_jitter_ms(220, 520);

    if !password_only {
        let email = email_opt
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Почта Battle.net не задана в Настройки → Аккаунты".to_string())?;
        // Ctrl+A (29=Ctrl, 30=A) to clear any pre-filled email, then paste email + Tab (15)
        let _ = ydotool_env_cmd()
            .args(["key", "29:1", "30:1", "30:0", "29:0"])
            .status();
        sleep_jitter_ms(140, 290);
        paste_text_layout_safe(&email)?;
        sleep_jitter_ms(320, 680);
        send_key(15)?; // KEY_TAB
        sleep_jitter_ms(240, 520);
    }

    // Re-check focus right before pasting password
    if !is_bnet_game_focused_on_niri() {
        clear_clipboard();
        return Err("Фокус ушёл с окна игры — ввод пароля отменён".to_string());
    }

    paste_text_layout_safe(&pass)?;
    sleep_jitter_ms(420, 880);
    send_key(28)?; // KEY_ENTER
    sleep_jitter_ms(400, 650);
    clear_clipboard();
    Ok(())
}

/// Tracks one-shot Battle.net auto-login state per game launch so auto-timer and hotkey never double-paste.
#[derive(Default, Clone)]
pub struct BnetAutoLoginGuard {
    armed: Arc<AtomicBool>,
}

impl BnetAutoLoginGuard {
    /// Arms a new one-shot auto-login session when a Battle.net game is launched.
    /// If `auto_enabled` is true, spawns a background watcher that waits for the game window
    /// to take focus on `niri`, waits `delay_secs`, and runs the login macro once.
    pub fn arm_for_launch(&self, auto_enabled: bool, delay_secs: u32, password_only: bool) {
        self.armed.store(true, Ordering::SeqCst);
        if !auto_enabled || !has_saved_password() {
            return;
        }
        let armed = self.armed.clone();
        let delay = Duration::from_secs(delay_secs.clamp(2, 30) as u64);
        std::thread::spawn(move || {
            // Wait up to 90s for the Battle.net game window to appear & gain focus on niri
            let wait_start = Instant::now();
            while wait_start.elapsed() < Duration::from_secs(90) {
                if !armed.load(Ordering::SeqCst) {
                    return; // Already triggered via one-shot hotkey or disarmed
                }
                if is_bnet_game_focused_on_niri() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            if !armed.load(Ordering::SeqCst) || !is_bnet_game_focused_on_niri() {
                return;
            }
            // Wait configured delay for login fields to finish loading
            let mut slept = Duration::ZERO;
            while slept < delay {
                if !armed.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
                slept += Duration::from_millis(250);
            }
            // Atomically consume one-shot arm so hotkey & timer can never fire twice
            if armed.swap(false, Ordering::SeqCst) {
                let _ = perform_guarded_bnet_login(password_only);
            }
        });
    }

    pub fn disarm(&self) {
        self.armed.store(false, Ordering::SeqCst);
    }

    /// Consumes the one-shot hotkey/tray trigger and runs the guarded login macro immediately.
    pub fn trigger_oneshot(&self, password_only: bool) -> Result<(), String> {
        if !self.armed.swap(false, Ordering::SeqCst) {
            return Err("Одноразовый авто-вход уже сработал для этой сессии".to_string());
        }
        if let Err(e) = perform_guarded_bnet_login(password_only) {
            // Re-arm if it failed because the game window wasn't focused yet!
            self.armed.store(true, Ordering::SeqCst);
            return Err(e);
        }
        Ok(())
    }
}
