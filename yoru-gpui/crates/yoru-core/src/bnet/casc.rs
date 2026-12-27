use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Max size of a single `data.XXX` archive file (~1 GiB, matching Blizzard CASC).
const MAX_DATA_FILE_SIZE: u64 = 1024 * 1024 * 1024 - 64 * 1024;
/// `ArchiveTotalSizeMaximum` stored in CASC v7 `.idx` header (`1023 * 1 GiB`).
const ARCHIVE_TOTAL_SIZE_MAX: u64 = 1023u64 * (1u64 << 30);
/// Standard 30-byte local CASC blob header preceding each BLTE entry inside `data.XXX`.
const LOCAL_HEADER_SIZE: usize = 30;
/// Blizzard CASC `.idx` trailing room constants (required so games don't treat storage as damaged).
const INDEX_ROOM: usize = 0x7800;
const INDEX_PAGE: usize = 0x1000;
const INDEX_STEP: usize = 0x10000;
/// Seed for CASC local object header ChecksumA.
const HEADER_SEED: u32 = 0x3D6B_E971;
/// Masks for CASC local object header ChecksumB (`position_checksum`).
const POSITION_MASKS: [u32; 16] = [
    0x0493_96B8, 0x72A8_2A9B, 0xEE62_6CCA, 0x9917_754F, 0x15DE_40B1, 0xF5A8_A9B6, 0x421E_AC7E,
    0xA9D5_5C9A, 0x317F_D40C, 0x04FA_F80D, 0x3D6B_E971, 0x5293_3CFD, 0x27F6_4B7D, 0xC6F5_C11B,
    0xD575_7E3A, 0x6C38_8745,
];

#[derive(Debug, Clone, Copy)]
pub struct CascIndexEntry {
    pub key9: [u8; 9],
    pub data_file_index: u16,
    pub offset: u32,
    pub size: u32,
}

/// Manages a local Blizzard CASC storage (`Data/data/` or `data/casc/data/`),
/// supporting incremental resume, delta patching, and standard v7 `.idx` bucket files.
pub struct CascStorage {
    pub root_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    /// 16 index buckets keyed by 9-byte ekey prefix.
    buckets: [HashMap<[u8; 9], CascIndexEntry>; 16],
    current_archive_idx: u16,
    current_archive_offset: u64,
    current_file: Option<File>,
}

impl CascStorage {
    /// Opens or creates a CASC storage. Overwatch (`pro`) uses `data/casc`; most others use `Data`.
    pub fn open(install_dir: &Path, product: &str) -> Result<Self, String> {
        let casc_root = if product.eq_ignore_ascii_case("pro") {
            install_dir.join("data").join("casc")
        } else {
            install_dir.join("Data")
        };
        let data_dir = casc_root.join("data");
        let config_dir = casc_root.join("config");
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| format!("Failed to create CASC data dir: {e}"))?;
        std::fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create CASC config dir: {e}"))?;

        let mut storage = Self {
            root_dir: casc_root,
            data_dir,
            config_dir,
            buckets: Default::default(),
            current_archive_idx: 0,
            current_archive_offset: 0,
            current_file: None,
        };
        storage.load_existing_indices();
        storage.find_tail_archive()?;
        Ok(storage)
    }

    pub fn save_config(&self, hash: &str, bytes: &[u8]) -> Result<(), String> {
        if hash.len() < 4 {
            return Ok(());
        }
        let dir = self.config_dir.join(&hash[0..2]).join(&hash[2..4]);
        std::fs::create_dir_all(&dir).map_err(|e| format!("CASC config mkdir error: {e}"))?;
        let path = dir.join(hash);
        if !path.is_file() {
            std::fs::write(&path, bytes).map_err(|e| format!("CASC config write error: {e}"))?;
        }
        Ok(())
    }

    pub fn contains_ekey(&self, ekey: &[u8; 16]) -> bool {
        let bucket = Self::bucket_index(ekey);
        let mut key9 = [0u8; 9];
        key9.copy_from_slice(&ekey[0..9]);
        self.buckets[bucket].contains_key(&key9)
    }

    pub fn stored_count(&self) -> usize {
        self.buckets.iter().map(|b| b.len()).sum()
    }

    /// Appends a raw BLTE blob to `data.XXX` and records it in the corresponding `.idx` bucket.
    pub fn write_blte_blob(&mut self, ekey: &[u8; 16], blte_bytes: &[u8]) -> Result<(), String> {
        if self.contains_ekey(ekey) {
            return Ok(());
        }
        let total_entry_size = LOCAL_HEADER_SIZE + blte_bytes.len();
        if self.current_archive_offset + total_entry_size as u64 > MAX_DATA_FILE_SIZE {
            self.current_file = None;
            self.current_archive_idx = self.current_archive_idx.saturating_add(1);
            self.current_archive_offset = 0;
        }

        if self.current_file.is_none() {
            let path = self
                .data_dir
                .join(format!("data.{:03}", self.current_archive_idx));
            let mut f = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(&path)
                .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
            let end = f.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
            self.current_archive_offset = end;
            self.current_file = Some(f);
        }

        let offset = self.current_archive_offset as u32;
        let header = build_local_header(
            ekey,
            self.current_archive_idx,
            offset,
            total_entry_size as u32,
        );
        if let Some(ref mut f) = self.current_file {
            f.write_all(&header)
                .map_err(|e| format!("CASC header write error: {e}"))?;
            f.write_all(blte_bytes)
                .map_err(|e| format!("CASC blob write error: {e}"))?;
        }
        self.current_archive_offset += total_entry_size as u64;

        let bucket = Self::bucket_index(ekey);
        let mut key9 = [0u8; 9];
        key9.copy_from_slice(&ekey[0..9]);
        self.buckets[bucket].insert(
            key9,
            CascIndexEntry {
                key9,
                data_file_index: self.current_archive_idx,
                offset,
                size: total_entry_size as u32,
            },
        );
        Ok(())
    }

    /// Flushes all 16 CASC v7 `.idx` bucket files to disk.
    pub fn flush_indices(&mut self) -> Result<(), String> {
        if let Some(ref mut f) = self.current_file {
            let _ = f.flush();
        }
        for (bucket_idx, map) in self.buckets.iter().enumerate() {
            let mut entries: Vec<&CascIndexEntry> = map.values().collect();
            entries.sort_by(|a, b| a.key9.cmp(&b.key9));

            let mut body = Vec::with_capacity(entries.len() * 18);
            for e in &entries {
                // 9-byte key
                body.extend_from_slice(&e.key9);
                // 5-byte BE offset: high 10 bits = archive index, low 30 bits = offset in archive
                let packed: u64 = ((e.data_file_index as u64) << 30) | (e.offset as u64 & 0x3FFF_FFFF);
                body.push(((packed >> 32) & 0xFF) as u8);
                body.push(((packed >> 24) & 0xFF) as u8);
                body.push(((packed >> 16) & 0xFF) as u8);
                body.push(((packed >> 8) & 0xFF) as u8);
                body.push((packed & 0xFF) as u8);
                // 4-byte LE size
                body.extend_from_slice(&e.size.to_le_bytes());
            }

            // Standard CASC v7 header (16 bytes after 8-byte header_size + header_hash)
            let mut hdr = [0u8; 16];
            hdr[0..2].copy_from_slice(&7u16.to_le_bytes()); // version = 7
            hdr[2] = bucket_idx as u8; // bucket index
            hdr[3] = 0; // extra_bytes
            hdr[4] = 4; // encoded_size_length
            hdr[5] = 5; // storage_offset_length
            hdr[6] = 9; // ekey_length
            hdr[7] = 30; // file_offset_bits
            hdr[8..16].copy_from_slice(&ARCHIVE_TOTAL_SIZE_MAX.to_le_bytes());

            let (header_hash, _) = jenkins_hashlittle2(&hdr, 0, 0);
            let (mut entries_pc, mut entries_pb) = (0u32, 0u32);
            for chunk in body.chunks_exact(18) {
                let (nc, nb) = jenkins_hashlittle2(chunk, entries_pc, entries_pb);
                entries_pc = nc;
                entries_pb = nb;
            }
            let entries_hash = entries_pc;

            let end = 40 + body.len();
            let padded_size = (end.next_multiple_of(INDEX_PAGE) + INDEX_ROOM)
                .next_multiple_of(INDEX_STEP);
            let mut out = vec![0u8; padded_size];
            out[0..4].copy_from_slice(&16u32.to_le_bytes());
            out[4..8].copy_from_slice(&header_hash.to_le_bytes());
            out[8..24].copy_from_slice(&hdr);
            out[32..36].copy_from_slice(&(body.len() as u32).to_le_bytes());
            out[36..40].copy_from_slice(&entries_hash.to_le_bytes());
            out[40..end].copy_from_slice(&body);

            let idx_path = self.data_dir.join(format!("{bucket_idx:02x}00000001.idx"));
            std::fs::write(&idx_path, &out)
                .map_err(|e| format!("Failed to write {}: {e}", idx_path.display()))?;
        }
        let _ = std::fs::remove_file(self.data_dir.join("shmem"));
        Ok(())
    }

    fn load_existing_indices(&mut self) {
        for bucket_idx in 0..16usize {
            // Find highest version idx file for this bucket
            let prefix = format!("{bucket_idx:02x}");
            let Ok(rd) = std::fs::read_dir(&self.data_dir) else {
                continue;
            };
            let mut best: Option<PathBuf> = None;
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(&prefix) && name.ends_with(".idx") {
                    if best
                        .as_ref()
                        .map(|b| name > b.file_name().unwrap_or_default().to_string_lossy().to_string())
                        .unwrap_or(true)
                    {
                        best = Some(entry.path());
                    }
                }
            }
            let Some(path) = best else {
                continue;
            };
            let mut buf = Vec::new();
            if File::open(&path).and_then(|mut f| f.read_to_end(&mut buf)).is_err() {
                continue;
            }
            if buf.len() < 40 {
                continue;
            }
            let entries_size = u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]) as usize;
            let entries_start = 40usize;
            let entries_end = (entries_start + entries_size).min(buf.len());
            let mut pos = entries_start;
            while pos + 18 <= entries_end {
                let mut key9 = [0u8; 9];
                key9.copy_from_slice(&buf[pos..pos + 9]);
                let packed = ((buf[pos + 9] as u64) << 32)
                    | ((buf[pos + 10] as u64) << 24)
                    | ((buf[pos + 11] as u64) << 16)
                    | ((buf[pos + 12] as u64) << 8)
                    | (buf[pos + 13] as u64);
                let archive_idx = (packed >> 30) as u16;
                let offset = (packed & 0x3FFF_FFFF) as u32;
                let size = u32::from_le_bytes([
                    buf[pos + 14],
                    buf[pos + 15],
                    buf[pos + 16],
                    buf[pos + 17],
                ]);
                self.buckets[bucket_idx].insert(
                    key9,
                    CascIndexEntry {
                        key9,
                        data_file_index: archive_idx,
                        offset,
                        size,
                    },
                );
                pos += 18;
            }
        }
    }

    fn find_tail_archive(&mut self) -> Result<(), String> {
        let mut max_idx = 0u16;
        let mut found_any = false;
        if let Ok(rd) = std::fs::read_dir(&self.data_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(num) = name.strip_prefix("data.") {
                    if let Ok(idx) = num.parse::<u16>() {
                        if !found_any || idx > max_idx {
                            max_idx = idx;
                            found_any = true;
                        }
                    }
                }
            }
        }
        self.current_archive_idx = max_idx;
        if found_any {
            let path = self.data_dir.join(format!("data.{max_idx:03}"));
            if let Ok(meta) = std::fs::metadata(&path) {
                self.current_archive_offset = meta.len();
            }
        }
        Ok(())
    }

    fn bucket_index(ekey: &[u8; 16]) -> usize {
        let x = ekey[0] ^ ekey[1] ^ ekey[2] ^ ekey[3] ^ ekey[4] ^ ekey[5] ^ ekey[6] ^ ekey[7] ^ ekey[8];
        ((x & 0x0F) ^ (x >> 4)) as usize
    }
}

fn build_local_header(
    ekey: &[u8; 16],
    archive: u16,
    offset: u32,
    total_size: u32,
) -> [u8; LOCAL_HEADER_SIZE] {
    let mut hdr = [0u8; LOCAL_HEADER_SIZE];
    // Reversed 16-byte ekey
    for i in 0..16 {
        hdr[i] = ekey[15 - i];
    }
    hdr[16..20].copy_from_slice(&total_size.to_le_bytes());
    // Flags (2 bytes = 0) + ChecksumA (seed 0x3D6BE971) + ChecksumB (position_checksum)
    let csum_a = jenkins_hashlittle(&hdr[0..22], HEADER_SEED);
    hdr[22..26].copy_from_slice(&csum_a.to_le_bytes());

    let position = (u32::from(archive) << 30) | offset;
    let end = position.wrapping_add(LOCAL_HEADER_SIZE as u32);
    let mask = (POSITION_MASKS[(end & 0xF) as usize] ^ end).to_le_bytes();
    let start = (position & 3) as usize;
    let mut folded = [0u8; 4];
    for (idx, &byte) in hdr[0..26].iter().enumerate() {
        folded[(start + idx) & 3] ^= byte;
    }
    for i in 0..4 {
        let slot = (start + 26 + i) & 3;
        hdr[26 + i] = folded[slot] ^ mask[slot];
    }
    hdr
}

/// Standard Bob Jenkins `hashlittle2` used by Blizzard CASC `.idx` headers & entry hashes.
fn jenkins_hashlittle2(data: &[u8], pc: u32, pb: u32) -> (u32, u32) {
    let mut a: u32 = 0xdeadbeefu32
        .wrapping_add(data.len() as u32)
        .wrapping_add(pc);
    let mut b = a;
    let mut c = a.wrapping_add(pb);

    let mut i = 0;
    while data.len().saturating_sub(i) > 12 {
        a = a.wrapping_add(u32::from_le_bytes([
            data[i],
            data[i + 1],
            data[i + 2],
            data[i + 3],
        ]));
        b = b.wrapping_add(u32::from_le_bytes([
            data[i + 4],
            data[i + 5],
            data[i + 6],
            data[i + 7],
        ]));
        c = c.wrapping_add(u32::from_le_bytes([
            data[i + 8],
            data[i + 9],
            data[i + 10],
            data[i + 11],
        ]));

        a = a.wrapping_sub(c);
        a ^= c.rotate_left(4);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a);
        b ^= a.rotate_left(6);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b);
        c ^= b.rotate_left(8);
        b = b.wrapping_add(a);
        a = a.wrapping_sub(c);
        a ^= c.rotate_left(16);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a);
        b ^= a.rotate_left(19);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b);
        c ^= b.rotate_left(4);
        b = b.wrapping_add(a);

        i += 12;
    }

    let rem = &data[i..];
    if !rem.is_empty() {
        let mut tail = [0u8; 12];
        tail[..rem.len()].copy_from_slice(rem);
        a = a.wrapping_add(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
        b = b.wrapping_add(u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]));
        c = c.wrapping_add(u32::from_le_bytes([tail[8], tail[9], tail[10], tail[11]]));

        c ^= b;
        c = c.wrapping_sub(b.rotate_left(14));
        a ^= c;
        a = a.wrapping_sub(c.rotate_left(11));
        b ^= a;
        b = b.wrapping_sub(a.rotate_left(25));
        c ^= b;
        c = c.wrapping_sub(b.rotate_left(16));
        a ^= c;
        a = a.wrapping_sub(c.rotate_left(4));
        b ^= a;
        b = b.wrapping_sub(a.rotate_left(14));
        c ^= b;
        c = c.wrapping_sub(b.rotate_left(24));
    }

    (c, b)
}

fn jenkins_hashlittle(data: &[u8], initval: u32) -> u32 {
    jenkins_hashlittle2(data, initval, 0).0
}

/// Writes a standard Blizzard `.build.info` BPSV file at `{install_dir}/.build.info`.
#[allow(clippy::too_many_arguments)]
pub fn write_build_info(
    install_dir: &Path,
    region: &str,
    product: &str,
    build_key: &str,
    cdn_key: &str,
    install_key: &str,
    cdn_path: &str,
    cdn_hosts: &[String],
    cdn_servers: &[String],
    locale: &str,
    version: &str,
    key_ring: &str,
) -> Result<(), String> {
    let header = "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0";
    let hosts_str = cdn_hosts.join(" ");
    let servers_str = cdn_servers.join(" ");
    let tags = if product.eq_ignore_ascii_case("pro") {
        format!("TPWin SPWin {locale} speech?:{locale} text?")
    } else {
        format!("Windows x86_64 {locale}? {locale} speech?:{locale} text?")
    };
    let row = format!(
        "{region}|1|{build_key}|{cdn_key}|{install_key}||{cdn_path}|{hosts_str}|{servers_str}|{tags}|||{version}|{key_ring}|{product}"
    );
    let content = format!("{header}\n{row}\n");
    std::fs::write(install_dir.join(".build.info"), content)
        .map_err(|e| format!("Failed to write .build.info: {e}"))
}
