use crate::bnet::blte::decode_blte;
use crate::bnet::casc::{write_build_info, CascStorage};
use crate::bnet::catalog::find_product;
use crate::bnet::ribbit::{fetch_cdns, fetch_version};
use crate::bnet::tact::{
    parse_cdn_index, parse_download_manifest, parse_install_manifest, resolve_ckeys_in_encoding,
    ArchiveLocation, TactConfig,
};
use crate::db::Database;
use crate::events::{EventBus, YoruEvent};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BnetDownloadJob {
    pub product: String,
    pub title: String,
    pub region: String,
    pub locale: String,
    pub install_dir: String,
    pub version: String,
    /// "preparing" | "downloading" | "paused" | "completed" | "error" | "cancelled"
    pub status: String,
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub completed_files: usize,
    pub total_files: usize,
    pub speed_bps: u64,
    pub error: Option<String>,
}

struct JobControl {
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default, Clone)]
pub struct BnetDownloadManager {
    jobs: Arc<Mutex<HashMap<String, BnetDownloadJob>>>,
    controls: Arc<Mutex<HashMap<String, JobControl>>>,
}

impl BnetDownloadManager {
    pub fn list_jobs(&self) -> Vec<BnetDownloadJob> {
        self.jobs
            .lock()
            .map(|m| {
                let mut v: Vec<BnetDownloadJob> = m.values().cloned().collect();
                v.sort_by(|a, b| a.title.cmp(&b.title));
                v
            })
            .unwrap_or_default()
    }

    pub fn pause(&self, product: &str) {
        if let Ok(ctrls) = self.controls.lock() {
            if let Some(c) = ctrls.get(product) {
                c.paused.store(true, Ordering::Relaxed);
            }
        }
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(j) = jobs.get_mut(product) {
                if j.status == "downloading" || j.status == "preparing" {
                    j.status = "paused".to_string();
                    j.speed_bps = 0;
                }
            }
        }
    }

    pub fn resume(&self, product: &str) {
        if let Ok(ctrls) = self.controls.lock() {
            if let Some(c) = ctrls.get(product) {
                c.paused.store(false, Ordering::Relaxed);
            }
        }
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(j) = jobs.get_mut(product) {
                if j.status == "paused" {
                    j.status = "downloading".to_string();
                }
            }
        }
    }

    pub fn cancel(&self, product: &str) {
        if let Ok(ctrls) = self.controls.lock() {
            if let Some(c) = ctrls.get(product) {
                c.cancelled.store(true, Ordering::Relaxed);
                c.paused.store(false, Ordering::Relaxed);
            }
        }
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(j) = jobs.get_mut(product) {
                j.status = "cancelled".to_string();
                j.speed_bps = 0;
            }
        }
    }

    pub fn pause_all_active(&self) {
        let keys: Vec<String> = self
            .jobs
            .lock()
            .map(|m| {
                m.iter()
                    .filter(|(_, j)| j.status == "downloading")
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        for k in keys {
            self.pause(&k);
        }
    }

    pub fn resume_all_paused(&self) {
        let keys: Vec<String> = self
            .jobs
            .lock()
            .map(|m| {
                m.iter()
                    .filter(|(_, j)| j.status == "paused")
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        for k in keys {
            self.resume(&k);
        }
    }

    pub fn start_install_or_update(
        &self,
        product: String,
        region: String,
        locale: String,
        install_dir: String,
        db: Arc<Database>,
        events: EventBus,
    ) -> Result<(), String> {
        self.start_job(product, region, locale, install_dir, false, db, events)
    }

    /// Pre-downloads upcoming `bgdl` CASC blobs into local storage without touching
    /// `.build.info` or live executables, so the current version remains playable!
    pub fn start_predownload(
        &self,
        product: String,
        region: String,
        locale: String,
        install_dir: String,
        db: Arc<Database>,
        events: EventBus,
    ) -> Result<(), String> {
        self.start_job(product, region, locale, install_dir, true, db, events)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_job(
        &self,
        product: String,
        region: String,
        locale: String,
        install_dir: String,
        predownload: bool,
        db: Arc<Database>,
        events: EventBus,
    ) -> Result<(), String> {
        let prod_lc = product.trim().to_ascii_lowercase();
        let prod_meta = find_product(&prod_lc);
        let title = prod_meta
            .map(|p| p.title.to_string())
            .unwrap_or_else(|| prod_lc.to_uppercase());

        // Prevent duplicate concurrent install of the same product
        if let Ok(jobs) = self.jobs.lock() {
            if let Some(existing) = jobs.get(&prod_lc) {
                if existing.status == "preparing" || existing.status == "downloading" {
                    return Err(format!("{title} уже скачивается"));
                }
            }
        }

        let paused = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));

        if let Ok(mut ctrls) = self.controls.lock() {
            ctrls.insert(
                prod_lc.clone(),
                JobControl {
                    paused: paused.clone(),
                    cancelled: cancelled.clone(),
                },
            );
        }

        let job = BnetDownloadJob {
            product: prod_lc.clone(),
            title: title.clone(),
            region: region.clone(),
            locale: locale.clone(),
            install_dir: install_dir.clone(),
            version: String::new(),
            status: "preparing".to_string(),
            phase: "Запрос Ribbit и TACT-манифестов...".to_string(),
            downloaded_bytes: 0,
            total_bytes: 0,
            completed_files: 0,
            total_files: 0,
            speed_bps: 0,
            error: None,
        };
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.insert(prod_lc.clone(), job);
        }

        let jobs_ref = self.jobs.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    set_job_error(&jobs_ref, &prod_lc, format!("Runtime error: {e}"));
                    return;
                }
            };

            let res = rt.block_on(run_tact_casc_pipeline(
                &prod_lc,
                &title,
                &region,
                &locale,
                &install_dir,
                predownload,
                paused,
                cancelled,
                jobs_ref.clone(),
                db,
                events,
            ));
            if let Err(e) = res {
                set_job_error(&jobs_ref, &prod_lc, e);
            }
        });

        Ok(())
    }
}

fn update_job<F: FnOnce(&mut BnetDownloadJob)>(
    jobs: &Arc<Mutex<HashMap<String, BnetDownloadJob>>>,
    product: &str,
    f: F,
) {
    if let Ok(mut map) = jobs.lock() {
        if let Some(j) = map.get_mut(product) {
            f(j);
        }
    }
}

fn set_job_error(jobs: &Arc<Mutex<HashMap<String, BnetDownloadJob>>>, product: &str, err: String) {
    update_job(jobs, product, |j| {
        if j.status != "cancelled" {
            j.status = "error".to_string();
            j.phase = format!("Ошибка: {err}");
            j.error = Some(err);
            j.speed_bps = 0;
        }
    });
}

async fn fetch_from_mirrors(
    client: &reqwest::Client,
    hosts: &[String],
    cdn_path: &str,
    rel_url: &str,
    range: Option<(u32, u32)>,
) -> Result<Vec<u8>, String> {
    let mut last_err = String::new();
    for host in hosts {
        let url = format!("http://{host}/{cdn_path}/{rel_url}");
        let mut req = client.get(&url);
        if let Some((start, size)) = range {
            let end = start.saturating_add(size).saturating_sub(1);
            req = req.header("Range", format!("bytes={start}-{end}"));
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(b) => return Ok(b.to_vec()),
                Err(e) => last_err = format!("Body read error ({url}): {e}"),
            },
            Ok(resp) => last_err = format!("HTTP {} ({url})", resp.status()),
            Err(e) => last_err = format!("Request error ({url}): {e}"),
        }
    }
    Err(last_err)
}

#[allow(clippy::too_many_arguments)]
async fn run_tact_casc_pipeline(
    product: &str,
    title: &str,
    region: &str,
    locale: &str,
    install_dir_str: &str,
    predownload: bool,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    jobs: Arc<Mutex<HashMap<String, BnetDownloadJob>>>,
    db: Arc<Database>,
    events: EventBus,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(32)
        .user_agent("Yoru/1.1 (Linux; TACT/CASC)")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let install_dir = PathBuf::from(install_dir_str);
    std::fs::create_dir_all(&install_dir)
        .map_err(|e| format!("Не удалось создать папку установки: {e}"))?;

    // 1. Ribbit versions (or bgdl for pre-download) + cdns
    let ver = if predownload {
        crate::bnet::fetch_bgdl(region, product)
            .await?
            .ok_or_else(|| "Предзагрузка (bgdl) сейчас недоступна для этой игры".to_string())?
    } else {
        fetch_version(region, product).await?
    };
    let cdn = fetch_cdns(region, product).await?;
    if cdn.hosts.is_empty() {
        return Err("Ribbit не вернул CDN-серверы".to_string());
    }
    update_job(&jobs, product, |j| {
        j.version = ver.versions_name.clone();
        j.phase = format!("Загрузка BuildConfig и CDNConfig (v{})...", ver.versions_name);
    });

    // 2. Fetch BuildConfig + CDNConfig
    let bc_rel = format!(
        "config/{}/{}/{}",
        &ver.build_config[0..2],
        &ver.build_config[2..4],
        ver.build_config
    );
    let cc_rel = format!(
        "config/{}/{}/{}",
        &ver.cdn_config[0..2],
        &ver.cdn_config[2..4],
        ver.cdn_config
    );
    let bc_bytes = fetch_from_mirrors(&client, &cdn.hosts, &cdn.path, &bc_rel, None).await?;
    let cc_bytes = fetch_from_mirrors(&client, &cdn.hosts, &cdn.path, &cc_rel, None).await?;

    let build_cfg = TactConfig::parse(&String::from_utf8_lossy(&bc_bytes));
    let cdn_cfg = TactConfig::parse(&String::from_utf8_lossy(&cc_bytes));

    let mut casc = CascStorage::open(&install_dir, product)?;
    casc.save_config(&ver.build_config, &bc_bytes)?;
    casc.save_config(&ver.cdn_config, &cc_bytes)?;

    // 3. Fetch CDN archive indices in parallel (32 concurrent workers + local cache in indices/)
    let archives = cdn_cfg.list("archives").to_vec();
    let indices_dir = casc.root_dir.join("indices");
    let _ = std::fs::create_dir_all(&indices_dir);
    let mut archive_map: HashMap<[u8; 16], ArchiveLocation> = HashMap::new();
    let total_arch = archives.len();
    update_job(&jobs, product, |j| {
        j.phase = format!("Индексация CDN-архивов (0 / {total_arch})...");
    });

    let mut indexed_done = 0usize;
    for chunk_start in (0..total_arch).step_by(32) {
        while paused.load(Ordering::Relaxed) {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }

        let chunk_end = (chunk_start + 32).min(total_arch);
        let mut handles = Vec::with_capacity(chunk_end - chunk_start);
        for i in chunk_start..chunk_end {
            let arch = archives[i].clone();
            let cache_path = indices_dir.join(format!("{arch}.index"));
            let client_c = client.clone();
            let hosts_c = cdn.hosts.clone();
            let path_c = cdn.path.clone();
            handles.push(tokio::spawn(async move {
                if let Ok(cached) = std::fs::read(&cache_path) {
                    if cached.len() >= 28 {
                        return (i, Ok(cached));
                    }
                }
                let rel = format!("data/{}/{}/{arch}.index", &arch[0..2], &arch[2..4]);
                let res = fetch_from_mirrors(&client_c, &hosts_c, &path_c, &rel, None).await;
                if let Ok(ref bytes) = res {
                    let _ = std::fs::write(&cache_path, bytes);
                }
                (i, res)
            }));
        }

        for h in handles {
            if let Ok((i, Ok(idx_bytes))) = h.await {
                let _ = parse_cdn_index(&idx_bytes, Some(i as u16), &mut archive_map);
            }
            indexed_done += 1;
        }

        update_job(&jobs, product, |j| {
            j.phase = format!("Индексация CDN-архивов ({indexed_done} / {total_arch})...");
        });
    }

    // Helper closure to fetch a BLTE blob by hex/byte ekey (checks archive_map first, else loose file)
    let fetch_ekey = |ekey: [u8; 16]| {
        let client = client.clone();
        let hosts = cdn.hosts.clone();
        let cdn_path = cdn.path.clone();
        let loc = archive_map.get(&ekey).copied();
        let arch_hash = loc
            .and_then(|l| archives.get(l.archive_index as usize))
            .cloned();
        async move {
            if let (Some(l), Some(ah)) = (loc, arch_hash) {
                let rel = format!("data/{}/{}/{ah}", &ah[0..2], &ah[2..4]);
                if let Ok(bytes) =
                    fetch_from_mirrors(&client, &hosts, &cdn_path, &rel, Some((l.offset, l.size)))
                        .await
                {
                    return Ok(bytes);
                }
            }
            let hex_key = hex::encode(ekey);
            let rel = format!("data/{}/{}/{hex_key}", &hex_key[0..2], &hex_key[2..4]);
            fetch_from_mirrors(&client, &hosts, &cdn_path, &rel, None).await
        }
    };

    // 4. Fetch & store core TACT metadata blobs (install, encoding, root, download) into CASC
    // so the game binary can boot and locate resources without Battle.net.exe!
    let install_ekey_hex = build_cfg
        .second_or_first("install")
        .ok_or_else(|| "BuildConfig missing 'install' key".to_string())?;
    let install_ekey_bytes = parse_hex16(install_ekey_hex)?;
    update_job(&jobs, product, |j| {
        j.phase = "Загрузка метаданных CASC (Install / Encoding / Root)...".to_string();
    });
    let install_blte = fetch_ekey(install_ekey_bytes).await?;
    casc.write_blte_blob(&install_ekey_bytes, &install_blte)?;
    let install_raw = decode_blte(&install_blte)?;
    let install_entries = parse_install_manifest(&install_raw, locale)?;

    // Detect shared subfolder (`_retail_`, `_classic_`, etc.) from catalog exe path
    let shared_sub: Option<&str> = find_product(product).and_then(|p| {
        let first = p.exe_rel_path.split('/').next()?;
        if first.starts_with('_') && first.ends_with('_') {
            Some(first)
        } else {
            None
        }
    });
    let install_base_dir = match shared_sub {
        Some(sub) => install_dir.join(sub),
        None => install_dir.clone(),
    };

    // If upgrading from a different local build_key, always refresh Install binaries even if size matches
    let local_build_matches = crate::bnet::parse_build_info_dir(&install_dir)
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .find(|r| r.product.eq_ignore_ascii_case(product))
        })
        .map(|r| r.build_key.eq_ignore_ascii_case(&ver.build_config))
        .unwrap_or(false);

    let missing_install: Vec<_> = install_entries
        .iter()
        .filter(|e| {
            if !local_build_matches {
                return true;
            }
            let p = if shared_sub.map(|s| e.path.starts_with(&format!("{s}/"))).unwrap_or(false) {
                install_dir.join(&e.path)
            } else {
                install_base_dir.join(&e.path)
            };
            !p.is_file() || std::fs::metadata(&p).map(|m| m.len() != e.size as u64).unwrap_or(true)
        })
        .cloned()
        .collect();

    let enc_ekey_hex = build_cfg
        .second_or_first("encoding")
        .ok_or_else(|| "BuildConfig missing 'encoding' key".to_string())?;
    let enc_ekey = parse_hex16(enc_ekey_hex)?;
    let root_ckey = build_cfg
        .first("root")
        .and_then(|h| parse_hex16(h).ok());

    let need_encoding = !missing_install.is_empty()
        || !casc.contains_ekey(&enc_ekey)
        || root_ckey.is_some();

    if need_encoding {
        update_job(&jobs, product, |j| {
            j.phase = "Загрузка таблицы Encoding и Root в CASC...".to_string();
        });
        let enc_blte = fetch_ekey(enc_ekey).await?;
        casc.write_blte_blob(&enc_ekey, &enc_blte)?;
        let enc_raw = decode_blte(&enc_blte)?;

        let mut wanted: HashSet<[u8; 16]> = missing_install.iter().map(|e| e.ckey).collect();
        if let Some(rc) = root_ckey {
            wanted.insert(rc);
        }
        let ckey_to_ekey = resolve_ckeys_in_encoding(&enc_raw, &wanted)?;

        // Store `root` BLTE blob into CASC so Overwatch.exe can locate all game resources
        if let Some(rc) = root_ckey {
            if let Some(&root_ekey) = ckey_to_ekey.get(&rc) {
                if !casc.contains_ekey(&root_ekey) {
                    if let Ok(root_blte) = fetch_ekey(root_ekey).await {
                        casc.write_blte_blob(&root_ekey, &root_blte)?;
                    }
                }
            }
        }

        if !predownload && !missing_install.is_empty() {
            update_job(&jobs, product, |j| {
                j.status = "downloading".to_string();
                j.phase = format!("Установка исполняемых файлов ({})...", missing_install.len());
            });

            for entry in &missing_install {
                while paused.load(Ordering::Relaxed) {
                    if cancelled.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if let Some(&ekey) = ckey_to_ekey.get(&entry.ckey) {
                    let blte = fetch_ekey(ekey).await?;
                    let raw = decode_blte(&blte)?;
                    let out_path = if shared_sub
                        .map(|s| entry.path.starts_with(&format!("{s}/")))
                        .unwrap_or(false)
                    {
                        install_dir.join(&entry.path)
                    } else {
                        install_base_dir.join(&entry.path)
                    };
                    if let Some(parent) = out_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    std::fs::write(&out_path, &raw)
                        .map_err(|e| format!("Failed writing {}: {e}", out_path.display()))?;
                }
            }
        }
    }

    // 5. Fetch & decode Download manifest -> stream CASC blobs in parallel
    let dl_ekey_hex = build_cfg
        .second_or_first("download")
        .ok_or_else(|| "BuildConfig missing 'download' key".to_string())?;
    let dl_ekey = parse_hex16(dl_ekey_hex)?;
    update_job(&jobs, product, |j| {
        j.phase = "Загрузка Download-манифеста CASC...".to_string();
    });
    let dl_blte = fetch_ekey(dl_ekey).await?;
    casc.write_blte_blob(&dl_ekey, &dl_blte)?;
    let dl_raw = decode_blte(&dl_blte)?;
    let dl_entries = parse_download_manifest(&dl_raw, locale)?;

    let total_bytes: u64 = dl_entries.iter().map(|e| e.size).sum();
    let total_files = dl_entries.len();
    let mut already_bytes: u64 = 0;
    let mut already_files: usize = 0;
    let mut pending = Vec::new();
    for e in dl_entries {
        if casc.contains_ekey(&e.ekey) {
            already_bytes = already_bytes.saturating_add(e.size);
            already_files += 1;
        } else {
            pending.push(e);
        }
    }

    update_job(&jobs, product, |j| {
        j.status = "downloading".to_string();
        j.phase = format!("Скачивание CASC ({} из {} файлов)...", already_files, total_files);
        j.total_bytes = total_bytes;
        j.downloaded_bytes = already_bytes;
        j.total_files = total_files;
        j.completed_files = already_files;
    });

    // Write initial `.build.info` right away (only for live install/update, never overwrite during pre-download)
    let install_ckey = build_cfg.first("install").unwrap_or("");
    if !predownload {
        let _ = write_build_info(
            &install_dir,
            region,
            product,
            &ver.build_config,
            &ver.cdn_config,
            install_ckey,
            &cdn.path,
            &cdn.hosts,
            &cdn.servers,
            locale,
            &ver.versions_name,
            &ver.key_ring,
        );
    }

    // Parallel batch download (32 concurrent HTTP workers per batch, flush indices periodically)
    let mut downloaded = already_bytes;
    let mut completed = already_files;
    let mut speed_window_start = Instant::now();
    let mut speed_window_bytes: u64 = 0;

    for chunk in pending.chunks(32) {
        while paused.load(Ordering::Relaxed) {
            if cancelled.load(Ordering::Relaxed) {
                let _ = casc.flush_indices();
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if cancelled.load(Ordering::Relaxed) {
            let _ = casc.flush_indices();
            return Ok(());
        }

        let mut handles = Vec::with_capacity(chunk.len());
        for entry in chunk {
            let ekey = entry.ekey;
            let sz = entry.size;
            let fut = fetch_ekey(ekey);
            handles.push(tokio::spawn(async move { (ekey, sz, fut.await) }));
        }

        for h in handles {
            let (ekey, sz, res) = h.await.map_err(|e| format!("Worker join error: {e}"))?;
            match res {
                Ok(blte_bytes) => {
                    casc.write_blte_blob(&ekey, &blte_bytes)?;
                    let actual = blte_bytes.len() as u64;
                    downloaded = downloaded.saturating_add(sz.max(actual));
                    speed_window_bytes = speed_window_bytes.saturating_add(actual);
                    completed += 1;
                }
                Err(_) => {
                    // Retry once on transient CDN error
                    if let Ok(blte_bytes) = fetch_ekey(ekey).await {
                        casc.write_blte_blob(&ekey, &blte_bytes)?;
                        let actual = blte_bytes.len() as u64;
                        downloaded = downloaded.saturating_add(sz.max(actual));
                        speed_window_bytes = speed_window_bytes.saturating_add(actual);
                        completed += 1;
                    }
                }
            }
        }

        if completed % 256 == 0 {
            let _ = casc.flush_indices();
        }

        let elapsed = speed_window_start.elapsed().as_secs_f64();
        let speed_bps = if elapsed >= 0.4 {
            let bps = (speed_window_bytes as f64 / elapsed) as u64;
            speed_window_start = Instant::now();
            speed_window_bytes = 0;
            Some(bps)
        } else {
            None
        };

        update_job(&jobs, product, |j| {
            j.downloaded_bytes = downloaded.min(total_bytes);
            j.completed_files = completed;
            j.phase = format!("Скачивание CASC ({completed} / {total_files})");
            if let Some(bps) = speed_bps {
                j.speed_bps = bps;
            }
        });
    }

    // 6. Final flush of CASC indices & `.build.info`
    update_job(&jobs, product, |j| {
        j.phase = if predownload {
            "Запись индексов предзагрузки CASC...".to_string()
        } else {
            "Запись индексов CASC и .build.info...".to_string()
        };
        j.speed_bps = 0;
    });
    casc.flush_indices()?;

    if predownload {
        update_job(&jobs, product, |j| {
            j.status = "completed".to_string();
            j.phase = format!("Предзагружено (v{}) — готово к дню патча!", ver.versions_name);
            j.downloaded_bytes = j.total_bytes;
            j.completed_files = j.total_files;
            j.speed_bps = 0;
        });
        return Ok(());
    }

    write_build_info(
        &install_dir,
        region,
        product,
        &ver.build_config,
        &ver.cdn_config,
        install_ckey,
        &cdn.path,
        &cdn.hosts,
        &cdn.servers,
        locale,
        &ver.versions_name,
        &ver.key_ring,
    )?;

    // Write `.flavor.info` inside shared subfolder (`_retail_`, `_classic_`, etc.)
    // so the game binary knows which Product row to load from `../.build.info`!
    if install_base_dir != install_dir {
        let _ = std::fs::create_dir_all(&install_base_dir);
        let flavor = format!("Product Flavor!STRING:0\n{product}\n");
        let _ = std::fs::write(install_base_dir.join(".flavor.info"), flavor);
    }

    // 7. Register / update installed Battle.net target in Yoru DB
    let prod_meta = find_product(product);
    let exe_path = prod_meta
        .map(|p| install_dir.join(p.exe_rel_path))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().to_string());
    let steam_app_id = prod_meta.and_then(|p| p.steam_app_id);

    let _ = db.add_or_merge_bnet_target(
        product,
        region,
        locale,
        title,
        steam_app_id,
        install_dir_str,
        exe_path.as_deref(),
        exe_path.is_some(),
    );
    events.emit(YoruEvent::ArtReady);

    update_job(&jobs, product, |j| {
        j.status = "completed".to_string();
        j.phase = format!("Установлено (v{})", ver.versions_name);
        j.downloaded_bytes = j.total_bytes;
        j.completed_files = j.total_files;
        j.speed_bps = 0;
    });

    Ok(())
}

fn parse_hex16(s: &str) -> Result<[u8; 16], String> {
    let bytes = hex::decode(s.trim()).map_err(|e| format!("Invalid hex key '{s}': {e}"))?;
    if bytes.len() != 16 {
        return Err(format!("Expected 16-byte key, got {}", bytes.len()));
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&bytes);
    Ok(out)
}
