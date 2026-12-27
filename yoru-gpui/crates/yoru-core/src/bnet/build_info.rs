use crate::bnet::catalog::{find_product, BnetProduct};
use crate::bnet::ribbit::BpsvTable;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Parsed entry from a local Battle.net `.build.info` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBuildInfo {
    pub install_dir: String,
    pub product: String,
    pub branch: String,
    pub active: bool,
    pub build_key: String,
    pub cdn_key: String,
    pub install_key: String,
    pub cdn_path: String,
    pub version: String,
    pub tags: String,
    pub exe_path: Option<String>,
    pub title: String,
    pub steam_app_id: Option<String>,
}

/// Parses a `.build.info` file inside `install_dir` and returns all active (or all) product rows.
pub fn parse_build_info_dir(install_dir: &Path) -> Result<Vec<LocalBuildInfo>, String> {
    let file_path = install_dir.join(".build.info");
    if !file_path.is_file() {
        return Err(format!("No .build.info found in {}", install_dir.display()));
    }
    let content = std::fs::read_to_string(&file_path)
        .map_err(|e| format!("Failed to read {}: {e}", file_path.display()))?;
    let table = BpsvTable::parse(&content);
    let mut results = Vec::new();

    for row in table.rows {
        let active = row.get("Active").map(|v| v == "1").unwrap_or(true);
        let product = row
            .get("Product")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        if product.is_empty() {
            continue;
        }
        let branch = row.get("Branch").cloned().unwrap_or_else(|| "eu".to_string());
        let build_key = row.get("Build Key").cloned().unwrap_or_default();
        let cdn_key = row.get("CDN Key").cloned().unwrap_or_default();
        let install_key = row.get("Install Key").cloned().unwrap_or_default();
        let cdn_path = row.get("CDN Path").cloned().unwrap_or_default();
        let version = row.get("Version").cloned().unwrap_or_default();
        let tags = row.get("Tags").cloned().unwrap_or_default();

        let catalog_item: Option<&'static BnetProduct> = find_product(&product);
        let exe_path = catalog_item
            .map(|p| install_dir.join(p.exe_rel_path))
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().to_string());

        let title = catalog_item
            .map(|p| p.title.to_string())
            .unwrap_or_else(|| {
                install_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&product)
                    .to_string()
            });

        results.push(LocalBuildInfo {
            install_dir: install_dir.to_string_lossy().to_string(),
            product,
            branch,
            active,
            build_key,
            cdn_key,
            install_key,
            cdn_path,
            version,
            tags,
            exe_path,
            title,
            steam_app_id: catalog_item.and_then(|p| p.steam_app_id.map(str::to_string)),
        });
    }

    // Prefer active rows if both active & inactive exist
    if results.iter().any(|r| r.active) {
        results.retain(|r| r.active);
    }
    Ok(results)
}

/// Scans common Linux / Wine / Lutris / Heroic / custom directories for existing Battle.net games
/// by looking for `.build.info` files (max depth 5 so it stays fast).
pub fn scan_installed_bnet_games(extra_roots: &[PathBuf]) -> Vec<LocalBuildInfo> {
    let mut roots: Vec<PathBuf> = extra_roots.to_vec();
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Games"));
        roots.push(home.join("Games/battlenet"));
        roots.push(home.join("Games/battle.net"));
        roots.push(home.join(".local/share/yoru/bnet"));
        roots.push(home.join(".local/share/lutris"));
        roots.push(home.join(".wine/drive_c/Program Files (x86)"));
    }

    let mut seen_dirs = std::collections::HashSet::<PathBuf>::new();
    let mut found = Vec::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&root)
            .max_depth(5)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_file() && entry.file_name() == ".build.info" {
                if let Some(parent) = entry.path().parent() {
                    let canon = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
                    if seen_dirs.insert(canon) {
                        if let Ok(mut items) = parse_build_info_dir(parent) {
                            found.append(&mut items);
                        }
                    }
                }
            }
        }
    }

    found
}
