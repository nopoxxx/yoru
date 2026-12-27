use crate::importers::steam::find_steam_roots;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkshopItem {
    pub id: String,
    pub app_id: String,
    pub title: String,
    pub description: String,
    pub preview_url: Option<String>,
    pub thumb_path: Option<String>,
    pub file_size: u64,
    pub subscriptions: u64,
    pub time_updated: u64,
    pub tags: Vec<String>,
    pub installed_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkshopSort {
    Trending,
    TopRated,
    MostRecent,
    Installed,
}

impl WorkshopSort {
    pub fn api_query_type(self) -> u32 {
        match self {
            Self::Trending | Self::Installed => 3, // RankedByTrend
            Self::TopRated => 0,                   // RankedByVote
            Self::MostRecent => 1,                 // RankedByPublicationDate
        }
    }

    pub fn web_sort(self) -> &'static str {
        match self {
            Self::Trending | Self::Installed => "trend",
            Self::TopRated => "toprated",
            Self::MostRecent => "mostrecent",
        }
    }
}

pub fn yoru_workshop_dir(app_id: &str) -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yoru")
        .join("workshop")
        .join(app_id)
}

pub fn workshop_thumb_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yoru")
        .join("workshop_thumbs")
}

/// Lists all locally installed Workshop item IDs -> folder paths for `app_id`,
/// checking both Yoru's managed Workshop dir and Steam's `steamapps/workshop/content/{app_id}`.
pub fn scan_installed_workshop_mods(
    app_id: &str,
    custom_steam_path: &str,
) -> std::collections::HashMap<String, PathBuf> {
    let mut found = std::collections::HashMap::new();

    // 1. Steam's own workshop directory
    for root in find_steam_roots(custom_steam_path) {
        let dir = root.join("steamapps/workshop/content").join(app_id);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                if entry.path().is_dir() {
                    let id = entry.file_name().to_string_lossy().to_string();
                    if id.chars().all(|c| c.is_ascii_digit()) {
                        found.insert(id, entry.path());
                    }
                }
            }
        }
    }

    // 2. Yoru's managed workshop directory (takes precedence)
    let ydir = yoru_workshop_dir(app_id);
    if let Ok(rd) = std::fs::read_dir(&ydir) {
        for entry in rd.flatten() {
            if entry.path().is_dir() {
                let id = entry.file_name().to_string_lossy().to_string();
                if id.chars().all(|c| c.is_ascii_digit()) {
                    found.insert(id, entry.path());
                }
            }
        }
    }

    found
}

fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Yoru/1.1 (Linux; SteamWorkshop)")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

/// Fetches Workshop items for `app_id`.
/// Uses `IPublishedFileService/QueryFiles/v1` when `steam_api_key` is provided,
/// and falls back cleanly to Steam Community browse + key-free `GetPublishedFileDetails/v1` otherwise!
pub async fn query_workshop(
    app_id: &str,
    query: &str,
    sort: WorkshopSort,
    page: u32,
    steam_api_key: &str,
    custom_steam_path: &str,
) -> Result<Vec<WorkshopItem>, String> {
    let client = build_client()?;
    let installed = scan_installed_workshop_mods(app_id, custom_steam_path);
    if sort == WorkshopSort::Installed {
        return fetch_installed_workshop_items(&client, app_id, query, &installed).await;
    }
    let mut items = if !steam_api_key.trim().is_empty() {
        query_via_web_api(&client, app_id, query, sort, page, steam_api_key.trim())
            .await
            .or_else(|_| Err("fallback".to_string()))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    if items.is_empty() {
        items = query_via_public_browse(&client, app_id, query, sort, page).await?;
    }

    // Attach local installed status & download/cache small preview thumbnails
    let thumb_dir = workshop_thumb_cache_dir();
    let _ = std::fs::create_dir_all(&thumb_dir);

    for item in &mut items {
        if let Some(p) = installed.get(&item.id) {
            item.installed_path = Some(p.to_string_lossy().to_string());
        }
        if let Some(ref url) = item.preview_url {
            let cached = thumb_dir.join(format!("{}.jpg", item.id));
            if cached.is_file() {
                item.thumb_path = Some(cached.to_string_lossy().to_string());
            } else if let Ok(resp) = client.get(url).send().await {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        if bytes.len() > 256 && std::fs::write(&cached, &bytes).is_ok() {
                            item.thumb_path = Some(cached.to_string_lossy().to_string());
                        }
                    }
                }
            }
        }
    }

    Ok(items)
}

async fn fetch_installed_workshop_items(
    client: &reqwest::Client,
    app_id: &str,
    query: &str,
    installed: &std::collections::HashMap<String, PathBuf>,
) -> Result<Vec<WorkshopItem>, String> {
    if installed.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids: Vec<String> = installed.keys().cloned().collect();
    ids.sort();

    let mut fetched_map: std::collections::HashMap<String, WorkshopItem> =
        std::collections::HashMap::new();
    for chunk in ids.chunks(40) {
        if let Ok(list) = fetch_details_by_ids(client, app_id, chunk).await {
            for item in list {
                fetched_map.insert(item.id.clone(), item);
            }
        }
    }

    let thumb_dir = workshop_thumb_cache_dir();
    let _ = std::fs::create_dir_all(&thumb_dir);
    let q = query.trim().to_ascii_lowercase();
    let mut items = Vec::with_capacity(ids.len());

    for id in ids {
        let path = &installed[&id];
        let mut item = fetched_map.remove(&id).unwrap_or_else(|| WorkshopItem {
            id: id.clone(),
            app_id: app_id.to_string(),
            title: format!("Мод #{id}"),
            description: String::new(),
            preview_url: None,
            thumb_path: None,
            file_size: 0,
            subscriptions: 0,
            time_updated: 0,
            tags: Vec::new(),
            installed_path: None,
        });
        if !q.is_empty()
            && !item.title.to_ascii_lowercase().contains(&q)
            && !item.id.contains(&q)
        {
            continue;
        }
        item.installed_path = Some(path.to_string_lossy().to_string());
        if item.file_size == 0 {
            let mut sz = 0u64;
            for e in walkdir::WalkDir::new(path).max_depth(4).into_iter().flatten() {
                if let Ok(m) = e.metadata() {
                    if m.is_file() {
                        sz = sz.saturating_add(m.len());
                    }
                }
            }
            item.file_size = sz;
        }
        if let Some(ref url) = item.preview_url {
            let cached = thumb_dir.join(format!("{}.jpg", item.id));
            if cached.is_file() {
                item.thumb_path = Some(cached.to_string_lossy().to_string());
            } else if let Ok(resp) = client.get(url).send().await {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        if bytes.len() > 256 && std::fs::write(&cached, &bytes).is_ok() {
                            item.thumb_path = Some(cached.to_string_lossy().to_string());
                        }
                    }
                }
            }
        }
        items.push(item);
    }

    items.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    Ok(items)
}

async fn query_via_web_api(
    client: &reqwest::Client,
    app_id: &str,
    query: &str,
    sort: WorkshopSort,
    page: u32,
    api_key: &str,
) -> Result<Vec<WorkshopItem>, String> {
    let url = "https://api.steampowered.com/IPublishedFileService/QueryFiles/v1/";
    let resp = client
        .get(url)
        .query(&[
            ("key", api_key),
            ("query_type", &sort.api_query_type().to_string()),
            ("page", &page.max(1).to_string()),
            ("numperpage", "12"),
            ("appid", app_id),
            ("search_text", query.trim()),
            ("return_short_description", "true"),
            ("return_tags", "true"),
            ("return_metadata", "true"),
        ])
        .send()
        .await
        .map_err(|e| format!("Workshop API error: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Workshop API HTTP {}", resp.status()));
    }
    let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let arr = val
        .get("response")
        .and_then(|r| r.get("publishedfiledetails"))
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();

    Ok(parse_published_details(app_id, &arr))
}

async fn query_via_public_browse(
    client: &reqwest::Client,
    app_id: &str,
    query: &str,
    sort: WorkshopSort,
    page: u32,
) -> Result<Vec<WorkshopItem>, String> {
    let browse_url = "https://steamcommunity.com/workshop/browse/";
    let resp = client
        .get(browse_url)
        .query(&[
            ("appid", app_id),
            ("searchtext", query.trim()),
            ("browsesort", sort.web_sort()),
            ("section", "readytouseitems"),
            ("p", &page.max(1).to_string()),
        ])
        .send()
        .await
        .map_err(|e| format!("Steam Workshop browse error: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Steam Workshop HTTP {}", resp.status()));
    }
    let html = resp.text().await.map_err(|e| e.to_string())?;

    // Extract unique publishedfileid values from `data-publishedfileid="..."`
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let needle = "data-publishedfileid=\"";
    let mut cursor = html.as_str();
    while let Some(pos) = cursor.find(needle) {
        let rest = &cursor[pos + needle.len()..];
        if let Some(end) = rest.find('"') {
            let id = &rest[..end];
            if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && seen.insert(id.to_string()) {
                ids.push(id.to_string());
                if ids.len() >= 12 {
                    break;
                }
            }
            cursor = &rest[end..];
        } else {
            break;
        }
    }

    if ids.is_empty() {
        return Ok(Vec::new());
    }

    fetch_details_by_ids(client, app_id, &ids).await
}

/// Key-free official Valve endpoint for full metadata of specific Workshop item IDs.
pub async fn fetch_details_by_ids(
    client: &reqwest::Client,
    app_id: &str,
    ids: &[String],
) -> Result<Vec<WorkshopItem>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut form: Vec<(String, String)> = Vec::with_capacity(ids.len() + 1);
    form.push(("itemcount".to_string(), ids.len().to_string()));
    for (i, id) in ids.iter().enumerate() {
        form.push((format!("publishedfileids[{i}]"), id.clone()));
    }
    let resp = client
        .post("https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/")
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("GetPublishedFileDetails error: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GetPublishedFileDetails HTTP {}", resp.status()));
    }
    let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let arr = val
        .get("response")
        .and_then(|r| r.get("publishedfiledetails"))
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();

    Ok(parse_published_details(app_id, &arr))
}

fn parse_published_details(app_id: &str, arr: &[serde_json::Value]) -> Vec<WorkshopItem> {
    let mut out = Vec::new();
    for v in arr {
        let Some(id) = v.get("publishedfileid").and_then(|x| x.as_str()) else {
            continue;
        };
        let title = v
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        let desc = v
            .get("short_description")
            .or_else(|| v.get("description"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .replace('\r', " ")
            .replace('\n', " ");
        let preview_url = v
            .get("preview_url")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let file_size = v
            .get("file_size")
            .and_then(|x| {
                x.as_u64()
                    .or_else(|| x.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0);
        let subscriptions = v
            .get("subscriptions")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let time_updated = v
            .get("time_updated")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let tags = v
            .get("tags")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("tag").and_then(|s| s.as_str()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        out.push(WorkshopItem {
            id: id.to_string(),
            app_id: app_id.to_string(),
            title,
            description: desc,
            preview_url,
            thumb_path: None,
            file_size,
            subscriptions,
            time_updated,
            tags,
            installed_path: None,
        });
    }
    out
}

/// Resolves `steamcmd` binary (system PATH or `~/.local/share/yoru/steamcmd/steamcmd.sh`).
/// Automatically downloads Valve's official `steamcmd_linux.tar.gz` (~3 MB, zero sudo) if missing!
pub async fn ensure_steamcmd() -> Result<PathBuf, String> {
    if let Ok(out) = Command::new("which").arg("steamcmd").output() {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Ok(PathBuf::from(p));
            }
        }
    }

    let dir = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yoru")
        .join("steamcmd");
    let sh = dir.join("steamcmd.sh");
    if sh.is_file() {
        return Ok(sh);
    }

    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Не удалось создать папку steamcmd: {e}"))?;
    let client = build_client()?;
    let bytes = client
        .get("https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz")
        .send()
        .await
        .map_err(|e| format!("Не удалось скачать SteamCMD: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("Ошибка чтения SteamCMD: {e}"))?;

    let tgz = dir.join("steamcmd_linux.tar.gz");
    std::fs::write(&tgz, &bytes).map_err(|e| format!("Ошибка записи архива SteamCMD: {e}"))?;
    let status = Command::new("tar")
        .args(["-xzf", &tgz.to_string_lossy(), "-C", &dir.to_string_lossy()])
        .status()
        .map_err(|e| format!("Ошибка распаковки SteamCMD: {e}"))?;
    let _ = std::fs::remove_file(&tgz);
    if !status.success() || !sh.is_file() {
        return Err("Не удалось распаковать steamcmd_linux.tar.gz".to_string());
    }
    Ok(sh)
}

/// Downloads/updates a Steam Workshop item via `steamcmd` (anonymous login) into
/// `~/.local/share/yoru/workshop/{app_id}/{item_id}` and returns the resulting folder path.
pub async fn download_workshop_item(app_id: &str, item_id: &str) -> Result<PathBuf, String> {
    let steamcmd = ensure_steamcmd().await?;
    let stage_dir = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("yoru")
        .join("workshop_stage");
    std::fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("Не удалось создать папку workshop_stage: {e}"))?;

    let steamcmd_c = steamcmd.clone();
    let stage_c = stage_dir.clone();
    let app_c = app_id.to_string();
    let item_c = item_id.to_string();

    let out = tokio::task::spawn_blocking(move || {
        Command::new(&steamcmd_c)
            .args([
                "+force_install_dir",
                &stage_c.to_string_lossy(),
                "+login",
                "anonymous",
                "+workshop_download_item",
                &app_c,
                &item_c,
                "+quit",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    })
    .await
    .map_err(|e| format!("Join error: {e}"))?
    .map_err(|e| format!("Не удалось запустить steamcmd: {e}"))?;

    let src = stage_dir
        .join("steamapps")
        .join("workshop")
        .join("content")
        .join(app_id)
        .join(item_id);

    if !src.is_dir() {
        let log = String::from_utf8_lossy(&out.stdout);
        let hint = if log.contains("ERROR! Download item") || log.contains("Access Denied") {
            "Эта игра запрещает анонимную загрузку Workshop — подпишись на мод в Steam"
        } else {
            "SteamCMD не смог скачать мод"
        };
        return Err(hint.to_string());
    }

    let dest_parent = yoru_workshop_dir(app_id);
    std::fs::create_dir_all(&dest_parent).map_err(|e| e.to_string())?;
    let dest = dest_parent.join(item_id);
    if dest.exists() {
        let _ = std::fs::remove_dir_all(&dest);
    }
    if std::fs::rename(&src, &dest).is_err() {
        copy_dir_recursive(&src, &dest)?;
        let _ = std::fs::remove_dir_all(&src);
    }
    Ok(dest)
}

pub fn remove_workshop_item(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        std::fs::remove_dir_all(path).map_err(|e| format!("Не удалось удалить мод: {e}"))?;
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in walkdir::WalkDir::new(src).into_iter().flatten() {
        let rel = entry.path().strip_prefix(src).map_err(|e| e.to_string())?;
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        } else {
            if let Some(p) = target.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            std::fs::copy(entry.path(), &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
