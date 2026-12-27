use serde::Serialize;

/// A known Blizzard Battle.net product in Yoru's built-in catalog.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BnetProduct {
    /// Ribbit / TACT product code (e.g. "pro", "wow", "hsb", "fenris").
    pub code: &'static str,
    /// Human-readable game title (matches Steam title when applicable for auto-merge).
    pub title: &'static str,
    /// Optional branch/edition badge (e.g. "Retail", "Classic", "PTR").
    pub branch: &'static str,
    /// Relative executable path inside the install directory (Windows backslash/forward slash).
    pub exe_rel_path: &'static str,
    /// Optional default launch arguments (e.g. `-uid pro`).
    pub launch_args: &'static [&'static str],
    /// Optional Steam AppID for automatic 1-game multi-source merging (`Steam` + `Battle.net`).
    pub steam_app_id: Option<&'static str>,
    /// Approximate install size in GB for UI display before TACT manifest fetch.
    pub approx_size_gb: f32,
    /// Linux compatibility status note ("native_login" | "in_game_login" | "anticheat_blocked").
    pub linux_compat: &'static str,
    /// Short Russian/UI note explaining login or compatibility behavior.
    pub compat_note: &'static str,
}

/// Supported Battle.net regions.
pub const BNET_REGIONS: &[(&str, &str)] = &[
    ("eu", "Europe (EU)"),
    ("us", "Americas (US)"),
    ("kr", "Korea (KR)"),
    ("tw", "Taiwan (TW)"),
];

/// Supported Battle.net game locales.
pub const BNET_LOCALES: &[(&str, &str)] = &[
    ("ruRU", "Русский (ruRU)"),
    ("enUS", "English (enUS)"),
    ("deDE", "Deutsch (deDE)"),
    ("frFR", "Français (frFR)"),
    ("esES", "Español (esES)"),
    ("jaJP", "日本語 (jaJP)"),
    ("koKR", "한국어 (koKR)"),
];

/// Built-in catalog of Battle.net products (Overwatch first!).
pub const BNET_CATALOG: &[BnetProduct] = &[
    BnetProduct {
        code: "pro",
        title: "Overwatch",
        branch: "Retail",
        exe_rel_path: "_retail_/Overwatch.exe",
        launch_args: &[],
        steam_app_id: Some("2357570"),
        approx_size_gb: 52.0,
        linux_compat: "in_game_login",
        compat_note: "Запускается через Proton с встроенным экраном входа Battle.net",
    },
    BnetProduct {
        code: "wow",
        title: "World of Warcraft",
        branch: "Retail",
        exe_rel_path: "_retail_/Wow.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 115.0,
        linux_compat: "in_game_login",
        compat_note: "Прямой запуск через Proton, вход в аккаунт внутри игры",
    },
    BnetProduct {
        code: "wow_classic",
        title: "World of Warcraft Classic",
        branch: "Classic",
        exe_rel_path: "_classic_/WowClassic.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 22.0,
        linux_compat: "in_game_login",
        compat_note: "Прямой запуск через Proton, вход в аккаунт внутри игры",
    },
    BnetProduct {
        code: "hsb",
        title: "Hearthstone",
        branch: "Retail",
        exe_rel_path: "Hearthstone.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 11.0,
        linux_compat: "in_game_login",
        compat_note: "Запуск через Proton / umu-run",
    },
    BnetProduct {
        code: "fenris",
        title: "Diablo IV",
        branch: "Retail",
        exe_rel_path: "Diablo IV.exe",
        launch_args: &[],
        steam_app_id: Some("2344520"),
        approx_size_gb: 95.0,
        linux_compat: "in_game_login",
        compat_note: "Склеивается со Steam-версией при наличии; запуск через Proton",
    },
    BnetProduct {
        code: "osi",
        title: "Diablo II: Resurrected",
        branch: "Retail",
        exe_rel_path: "D2R.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 32.0,
        linux_compat: "in_game_login",
        compat_note: "Запуск через Proton / umu-run",
    },
    BnetProduct {
        code: "s2",
        title: "StarCraft II",
        branch: "Retail",
        exe_rel_path: "Support64/SC2Switcher_x64.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 34.0,
        linux_compat: "in_game_login",
        compat_note: "Прямой запуск через Proton, вход внутри игры",
    },
    BnetProduct {
        code: "hero",
        title: "Heroes of the Storm",
        branch: "Retail",
        exe_rel_path: "Support64/HeroesSwitcher_x64.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 20.0,
        linux_compat: "in_game_login",
        compat_note: "Прямой запуск через Proton, вход внутри игры",
    },
    BnetProduct {
        code: "s1",
        title: "StarCraft: Remastered",
        branch: "Retail",
        exe_rel_path: "x86_64/StarCraft.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 8.5,
        linux_compat: "in_game_login",
        compat_note: "Прямой запуск через Proton",
    },
    BnetProduct {
        code: "w3",
        title: "Warcraft III: Reforged",
        branch: "Retail",
        exe_rel_path: "_retail_/x86_64/Warcraft III.exe",
        launch_args: &[],
        steam_app_id: None,
        approx_size_gb: 30.0,
        linux_compat: "in_game_login",
        compat_note: "Прямой запуск через Proton",
    },
    BnetProduct {
        code: "d3",
        title: "Diablo III",
        branch: "Retail",
        exe_rel_path: "x64/Diablo III64.exe",
        launch_args: &["-launch"],
        steam_app_id: None,
        approx_size_gb: 26.0,
        linux_compat: "in_game_login",
        compat_note: "Прямой запуск с флагом -launch, вход внутри игры",
    },
];

pub fn find_product(code: &str) -> Option<&'static BnetProduct> {
    let lc = code.trim().to_ascii_lowercase();
    BNET_CATALOG.iter().find(|p| p.code == lc)
}

pub fn find_product_by_steam_id(steam_app_id: &str) -> Option<&'static BnetProduct> {
    BNET_CATALOG
        .iter()
        .find(|p| p.steam_app_id == Some(steam_app_id))
}
