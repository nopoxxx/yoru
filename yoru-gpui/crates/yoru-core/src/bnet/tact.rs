use std::collections::{HashMap, HashSet};

/// Parsed Blizzard key-value config file (`BuildConfig` or `CDNConfig`).
#[derive(Debug, Clone, Default)]
pub struct TactConfig {
    pub entries: HashMap<String, Vec<String>>,
}

impl TactConfig {
    pub fn parse(text: &str) -> Self {
        let mut entries = HashMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let vals: Vec<String> = v
                    .split_whitespace()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                entries.insert(k.trim().to_string(), vals);
            }
        }
        Self { entries }
    }

    pub fn first(&self, key: &str) -> Option<&str> {
        self.entries.get(key)?.first().map(String::as_str)
    }

    pub fn second_or_first(&self, key: &str) -> Option<&str> {
        let vals = self.entries.get(key)?;
        vals.get(1).or_else(|| vals.first()).map(String::as_str)
    }

    pub fn list(&self, key: &str) -> &[String] {
        self.entries.get(key).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// Location of a BLTE blob inside a CDN archive.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveLocation {
    pub archive_index: u16,
    pub offset: u32,
    pub size: u32,
}

/// Parses a Blizzard CDN `archive-group` `.index` (or individual archive `.index`) binary.
/// For `archive-group` (`offset_bytes == 6`): 2-byte archive index + 4-byte offset.
/// For single archive (`offset_bytes == 4`): `fixed_archive_index` + 4-byte offset.
pub fn parse_cdn_index(
    data: &[u8],
    fixed_archive_index: Option<u16>,
    out: &mut HashMap<[u8; 16], ArchiveLocation>,
) -> Result<usize, String> {
    if data.len() < 28 {
        return Err("CDN index too small".to_string());
    }
    // Footer is the last 28 bytes of the file (version 1, 20-byte footer after 8-byte toc_hash)
    let footer = &data[data.len() - 28..];
    // Footer layout (from end):
    // [0..8]   toc_hash (8 bytes)
    // [8]      version (1)
    // [9..11]  reserved (0, 0)
    // [11]     page_size_kb (usually 4 -> 4096 bytes)
    // [12]     offset_bytes (4 or 6)
    // [13]     size_bytes (4)
    // [14]     key_size_bytes (16)
    // [15]     footer_hash_bytes (8)
    // [16..20] element_count (u32 LE)
    // [20..28] footer_hash (8 bytes)
    let page_size_kb = footer[11] as usize;
    let offset_bytes = footer[12] as usize;
    let size_bytes = footer[13] as usize;
    let key_size = footer[14] as usize;
    let element_count =
        u32::from_le_bytes([footer[16], footer[17], footer[18], footer[19]]) as usize;

    if page_size_kb == 0 || key_size != 16 || size_bytes != 4 || (offset_bytes != 4 && offset_bytes != 6) {
        return Err(format!(
            "Unexpected CDN index footer: page_kb={page_size_kb} key={key_size} size={size_bytes} off={offset_bytes}"
        ));
    }

    let page_size = page_size_kb * 1024;
    let entry_size = key_size + size_bytes + offset_bytes;
    let entries_per_page = page_size / entry_size;
    if entries_per_page == 0 {
        return Err("Invalid CDN index page geometry".to_string());
    }
    let page_count = (element_count + entries_per_page - 1) / entries_per_page;
    let pages_total_bytes = page_count * page_size;
    if pages_total_bytes > data.len() {
        return Err(format!(
            "CDN index truncated: need {pages_total_bytes} bytes, got {}",
            data.len()
        ));
    }

    let mut added = 0usize;
    for page_idx in 0..page_count {
        let page = &data[page_idx * page_size..(page_idx + 1) * page_size];
        for i in 0..entries_per_page {
            let off = i * entry_size;
            let key_slice = &page[off..off + 16];
            if key_slice.iter().all(|&b| b == 0) {
                break;
            }
            let mut key = [0u8; 16];
            key.copy_from_slice(key_slice);

            let size = u32::from_be_bytes([
                page[off + 16],
                page[off + 17],
                page[off + 18],
                page[off + 19],
            ]);
            let (archive_index, file_offset) = if offset_bytes == 6 {
                let aidx = u16::from_be_bytes([page[off + 20], page[off + 21]]);
                let foff = u32::from_be_bytes([
                    page[off + 22],
                    page[off + 23],
                    page[off + 24],
                    page[off + 25],
                ]);
                (aidx, foff)
            } else {
                let foff = u32::from_be_bytes([
                    page[off + 20],
                    page[off + 21],
                    page[off + 22],
                    page[off + 23],
                ]);
                (fixed_archive_index.unwrap_or(0), foff)
            };

            out.insert(
                key,
                ArchiveLocation {
                    archive_index,
                    offset: file_offset,
                    size,
                },
            );
            added += 1;
        }
    }
    Ok(added)
}

#[derive(Debug, Clone)]
pub struct InstallEntry {
    pub path: String,
    pub ckey: [u8; 16],
    pub size: u32,
}

#[derive(Debug, Clone)]
struct ManifestTag {
    name: String,
    tag_type: u16,
    mask: Vec<u8>,
}

impl ManifestTag {
    fn has_bit(&self, entry_idx: usize) -> bool {
        let byte_idx = entry_idx / 8;
        let bit_idx = 7 - (entry_idx % 8);
        self.mask
            .get(byte_idx)
            .map(|b| (b & (1 << bit_idx)) != 0)
            .unwrap_or(false)
    }
}

/// Evaluates whether an entry index matches Windows x86_64 + chosen locale tags.
/// Handles both classic Blizzard tags (`Windows`, `x86_64`, locale in type 3/4)
/// and Overwatch (`pro`) tags (`TPWin`, `SPWin`, region in type 3, locale in type 4).
fn matches_platform_and_locale(tags: &[ManifestTag], idx: usize, locale: &str) -> bool {
    let loc_lc = locale.to_ascii_lowercase();
    for check_type in [1u16, 2u16, 3u16, 4u16] {
        let type_tags: Vec<&ManifestTag> = tags.iter().filter(|t| t.tag_type == check_type).collect();
        if type_tags.is_empty() {
            continue;
        }
        let matching_entry: Vec<&ManifestTag> =
            type_tags.iter().copied().filter(|t| t.has_bit(idx)).collect();
        if matching_entry.is_empty() || matching_entry.len() == type_tags.len() {
            // Entry is not restricted (or applies to every tag in this group) -> include
            continue;
        }
        let ok = match check_type {
            1 => matching_entry.iter().any(|t| {
                let n = t.name.to_ascii_lowercase();
                n.contains("win")
            }),
            2 => matching_entry.iter().any(|t| {
                let n = t.name.to_ascii_lowercase();
                n.contains("x86") || n.contains("x64") || n.contains("win") || n.contains("64")
            }),
            3 => {
                // Type 3 can be Locale (WoW/classic) OR Region (Overwatch: CN/KR/DevReg).
                let is_locale_group = type_tags.iter().any(|t| {
                    t.name.eq_ignore_ascii_case("enUS") || t.name.eq_ignore_ascii_case("ruRU")
                });
                if is_locale_group {
                    matching_entry.iter().any(|t| {
                        t.name.eq_ignore_ascii_case(&loc_lc) || t.name.eq_ignore_ascii_case("enUS")
                    })
                } else {
                    // Region group (e.g. CN, KR, DevReg): exclude CN/DevReg/KR for EU/US
                    !matching_entry.iter().all(|t| {
                        let n = t.name.to_ascii_lowercase();
                        n == "cn" || n == "devreg" || n == "kr"
                    })
                }
            }
            4 => {
                let is_locale_group = type_tags.iter().any(|t| {
                    t.name.eq_ignore_ascii_case("enUS") || t.name.eq_ignore_ascii_case("ruRU")
                });
                if is_locale_group {
                    matching_entry.iter().any(|t| {
                        t.name.eq_ignore_ascii_case(&loc_lc) || t.name.eq_ignore_ascii_case("enUS")
                    })
                } else {
                    true
                }
            }
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    true
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<String, String> {
    let start = *pos;
    while *pos < data.len() && data[*pos] != 0 {
        *pos += 1;
    }
    if *pos >= data.len() {
        return Err("Unterminated string in manifest".to_string());
    }
    let s = String::from_utf8_lossy(&data[start..*pos]).to_string();
    *pos += 1;
    Ok(s)
}

/// Parses a Blizzard `Install` manifest (`IN`) and filters for Windows x86_64 + `locale`.
pub fn parse_install_manifest(data: &[u8], locale: &str) -> Result<Vec<InstallEntry>, String> {
    if data.len() < 10 || &data[0..2] != b"IN" {
        return Err("Invalid Install manifest magic (expected 'IN')".to_string());
    }
    let _version = data[2];
    let hash_size = data[3] as usize;
    let num_tags = u16::from_be_bytes([data[4], data[5]]) as usize;
    let num_entries = u32::from_be_bytes([data[6], data[7], data[8], data[9]]) as usize;
    if hash_size != 16 {
        return Err(format!("Unsupported Install hash size: {hash_size}"));
    }

    let mask_len = (num_entries + 7) / 8;
    let mut pos = 10usize;
    let mut tags = Vec::with_capacity(num_tags);
    for _ in 0..num_tags {
        let name = read_cstr(data, &mut pos)?;
        if pos + 2 + mask_len > data.len() {
            return Err("Install manifest tag overflow".to_string());
        }
        let tag_type = u16::from_be_bytes([data[pos], data[pos + 1]]);
        pos += 2;
        let mask = data[pos..pos + mask_len].to_vec();
        pos += mask_len;
        tags.push(ManifestTag {
            name,
            tag_type,
            mask,
        });
    }

    let mut entries = Vec::new();
    for idx in 0..num_entries {
        let raw_path = read_cstr(data, &mut pos)?;
        if pos + 20 > data.len() {
            return Err("Install manifest entry overflow".to_string());
        }
        let mut ckey = [0u8; 16];
        ckey.copy_from_slice(&data[pos..pos + 16]);
        pos += 16;
        let size = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        pos += 4;

        if matches_platform_and_locale(&tags, idx, locale) {
            let norm_path = raw_path.replace('\\', "/");
            entries.push(InstallEntry {
                path: norm_path,
                ckey,
                size,
            });
        }
    }
    Ok(entries)
}

#[derive(Debug, Clone)]
pub struct DownloadEntry {
    pub ekey: [u8; 16],
    pub size: u64,
    pub priority: i8,
}

/// Parses a Blizzard `Download` manifest (`DL` v1/v2/v3) and returns CASC entries filtered by
/// platform & locale, sorted by priority ascending.
pub fn parse_download_manifest(data: &[u8], locale: &str) -> Result<Vec<DownloadEntry>, String> {
    if data.len() < 11 || &data[0..2] != b"DL" {
        return Err("Invalid Download manifest magic (expected 'DL')".to_string());
    }
    let version = data[2];
    let ekey_len = data[3] as usize;
    let has_checksum = data[4] != 0;
    let num_entries = u32::from_be_bytes([data[5], data[6], data[7], data[8]]) as usize;
    let num_tags = u16::from_be_bytes([data[9], data[10]]) as usize;
    if ekey_len != 16 {
        return Err(format!("Unsupported Download ekey_len: {ekey_len}"));
    }

    let mut pos = 11usize;
    let mut flag_size = 0usize;
    if version >= 2 {
        if pos >= data.len() {
            return Err("Download manifest v2 truncated".to_string());
        }
        flag_size = data[pos] as usize;
        pos += 1;
    }
    if version >= 3 {
        // v3 adds base_priority (i8) + 3 reserved bytes
        pos += 4;
    }

    // Entry layout: ekey (16) + file_size (5 bytes BE u40) + priority (i8) + [checksum (4)] + [flags (flag_size)]
    let entry_size = ekey_len + 5 + 1 + if has_checksum { 4 } else { 0 } + flag_size;
    let entries_start = pos;
    let entries_end = entries_start + num_entries * entry_size;
    if entries_end > data.len() {
        return Err(format!(
            "Download manifest entries overflow: need {entries_end}, got {}",
            data.len()
        ));
    }

    // Parse tags right after entries
    let mask_len = (num_entries + 7) / 8;
    let mut tpos = entries_end;
    let mut tags = Vec::with_capacity(num_tags);
    for _ in 0..num_tags {
        let name = read_cstr(data, &mut tpos)?;
        if tpos + 2 + mask_len > data.len() {
            break;
        }
        let tag_type = u16::from_be_bytes([data[tpos], data[tpos + 1]]);
        tpos += 2;
        let mask = data[tpos..tpos + mask_len].to_vec();
        tpos += mask_len;
        tags.push(ManifestTag {
            name,
            tag_type,
            mask,
        });
    }

    let mut out = Vec::with_capacity(num_entries);
    for idx in 0..num_entries {
        if !tags.is_empty() && !matches_platform_and_locale(&tags, idx, locale) {
            continue;
        }
        let off = entries_start + idx * entry_size;
        let mut ekey = [0u8; 16];
        ekey.copy_from_slice(&data[off..off + 16]);
        let size = ((data[off + 16] as u64) << 32)
            | ((data[off + 17] as u64) << 24)
            | ((data[off + 18] as u64) << 16)
            | ((data[off + 19] as u64) << 8)
            | (data[off + 20] as u64);
        let priority = data[off + 21] as i8;
        out.push(DownloadEntry {
            ekey,
            size,
            priority,
        });
    }

    out.sort_by_key(|e| e.priority);
    Ok(out)
}

/// Resolves a specific set of Content Keys (`ckeys`) to their primary Encoding Keys (`ekeys`)
/// by scanning only the relevant pages of the Blizzard `Encoding` (`EN`) file.
pub fn resolve_ckeys_in_encoding(
    data: &[u8],
    wanted: &HashSet<[u8; 16]>,
) -> Result<HashMap<[u8; 16], [u8; 16]>, String> {
    if wanted.is_empty() {
        return Ok(HashMap::new());
    }
    if data.len() < 22 || &data[0..2] != b"EN" {
        return Err("Invalid Encoding file magic (expected 'EN')".to_string());
    }
    let _version = data[2];
    let ckey_size = data[3] as usize;
    let ekey_size = data[4] as usize;
    let ckey_page_kb = u16::from_be_bytes([data[5], data[6]]) as usize;
    let _ekey_page_kb = u16::from_be_bytes([data[7], data[8]]) as usize;
    let ckey_page_count = u32::from_be_bytes([data[9], data[10], data[11], data[12]]) as usize;
    let _ekey_page_count = u32::from_be_bytes([data[13], data[14], data[15], data[16]]) as usize;
    let espec_block_size = u32::from_be_bytes([data[18], data[19], data[20], data[21]]) as usize;

    if ckey_size != 16 || ekey_size != 16 || ckey_page_kb == 0 {
        return Err("Unsupported Encoding table parameters".to_string());
    }

    let page_size = ckey_page_kb * 1024;
    let index_start = 22 + espec_block_size;
    // Each CKey index entry: first_ckey (16) + page_md5 (16) = 32 bytes
    let pages_start = index_start + ckey_page_count * 32;
    if pages_start + ckey_page_count * page_size > data.len() {
        return Err("Encoding file truncated".to_string());
    }

    let mut resolved = HashMap::with_capacity(wanted.len());
    for page_idx in 0..ckey_page_count {
        if resolved.len() == wanted.len() {
            break;
        }
        let page = &data[pages_start + page_idx * page_size..pages_start + (page_idx + 1) * page_size];
        let mut p = 0usize;
        while p + 6 + ckey_size <= page.len() {
            let key_count = page[p] as usize;
            if key_count == 0 {
                break;
            }
            // Skip 5-byte file size (BE)
            p += 6;
            let mut ckey = [0u8; 16];
            ckey.copy_from_slice(&page[p..p + 16]);
            p += 16;

            let keys_bytes = key_count * ekey_size;
            if p + keys_bytes > page.len() {
                break;
            }
            if wanted.contains(&ckey) {
                let mut ekey = [0u8; 16];
                ekey.copy_from_slice(&page[p..p + 16]);
                resolved.insert(ckey, ekey);
            }
            p += keys_bytes;
        }
    }

    Ok(resolved)
}
