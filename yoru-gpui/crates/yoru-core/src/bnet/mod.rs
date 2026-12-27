pub mod autologin;
pub mod blte;
pub mod build_info;
pub mod casc;
pub mod catalog;
pub mod downloader;
pub mod ribbit;
pub mod tact;

pub use autologin::{
    clear_credentials, has_saved_password, load_credentials, perform_guarded_bnet_login,
    save_credentials, BnetAutoLoginGuard,
};

pub use build_info::{parse_build_info_dir, scan_installed_bnet_games, LocalBuildInfo};
pub use catalog::{find_product, find_product_by_steam_id, BnetProduct, BNET_CATALOG, BNET_LOCALES, BNET_REGIONS};
pub use downloader::{BnetDownloadJob, BnetDownloadManager};
pub use ribbit::{
    fetch_bgdl, fetch_cdns, fetch_product_status, fetch_version, BnetLiveProductStatus, BpsvTable,
    RibbitCdnInfo, RibbitVersionInfo,
};

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Result of comparing a locally installed Battle.net game (`.build.info`) against live Ribbit
/// (both live `/versions` and upcoming pre-download `/bgdl`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BnetUpdateCheck {
    pub product: String,
    pub region: String,
    pub local_version: Option<String>,
    pub local_build_key: Option<String>,
    pub remote_version: String,
    pub remote_build_key: String,
    pub remote_build_id: u64,
    pub update_available: bool,
    pub predownload_version: Option<String>,
    pub predownload_available: bool,
}

/// Checks whether a local Battle.net installation has a live update or an upcoming pre-download (`bgdl`).
pub async fn check_game_update(
    install_dir: &Path,
    product: &str,
    region: &str,
) -> Result<BnetUpdateCheck, String> {
    let live = fetch_version(region, product).await?;
    let bgdl = fetch_bgdl(region, product).await.ok().flatten();
    let local = parse_build_info_dir(install_dir)
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .find(|r| r.product.eq_ignore_ascii_case(product))
        });

    let (local_version, local_build_key) = match local {
        Some(l) => (Some(l.version), Some(l.build_key)),
        None => (None, None),
    };

    let update_available = match &local_build_key {
        Some(k) if !k.is_empty() && !live.build_config.is_empty() => {
            !k.eq_ignore_ascii_case(&live.build_config)
        }
        _ => true,
    };

    let (predownload_version, predownload_available) = match bgdl {
        Some(b)
            if !b.build_config.is_empty()
                && !b.build_config.eq_ignore_ascii_case(&live.build_config)
                && local_build_key
                    .as_deref()
                    .map(|k| !k.eq_ignore_ascii_case(&b.build_config))
                    .unwrap_or(true) =>
        {
            (Some(b.versions_name), true)
        }
        _ => (None, false),
    };

    Ok(BnetUpdateCheck {
        product: product.to_ascii_lowercase(),
        region: region.to_ascii_lowercase(),
        local_version,
        local_build_key,
        remote_version: live.versions_name,
        remote_build_key: live.build_config,
        remote_build_id: live.build_id,
        update_available,
        predownload_version,
        predownload_available,
    })
}
