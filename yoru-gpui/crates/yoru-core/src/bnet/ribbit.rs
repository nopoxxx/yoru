use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

/// Parsed Blizzard BPSV (pipe-separated values) table used by both Ribbit/TACT and `.build.info`.
#[derive(Debug, Clone, Default)]
pub struct BpsvTable {
    pub columns: Vec<String>,
    pub rows: Vec<HashMap<String, String>>,
    pub seqn: Option<u64>,
}

impl BpsvTable {
    pub fn parse(input: &str) -> Self {
        let mut table = Self::default();
        for raw_line in input.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("##") {
                if let Some((_, val)) = rest.split_once('=') {
                    if let Ok(n) = val.trim().parse::<u64>() {
                        table.seqn = Some(n);
                    }
                }
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            if table.columns.is_empty() {
                table.columns = line
                    .split('|')
                    .map(|col| col.split('!').next().unwrap_or(col).trim().to_string())
                    .collect();
            } else {
                let mut row = HashMap::new();
                for (i, val) in line.split('|').enumerate() {
                    if let Some(col) = table.columns.get(i) {
                        row.insert(col.clone(), val.trim().to_string());
                    }
                }
                if !row.is_empty() {
                    table.rows.push(row);
                }
            }
        }
        table
    }
}

/// Live version entry fetched from Blizzard Ribbit/TACT `/versions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RibbitVersionInfo {
    pub product: String,
    pub region: String,
    pub build_config: String,
    pub cdn_config: String,
    pub key_ring: String,
    pub build_id: u64,
    pub versions_name: String,
    pub product_config: String,
}

/// Live CDN routing entry fetched from Blizzard Ribbit/TACT `/cdns`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RibbitCdnInfo {
    pub region: String,
    pub path: String,
    pub hosts: Vec<String>,
    pub servers: Vec<String>,
    pub config_path: String,
}

/// Combined live status for a Battle.net product in a region.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BnetLiveProductStatus {
    pub product: String,
    pub region: String,
    pub version: RibbitVersionInfo,
    pub cdn: Option<RibbitCdnInfo>,
}

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("Yoru/1.1 (Linux; Ribbit/TACT)")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

async fn fetch_bpsv_endpoint(region: &str, product: &str, endpoint: &str) -> Result<BpsvTable, String> {
    let client = build_http_client()?;
    let reg = region.trim().to_ascii_lowercase();
    let prod = product.trim().to_ascii_lowercase();

    // Try Blizzard HTTPS v2 TACT endpoint first, then fallback to classic port-1119 HTTP patch server.
    let urls = [
        format!("https://{reg}.version.battle.net/v2/products/{prod}/{endpoint}"),
        format!("http://{reg}.patch.battle.net:1119/{prod}/{endpoint}"),
    ];

    let mut last_err = String::new();
    for url in &urls {
        match client.get(url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.text().await {
                Ok(text) if !text.trim().is_empty() => {
                    let table = BpsvTable::parse(&text);
                    if !table.rows.is_empty() {
                        return Ok(table);
                    }
                    last_err = format!("Empty BPSV response from {url}");
                }
                Ok(_) => last_err = format!("Blank response from {url}"),
                Err(e) => last_err = format!("Read error from {url}: {e}"),
            },
            Ok(resp) => {
                last_err = format!("HTTP {} from {url}", resp.status());
            }
            Err(e) => {
                last_err = format!("Request failed for {url}: {e}");
            }
        }
    }
    Err(last_err)
}

/// Fetches the latest live build version for a Battle.net product & region.
pub async fn fetch_version(region: &str, product: &str) -> Result<RibbitVersionInfo, String> {
    fetch_version_endpoint(region, product, "versions").await
}

/// Fetches the pre-download (`bgdl`) build version for a Battle.net product & region, if available.
pub async fn fetch_bgdl(region: &str, product: &str) -> Result<Option<RibbitVersionInfo>, String> {
    match fetch_version_endpoint(region, product, "bgdl").await {
        Ok(v) if !v.build_config.is_empty() => Ok(Some(v)),
        Ok(_) => Ok(None),
        Err(_) => Ok(None),
    }
}

async fn fetch_version_endpoint(
    region: &str,
    product: &str,
    endpoint: &str,
) -> Result<RibbitVersionInfo, String> {
    let table = fetch_bpsv_endpoint(region, product, endpoint).await?;
    let reg = region.trim().to_ascii_lowercase();

    let row = table
        .rows
        .iter()
        .find(|r| r.get("Region").map(|v| v.eq_ignore_ascii_case(&reg)).unwrap_or(false))
        .or_else(|| table.rows.first())
        .ok_or_else(|| format!("No {endpoint} row for {product} ({region})"))?;

    Ok(RibbitVersionInfo {
        product: product.to_ascii_lowercase(),
        region: row.get("Region").cloned().unwrap_or(reg),
        build_config: row.get("BuildConfig").cloned().unwrap_or_default(),
        cdn_config: row.get("CDNConfig").cloned().unwrap_or_default(),
        key_ring: row.get("KeyRing").cloned().unwrap_or_default(),
        build_id: row
            .get("BuildId")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0),
        versions_name: row.get("VersionsName").cloned().unwrap_or_default(),
        product_config: row.get("ProductConfig").cloned().unwrap_or_default(),
    })
}

/// Fetches live CDN mirrors for a Battle.net product & region.
pub async fn fetch_cdns(region: &str, product: &str) -> Result<RibbitCdnInfo, String> {
    let table = fetch_bpsv_endpoint(region, product, "cdns").await?;
    let reg = region.trim().to_ascii_lowercase();

    let row = table
        .rows
        .iter()
        .find(|r| r.get("Name").map(|v| v.eq_ignore_ascii_case(&reg)).unwrap_or(false))
        .or_else(|| table.rows.first())
        .ok_or_else(|| format!("No CDN row for {product} ({region})"))?;

    let hosts = row
        .get("Hosts")
        .map(|s| s.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    let servers = row
        .get("Servers")
        .map(|s| s.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();

    Ok(RibbitCdnInfo {
        region: row.get("Name").cloned().unwrap_or(reg),
        path: row.get("Path").cloned().unwrap_or_default(),
        hosts,
        servers,
        config_path: row.get("ConfigPath").cloned().unwrap_or_default(),
    })
}

/// Fetches both live version and CDN routing info for a Battle.net product.
pub async fn fetch_product_status(region: &str, product: &str) -> Result<BnetLiveProductStatus, String> {
    let version = fetch_version(region, product).await?;
    let cdn = fetch_cdns(region, product).await.ok();
    Ok(BnetLiveProductStatus {
        product: product.to_ascii_lowercase(),
        region: region.to_ascii_lowercase(),
        version,
        cdn,
    })
}
