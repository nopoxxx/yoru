use crate::db::Database;
use crate::importers::steam::find_steam_roots;
use crate::models::{AppSettings, GameLaunchTarget, PrefixSnapshot, PrefixStatus, ShaderCacheEntry};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Resolves wine & wineserver binaries from a Proton directory or system PATH.
fn resolve_wine_binaries(proton_version: Option<&str>) -> (String, String, Option<PathBuf>) {
    if let Some(p) = proton_version.filter(|s| !s.trim().is_empty()) {
        let base = PathBuf::from(p);
        for sub in ["files/bin", "dist/bin"] {
            let bin_dir = base.join(sub);
            let wine = bin_dir.join("wine");
            let ws = bin_dir.join("wineserver");
            if wine.is_file() {
                return (
                    wine.to_string_lossy().to_string(),
                    if ws.is_file() {
                        ws.to_string_lossy().to_string()
                    } else {
                        "wineserver".to_string()
                    },
                    Some(bin_dir),
                );
            }
        }
    }
    ("wine".to_string(), "wineserver".to_string(), None)
}

pub fn kill_wineserver(prefix: &str, proton_version: Option<&str>) -> Result<(), String> {
    let (_, ws, _) = resolve_wine_binaries(proton_version);
    let _ = Command::new(&ws)
        .arg("-k")
        .env("WINEPREFIX", prefix)
        .status();
    Ok(())
}

pub fn run_prefix_tool(target: &GameLaunchTarget, tool: &str) -> Result<(), String> {
    let prefix = target
        .wine_prefix
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "У этой цели запуска не задан WINEPREFIX".to_string())?;

    let (wine_bin, ws_bin, bin_dir) = resolve_wine_binaries(target.proton_version.as_deref());
    let work_dir = target
        .install_dir
        .as_deref()
        .unwrap_or(prefix);

    let path_env = if let Some(ref bd) = bin_dir {
        let cur = std::env::var("PATH").unwrap_or_default();
        format!("{}:{cur}", bd.to_string_lossy())
    } else {
        std::env::var("PATH").unwrap_or_default()
    };

    match tool {
        "winecfg" | "regedit" | "taskmgr" => {
            let _ = std::fs::create_dir_all(prefix);
            Command::new(&wine_bin)
                .arg(tool)
                .env("WINEPREFIX", prefix)
                .env("PATH", &path_env)
                .spawn()
                .map_err(|e| format!("Не удалось запустить {tool} ({wine_bin}): {e}"))?;
            Ok(())
        }
        "winetricks" => {
            let _ = std::fs::create_dir_all(prefix);
            Command::new("winetricks")
                .arg("--gui")
                .env("WINEPREFIX", prefix)
                .env("WINE", &wine_bin)
                .env("WINESERVER", &ws_bin)
                .env("PATH", &path_env)
                .spawn()
                .map_err(|e| format!("Не удалось запустить winetricks (установлен?): {e}"))?;
            Ok(())
        }
        "wineserver_kill" => kill_wineserver(prefix, target.proton_version.as_deref()),
        "kitty" => {
            let _ = std::fs::create_dir_all(prefix);
            let mut cmd = Command::new("kitty");
            cmd.arg("--directory")
                .arg(work_dir)
                .env("WINEPREFIX", prefix)
                .env("WINE", &wine_bin)
                .env("PATH", &path_env);
            if let Some(ref p) = target.proton_version {
                cmd.env("PROTONPATH", p);
            }
            cmd.spawn()
                .map_err(|e| format!("Не удалось открыть kitty в префиксе: {e}"))?;
            Ok(())
        }
        "prefix_dir" => {
            let _ = std::fs::create_dir_all(prefix);
            Command::new("xdg-open")
                .arg(prefix)
                .spawn()
                .map_err(|e| format!("Не удалось открыть папку префикса: {e}"))?;
            Ok(())
        }
        "saves_dir" => {
            // Prefer drive_c/users/steamuser or drive_c/users/<user>
            let pfx = PathBuf::from(prefix);
            let candidates = [
                pfx.join("pfx/drive_c/users/steamuser"),
                pfx.join("drive_c/users/steamuser"),
                pfx.join("pfx/drive_c/users"),
                pfx.join("drive_c/users"),
                pfx,
            ];
            let open_target = candidates
                .into_iter()
                .find(|p| p.exists())
                .unwrap_or_else(|| PathBuf::from(prefix));
            Command::new("xdg-open")
                .arg(&open_target)
                .spawn()
                .map_err(|e| format!("Не удалось открыть папку сейвов: {e}"))?;
            Ok(())
        }
        "game_dir" => {
            Command::new("xdg-open")
                .arg(work_dir)
                .spawn()
                .map_err(|e| format!("Не удалось открыть папку игры: {e}"))?;
            Ok(())
        }
        other => Err(format!("Неизвестный инструмент префикса: {other}")),
    }
}

fn snapshots_root(game_id: &str) -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("nopox-launcher")
        .join("prefix-snapshots")
        .join(game_id)
}

fn detect_fs_type(path: &Path) -> String {
    let probe = if path.exists() {
        path.to_path_buf()
    } else {
        path.ancestors()
            .find(|a| a.exists())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"))
    };
    Command::new("stat")
        .args(["-f", "-c", "%T"])
        .arg(&probe)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_ascii_lowercase())
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn get_prefix_status(game_id: &str, prefix_path: &str) -> PrefixStatus {
    let p = Path::new(prefix_path);
    let fs_type = detect_fs_type(p);
    let is_btrfs = fs_type == "btrfs";
    let mut snapshots = Vec::new();

    let snap_dir = snapshots_root(game_id);
    if let Ok(entries) = std::fs::read_dir(&snap_dir) {
        for entry in entries.flatten() {
            let ep = entry.path();
            if !ep.is_dir() {
                continue;
            }
            let Some(name) = ep.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let (ts, label) = if let Some((ts_str, lbl)) = name.split_once('_') {
                (ts_str.parse::<i64>().unwrap_or(0), lbl.to_string())
            } else {
                (0, name.to_string())
            };
            snapshots.push(PrefixSnapshot {
                id: name.to_string(),
                label,
                created_at: ts,
                path: ep.to_string_lossy().to_string(),
            });
        }
    }
    snapshots.sort_by(|a, b| b.created_at.cmp(&a.created_at));

    PrefixStatus {
        exists: p.is_dir(),
        is_btrfs,
        fs_type,
        snapshots,
    }
}

pub fn create_prefix_snapshot(
    game_id: &str,
    prefix_path: &str,
    label: &str,
) -> Result<PrefixSnapshot, String> {
    let src = Path::new(prefix_path);
    if !src.is_dir() {
        return Err("Префикс ещё не создан — сначала запусти игру хотя бы один раз".to_string());
    }
    let fs_type = detect_fs_type(src);
    if fs_type != "btrfs" {
        return Err(format!(
            "Мгновенные zero-copy снапшоты требуют Btrfs (текущая ФС: {fs_type})"
        ));
    }

    let safe_label: String = label
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' })
        .take(40)
        .collect();
    let safe_label = if safe_label.is_empty() {
        "snapshot".to_string()
    } else {
        safe_label
    };
    let ts = chrono::Utc::now().timestamp();
    let snap_id = format!("{ts}_{safe_label}");
    let root = snapshots_root(game_id);
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let dst = root.join(&snap_id);

    let status = Command::new("cp")
        .args(["-a", "--reflink=always"])
        .arg(src)
        .arg(&dst)
        .status()
        .map_err(|e| format!("cp --reflink=always failed: {e}"))?;

    if !status.success() {
        return Err("Не удалось создать Btrfs reflink-снапшот (убедись, что снапшоты и префикс на одном разделе Btrfs)".to_string());
    }

    Ok(PrefixSnapshot {
        id: snap_id,
        label: safe_label,
        created_at: ts,
        path: dst.to_string_lossy().to_string(),
    })
}

pub fn restore_prefix_snapshot(
    game_id: &str,
    prefix_path: &str,
    snapshot_id: &str,
) -> Result<(), String> {
    if snapshot_id.contains('/') || snapshot_id.contains("..") {
        return Err("Некорректный ID снапшота".to_string());
    }
    let snap_path = snapshots_root(game_id).join(snapshot_id);
    if !snap_path.is_dir() {
        return Err("Снапшот не найден".to_string());
    }
    let dst = Path::new(prefix_path);
    let _ = kill_wineserver(prefix_path, None);

    if dst.exists() {
        std::fs::remove_dir_all(dst).map_err(|e| format!("Не удалось очистить префикс: {e}"))?;
    }
    let status = Command::new("cp")
        .args(["-a", "--reflink=always"])
        .arg(&snap_path)
        .arg(dst)
        .status()
        .map_err(|e| format!("Не удалось восстановить снапшот: {e}"))?;

    if !status.success() {
        return Err("Ошибка восстановления Btrfs reflink-снапшота".to_string());
    }
    Ok(())
}

pub fn delete_prefix_snapshot(game_id: &str, snapshot_id: &str) -> Result<(), String> {
    if snapshot_id.contains('/') || snapshot_id.contains("..") {
        return Err("Некорректный ID снапшота".to_string());
    }
    let snap_path = snapshots_root(game_id).join(snapshot_id);
    if snap_path.is_dir() {
        std::fs::remove_dir_all(&snap_path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn dir_size(path: &Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    let mut total = 0u64;
    for entry in walkdir::WalkDir::new(path).into_iter().flatten() {
        if let Ok(m) = entry.metadata() {
            if m.is_file() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

pub fn list_shader_caches(db: &Database, settings: &AppSettings) -> Result<Vec<ShaderCacheEntry>, String> {
    let games = db.list_games()?;
    let steam_roots = find_steam_roots(&settings.steam_path);
    let mut result = Vec::new();

    for g in games {
        let sdirs = crate::runners::resolve_game_shader_dirs(settings, &g.id);
        let dxvk_bytes = dir_size(&sdirs.dxvk) + dir_size(&sdirs.mesa) + dir_size(&sdirs.nvidia);
        let vkd3d_bytes = dir_size(&sdirs.vkd3d);
        let mut steam_bytes = 0u64;
        if let Some(ref app_id) = g.steam_app_id {
            for root in &steam_roots {
                let sc = root.join("steamapps/shadercache").join(app_id);
                if sc.is_dir() {
                    steam_bytes = steam_bytes.saturating_add(dir_size(&sc));
                }
            }
        }
        let total = dxvk_bytes + vkd3d_bytes + steam_bytes;
        if total > 0 {
            result.push(ShaderCacheEntry {
                game_id: g.id,
                game_title: g.title,
                dxvk_bytes,
                vkd3d_bytes,
                steam_bytes,
                total_bytes: total,
            });
        }
    }
    result.sort_by(|a, b| b.total_bytes.cmp(&a.total_bytes));
    Ok(result)
}

pub fn clear_shader_cache(
    db: &Database,
    settings: &AppSettings,
    game_id: &str,
) -> Result<u64, String> {
    let game = db.get_game(game_id)?;
    let sdirs = crate::runners::resolve_game_shader_dirs(settings, game_id);
    let mut freed = 0u64;

    for d in [&sdirs.dxvk, &sdirs.vkd3d, &sdirs.mesa, &sdirs.nvidia] {
        if d.exists() {
            freed += dir_size(d);
            let _ = std::fs::remove_dir_all(d);
        }
    }

    if let Some(app_id) = game.and_then(|g| g.steam_app_id) {
        for root in find_steam_roots(&settings.steam_path) {
            let sc = root.join("steamapps/shadercache").join(&app_id);
            if sc.is_dir() {
                freed += dir_size(&sc);
                let _ = std::fs::remove_dir_all(&sc);
            }
        }
    }

    Ok(freed)
}

/// Builds the Steam `LaunchOptions` prefix for a game's isolated shader cache.
fn build_steam_shader_env_prefix(settings: &AppSettings, game_id: &str) -> String {
    let sdirs = crate::runners::resolve_game_shader_dirs(settings, game_id);
    let mut parts: Vec<String> = Vec::new();
    if settings.shader_cache_include_mesa {
        let _ = std::fs::create_dir_all(&sdirs.mesa);
        let _ = std::fs::create_dir_all(&sdirs.nvidia);
        let max_sz = if settings.shader_cache_max_size.eq_ignore_ascii_case("unlimited") {
            "100G"
        } else if settings.shader_cache_max_size.trim().is_empty() {
            "10G"
        } else {
            settings.shader_cache_max_size.trim()
        };
        parts.push(format!(
            "MESA_SHADER_CACHE_DIR='{}'",
            sdirs.mesa.to_string_lossy()
        ));
        parts.push(format!("MESA_SHADER_CACHE_MAX_SIZE={max_sz}"));
        parts.push(format!(
            "__GL_SHADER_DISK_CACHE_PATH='{}'",
            sdirs.nvidia.to_string_lossy()
        ));
        parts.push("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1".to_string());
    }
    if settings.shader_cache_include_dxvk_vkd3d {
        let _ = std::fs::create_dir_all(&sdirs.dxvk);
        let _ = std::fs::create_dir_all(&sdirs.vkd3d);
        parts.push(format!(
            "DXVK_STATE_CACHE_PATH='{}'",
            sdirs.dxvk.to_string_lossy()
        ));
        parts.push(format!(
            "VKD3D_SHADER_CACHE_PATH='{}'",
            sdirs.vkd3d.to_string_lossy()
        ));
    }
    parts.join(" ")
}

/// Strips any Yoru-managed shader env vars from an existing Steam LaunchOptions string.
fn strip_shader_env_tokens(raw: &str) -> String {
    let prefixes = [
        "MESA_SHADER_CACHE_DIR=",
        "MESA_SHADER_CACHE_MAX_SIZE=",
        "MESA_SHADER_CACHE_DISABLE=",
        "__GL_SHADER_DISK_CACHE_PATH=",
        "__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=",
        "DXVK_STATE_CACHE_PATH=",
        "VKD3D_SHADER_CACHE_PATH=",
    ];
    let mut out = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut tok = String::new();
        let mut in_single = false;
        for ch in chars.by_ref() {
            if ch == '\'' {
                in_single = !in_single;
                tok.push(ch);
            } else if ch.is_whitespace() && !in_single {
                break;
            } else {
                tok.push(ch);
            }
        }
        if !prefixes.iter().any(|p| tok.starts_with(p)) {
            out.push(tok);
        }
    }
    out.join(" ")
}

/// Injects or removes Yoru's per-game shader cache env vars in Steam's `userdata/*/config/localconfig.vdf`
/// so Steam games launched via `steam -applaunch` (or directly in Steam) always use the configured
/// `MESA_SHADER_CACHE_DIR` / `DXVK_STATE_CACHE_PATH` / `VKD3D_SHADER_CACHE_PATH`.
/// Returns `(updated_apps_count, steam_is_currently_running)`.
pub fn sync_steam_shader_launch_options(
    db: &Database,
    settings: &AppSettings,
    apply: bool,
) -> Result<(usize, bool), String> {
    let games = db.list_games()?;
    let mut app_to_game: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for g in games {
        if let Some(aid) = g.steam_app_id.filter(|s| !s.trim().is_empty()) {
            app_to_game.insert(aid, g.id);
        }
    }
    if app_to_game.is_empty() {
        return Ok((0, false));
    }

    let steam_running = Command::new("pgrep")
        .args(["-x", "steam"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    let mut vdf_paths = Vec::new();
    for root in find_steam_roots(&settings.steam_path) {
        let ud = root.join("userdata");
        if let Ok(rd) = std::fs::read_dir(&ud) {
            for entry in rd.flatten() {
                let p = entry.path().join("config").join("localconfig.vdf");
                if p.is_file() {
                    vdf_paths.push(p);
                }
            }
        }
    }
    if vdf_paths.is_empty() {
        return Err("Не найден Steam localconfig.vdf".to_string());
    }

    let mut total_updated = 0usize;
    for vdf_path in vdf_paths {
        let content = std::fs::read_to_string(&vdf_path)
            .map_err(|e| format!("Ошибка чтения {}: {e}", vdf_path.display()))?;
        let lines: Vec<&str> = content.lines().collect();
        let mut out_lines: Vec<String> = Vec::with_capacity(lines.len() + 64);

        // Track brace depth & whether we are inside Software -> Valve -> Steam -> apps -> <appid>
        let mut stack: Vec<String> = Vec::new();
        let mut pending_key: Option<String> = None;
        let mut cur_app: Option<(String, usize, bool)> = None; // (app_id, brace_depth, saw_launch_opts)
        let mut modified = false;

        for line in &lines {
            let trimmed = line.trim();
            if trimmed == "{" {
                let key = pending_key.take().unwrap_or_default();
                let in_apps = stack.last().map(|s| s.eq_ignore_ascii_case("apps")).unwrap_or(false);
                stack.push(key.clone());
                if in_apps && app_to_game.contains_key(&key) {
                    cur_app = Some((key, stack.len(), false));
                }
                out_lines.push((*line).to_string());
                continue;
            }
            if trimmed == "}" {
                if let Some((aid, depth, saw_lo)) = cur_app.clone() {
                    if stack.len() == depth {
                        if apply && !saw_lo {
                            if let Some(gid) = app_to_game.get(&aid) {
                                let prefix = build_steam_shader_env_prefix(settings, gid);
                                if !prefix.is_empty() {
                                    let indent = line
                                        .chars()
                                        .take_while(|c| c.is_whitespace())
                                        .collect::<String>();
                                    out_lines.push(format!(
                                        "{indent}\t\"LaunchOptions\"\t\t\"{prefix} %command%\""
                                    ));
                                    total_updated += 1;
                                    modified = true;
                                }
                            }
                        }
                        cur_app = None;
                    }
                }
                stack.pop();
                pending_key = None;
                out_lines.push((*line).to_string());
                continue;
            }

            // Parse `"Key"` or `"Key"  "Value"`
            if let Some(rest) = trimmed.strip_prefix('"') {
                if let Some(end_k) = rest.find('"') {
                    let key = &rest[..end_k];
                    let after_k = rest[end_k + 1..].trim();
                    if after_k.is_empty() {
                        pending_key = Some(key.to_string());
                    } else if let Some(val_rest) = after_k.strip_prefix('"') {
                        if key.eq_ignore_ascii_case("LaunchOptions") {
                            if let Some((ref aid, depth, ref mut saw_lo)) = cur_app {
                                if stack.len() == depth {
                                    *saw_lo = true;
                                    let existing_val = val_rest.strip_suffix('"').unwrap_or(val_rest);
                                    let cleaned = strip_shader_env_tokens(existing_val);
                                    let new_val = if apply {
                                        if let Some(gid) = app_to_game.get(aid) {
                                            let prefix = build_steam_shader_env_prefix(settings, gid);
                                            if prefix.is_empty() {
                                                cleaned
                                            } else if cleaned.is_empty() {
                                                format!("{prefix} %command%")
                                            } else if cleaned.contains("%command%") {
                                                format!("{prefix} {cleaned}")
                                            } else {
                                                format!("{prefix} %command% {cleaned}")
                                            }
                                        } else {
                                            cleaned
                                        }
                                    } else if cleaned.trim() == "%command%" {
                                        String::new()
                                    } else {
                                        cleaned
                                    };
                                    let indent = line
                                        .chars()
                                        .take_while(|c| c.is_whitespace())
                                        .collect::<String>();
                                    out_lines.push(format!(
                                        "{indent}\"LaunchOptions\"\t\t\"{new_val}\""
                                    ));
                                    if new_val != existing_val {
                                        total_updated += 1;
                                        modified = true;
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            out_lines.push((*line).to_string());
        }

        if modified {
            let mut joined = out_lines.join("\n");
            if content.ends_with('\n') {
                joined.push('\n');
            }
            std::fs::write(&vdf_path, joined)
                .map_err(|e| format!("Ошибка записи {}: {e}", vdf_path.display()))?;
        }
    }

    Ok((total_updated, steam_running))
}
