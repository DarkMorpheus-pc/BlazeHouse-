use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CHANNEL_CACHE_TTL: Duration = Duration::from_secs(60);
const BLAZE_REPO_REFRESH_TIMEOUT: Duration = Duration::from_secs(15);
const DNF_CHECK_TIMEOUT: Duration = Duration::from_secs(35);
const DNF_FORCE_REFRESH_TIMEOUT: Duration = Duration::from_secs(50);
const DNF_CACHEONLY_TIMEOUT: Duration = Duration::from_secs(10);

static CHANNEL_CACHE: OnceLock<Mutex<HashMap<String, (Instant, UpdateChannelInfo)>>> =
    OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageUpdate {
    pub id: String,
    pub name: String,
    pub current_version: String,
    pub new_version: String,
    pub size_mb: f32,
    #[serde(rename = "type")]
    pub pkg_type: String,
    pub source: String,
    pub description: String,
    pub changelog: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeTargetInfo {
    pub series: String,
    pub target_releasever: String,
    pub ready: bool,
    pub min_blaze_release: String,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateChannelInfo {
    pub distro_family: String,
    pub product_name: String,
    pub product_series: String,
    pub github_repo: String,
    pub channel_url: String,
    pub rpm_repo_url: String,
    pub current_releasever: String,
    pub online_reachable: bool,
    pub remote_series: Option<String>,
    pub remote_base_fedora: Option<String>,
    pub remote_packages: BTreeMap<String, String>,
    pub release_notes: String,
    pub upgrade_target: Option<UpgradeTargetInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RemoteUpgradeTarget {
    #[serde(default)]
    series: String,
    #[serde(default)]
    target_releasever: String,
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    min_blaze_release: String,
    #[serde(default)]
    notes: String,
}

#[derive(Debug, Deserialize)]
struct RemoteChannelManifest {
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    series: Option<String>,
    #[serde(default)]
    base_fedora: Option<String>,
    #[serde(default)]
    repo_url: Option<String>,
    #[serde(default)]
    github_repo: Option<String>,
    #[serde(default)]
    packages: BTreeMap<String, String>,
    #[serde(default)]
    upgrade_target: Option<RemoteUpgradeTarget>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseManifest {
    #[serde(default)]
    tag_name: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
}

pub fn parse_channel_conf(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    map
}

pub fn build_default_channel_info(
    channel_conf: Option<&str>,
    os_release: Option<&str>,
    distro: &str,
) -> UpdateChannelInfo {
    let mut version_id = String::new();
    let mut os_id = String::new();
    let mut os_like = String::new();

    if let Some(os_txt) = os_release {
        let os_map = parse_channel_conf(os_txt);
        version_id = os_map.get("VERSION_ID").cloned().unwrap_or_default();
        os_id = os_map.get("ID").cloned().unwrap_or_default().to_lowercase();
        os_like = os_map.get("ID_LIKE").cloned().unwrap_or_default().to_lowercase();
    }

    let is_fedora_family = os_id.contains("blazeos")
        || os_id.contains("fedora")
        || os_like.contains("fedora")
        || (os_id.is_empty() && distro == "fedora");

    let mut info = if is_fedora_family {
        UpdateChannelInfo {
            distro_family: "solar-evolution".to_string(),
            product_name: "Blaze SolarEvolution".to_string(),
            product_series: "5.06.1".to_string(),
            github_repo: "DarkMorpheus-pc/Blaze-SolarEvolution".to_string(),
            channel_url: "https://darkmorpheus-pc.github.io/Blaze-SolarEvolution/repo/channel.json".to_string(),
            rpm_repo_url: "https://darkmorpheus-pc.github.io/Blaze-SolarEvolution/repo/".to_string(),
            current_releasever: if version_id.is_empty() { "45".to_string() } else { version_id.clone() },
            online_reachable: false,
            remote_series: None,
            remote_base_fedora: None,
            remote_packages: BTreeMap::new(),
            release_notes: "Fedora tabanlı Blaze SolarEvolution resmi GitHub Pages RPM kanalı".to_string(),
            upgrade_target: None,
            error: None,
        }
    } else {
        UpdateChannelInfo {
            distro_family: "universe".to_string(),
            product_name: "Blaze Universe".to_string(),
            product_series: "Rolling".to_string(),
            github_repo: "DarkMorpheus-pc/Blaze-Universe-".to_string(),
            channel_url: "https://api.github.com/repos/DarkMorpheus-pc/Blaze-Universe-/releases/latest".to_string(),
            rpm_repo_url: String::new(),
            current_releasever: if version_id.is_empty() { distro.to_string() } else { version_id.clone() },
            online_reachable: false,
            remote_series: None,
            remote_base_fedora: None,
            remote_packages: BTreeMap::new(),
            release_notes: "Arch/Debian tabanlı Blaze Universe GitHub sürüm kanalı".to_string(),
            upgrade_target: None,
            error: None,
        }
    };

    if let Some(conf_txt) = channel_conf {
        let cfg = parse_channel_conf(conf_txt);
        if let Some(v) = cfg.get("distro_family").filter(|s| !s.is_empty()) {
            info.distro_family = v.clone();
        }
        if let Some(v) = cfg.get("product_name").filter(|s| !s.is_empty()) {
            info.product_name = v.clone();
        }
        if let Some(v) = cfg.get("product_series").filter(|s| !s.is_empty()) {
            info.product_series = v.clone();
        }
        if let Some(v) = cfg.get("github_repo").filter(|s| !s.is_empty()) {
            info.github_repo = v.clone();
        }
        if let Some(v) = cfg.get("repo_manifest_url").filter(|s| !s.is_empty()) {
            info.channel_url = v.clone();
        }
        if let Some(v) = cfg.get("rpm_repo_baseurl").filter(|s| !s.is_empty()) {
            info.rpm_repo_url = v.clone();
        }
        if let Some(v) = cfg.get("current_releasever").filter(|s| !s.is_empty()) {
            info.current_releasever = v.clone();
        }
    }

    info
}

pub fn apply_remote_channel_json(info: &mut UpdateChannelInfo, raw_json: &str) -> Result<(), String> {
    if info.channel_url.contains("api.github.com/") {
        let gh: GitHubReleaseManifest =
            serde_json::from_str(raw_json).map_err(|e| format!("GitHub JSON ayrıştırılamadı: {e}"))?;
        info.online_reachable = true;
        if let Some(tag) = gh.tag_name.filter(|s| !s.is_empty()) {
            info.remote_series = Some(tag);
        } else if let Some(name) = gh.name.filter(|s| !s.is_empty()) {
            info.remote_series = Some(name);
        }
        if let Some(body) = gh.body.filter(|s| !s.trim().is_empty()) {
            info.release_notes = body.lines().take(6).collect::<Vec<_>>().join(" ");
        }
        return Ok(());
    }

    let manifest: RemoteChannelManifest =
        serde_json::from_str(raw_json).map_err(|e| format!("channel.json ayrıştırılamadı: {e}"))?;
    info.online_reachable = true;
    if let Some(p) = manifest.product.filter(|s| !s.is_empty()) {
        info.product_name = p;
    }
    if let Some(r) = manifest.github_repo.filter(|s| !s.is_empty()) {
        info.github_repo = r;
    }
    if let Some(u) = manifest.repo_url.filter(|s| !s.is_empty()) {
        info.rpm_repo_url = u;
    }
    info.remote_series = manifest.series;
    info.remote_base_fedora = manifest.base_fedora;
    info.remote_packages = manifest.packages;
    if let Some(target) = manifest.upgrade_target {
        if !target.notes.trim().is_empty() {
            info.release_notes = target.notes.clone();
        }
        info.upgrade_target = Some(UpgradeTargetInfo {
            series: target.series,
            target_releasever: target.target_releasever,
            ready: target.ready,
            min_blaze_release: target.min_blaze_release,
            notes: target.notes,
        });
    }
    Ok(())
}

#[derive(Debug)]
enum CommandRunError {
    Spawn(String),
    TimedOut,
}

fn run_command_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Output, CommandRunError> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| CommandRunError::Spawn(format!("{program}: {e}")))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(CommandRunError::TimedOut);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(CommandRunError::Spawn(format!("{program}: {e}")));
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum RpmSeg<'a> {
    Tilde,
    Caret,
    Alpha(&'a str),
    Digit(&'a str),
}

fn split_rpm_segments(s: &str) -> Vec<RpmSeg<'_>> {
    let bytes = s.as_bytes();
    let mut segs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'~' {
            segs.push(RpmSeg::Tilde);
            i += 1;
        } else if b == b'^' {
            segs.push(RpmSeg::Caret);
            i += 1;
        } else if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let trimmed = s[start..i].trim_start_matches('0');
            segs.push(RpmSeg::Digit(if trimmed.is_empty() { "0" } else { trimmed }));
        } else if b.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            segs.push(RpmSeg::Alpha(&s[start..i]));
        } else {
            i += 1;
        }
    }
    segs
}

fn seg_rank(seg: &RpmSeg<'_>) -> i8 {
    match seg {
        RpmSeg::Tilde => -1,
        RpmSeg::Caret => 0,
        RpmSeg::Alpha(_) => 1,
        RpmSeg::Digit(_) => 2,
    }
}

fn compare_rpm_part(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let sa = split_rpm_segments(a);
    let sb = split_rpm_segments(b);
    for (xa, xb) in sa.iter().zip(sb.iter()) {
        let ord = seg_rank(xa).cmp(&seg_rank(xb));
        if ord != Ordering::Equal {
            return ord;
        }
        match (xa, xb) {
            (RpmSeg::Digit(da), RpmSeg::Digit(db)) => {
                let len_ord = da.len().cmp(&db.len());
                if len_ord != Ordering::Equal {
                    return len_ord;
                }
                let lex = da.cmp(db);
                if lex != Ordering::Equal {
                    return lex;
                }
            }
            (RpmSeg::Alpha(aa), RpmSeg::Alpha(ab)) => {
                let lex = aa.cmp(ab);
                if lex != Ordering::Equal {
                    return lex;
                }
            }
            _ => {}
        }
    }
    if sa.len() == sb.len() {
        return Ordering::Equal;
    }
    if sa.len() < sb.len() {
        if matches!(sb[sa.len()], RpmSeg::Tilde) {
            Ordering::Greater
        } else {
            Ordering::Less
        }
    } else if matches!(sa[sb.len()], RpmSeg::Tilde) {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

fn split_rpm_evr(raw: &str) -> (u64, &str, &str) {
    let trimmed = raw.trim();
    let (epoch, rest) = if let Some((e, r)) = trimmed.split_once(':') {
        if !e.is_empty() && e.chars().all(|c| c.is_ascii_digit()) {
            (e.parse::<u64>().unwrap_or(0), r)
        } else {
            (0, trimmed)
        }
    } else {
        (0, trimmed)
    };
    let (ver, rel) = rest.rsplit_once('-').unwrap_or((rest, ""));
    (epoch, ver, rel)
}

pub fn compare_rpm_evr(left: &str, right: &str) -> Ordering {
    let (e1, v1, r1) = split_rpm_evr(left);
    let (e2, v2, r2) = split_rpm_evr(right);
    e1.cmp(&e2)
        .then_with(|| compare_rpm_part(v1, v2))
        .then_with(|| compare_rpm_part(r1, r2))
}

pub fn get_update_channel_blocking(distro: String, force: bool) -> UpdateChannelInfo {
    if !force {
        if let Some(cache) = CHANNEL_CACHE.get() {
            if let Ok(guard) = cache.lock() {
                if let Some((fetched_at, cached)) = guard.get(&distro) {
                    if cached.online_reachable && fetched_at.elapsed() < CHANNEL_CACHE_TTL {
                        return cached.clone();
                    }
                }
            }
        }
    }

    let channel_conf = fs::read_to_string("/etc/blazeos/update-channel.conf").ok();
    let os_release = fs::read_to_string("/etc/os-release").ok();
    let mut info = build_default_channel_info(channel_conf.as_deref(), os_release.as_deref(), &distro);

    if info.channel_url.starts_with("https://") {
        let out = run_command_with_timeout(
            "curl",
            &[
                "-fsSL",
                "--connect-timeout",
                "4",
                "--max-time",
                "6",
                "-A",
                "BlazeHouse/5.1",
                &info.channel_url,
            ],
            Duration::from_secs(8),
        );
        match out {
            Ok(res) if res.status.success() => {
                let body = String::from_utf8_lossy(&res.stdout);
                if let Err(err) = apply_remote_channel_json(&mut info, &body) {
                    info.online_reachable = false;
                    info.error = Some(err);
                } else {
                    let cache = CHANNEL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
                    if let Ok(mut guard) = cache.lock() {
                        guard.insert(distro, (Instant::now(), info.clone()));
                    }
                }
            }
            Ok(res) => {
                info.online_reachable = false;
                let msg = String::from_utf8_lossy(&res.stderr).trim().to_string();
                info.error = Some(if msg.is_empty() {
                    format!("Kanal yanıt vermedi (curl çıkış kodu {:?})", res.status.code())
                } else {
                    msg
                });
            }
            Err(CommandRunError::TimedOut) => {
                info.online_reachable = false;
                info.error = Some("Kanal bağlantısı zaman aşımına uğradı".to_string());
            }
            Err(CommandRunError::Spawn(e)) => {
                info.online_reachable = false;
                info.error = Some(format!("curl çalıştırılamadı: {e}"));
            }
        }
    }

    info
}

#[tauri::command]
pub async fn get_update_channel(
    distro: String,
    force: Option<bool>,
) -> Result<UpdateChannelInfo, String> {
    let do_force = force.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || get_update_channel_blocking(distro, do_force))
        .await
        .map_err(|e| e.to_string())
}

fn package(name: &str, old: &str, new: &str, source: &str) -> PackageUpdate {
    PackageUpdate {
        id: name.into(),
        name: name.into(),
        current_version: old.into(),
        new_version: new.into(),
        size_mb: 0.0,
        pkg_type: "feature".into(),
        source: source.into(),
        description: String::new(),
        changelog: vec![],
    }
}

pub fn build_fedora_check_upgrade_args(force_refresh: bool, cache_only: bool) -> Vec<&'static str> {
    // --assumeyes on check-upgrade never installs packages; it only accepts local
    // gpgkey=file:///etc/pki/rpm-gpg/... imports into ~/.cache/libdnf5 so
    // repo_gpgcheck=1 does not fail on non-interactive stdin and silently skip [blaze].
    // --skip-file-locks ensures BlazeHouse never blocks concurrent `sudo dnf update` runs.
    // Bounded timeout/retries prevent dead Fedora mirrors or VM NAT from hanging for minutes.
    let mut args = vec![
        "check-upgrade",
        "--quiet",
        "--assumeyes",
        "--skip-file-locks",
        "--setopt=timeout=12",
        "--setopt=retries=2",
    ];
    if cache_only {
        args.push("--cacheonly");
    } else if force_refresh {
        args.push("--refresh");
    }
    args
}

pub fn build_fedora_blaze_refresh_args() -> Vec<&'static str> {
    vec![
        "makecache",
        "--repo=blaze",
        "--refresh",
        "--quiet",
        "--assumeyes",
        "--skip-file-locks",
        "--setopt=timeout=10",
        "--setopt=retries=2",
    ]
}

fn is_safe_pkg_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

fn blaze_channel_has_unseen_updates() -> bool {
    let info = get_update_channel_blocking("fedora".to_string(), false);
    if !info.online_reachable || info.remote_packages.is_empty() {
        return false;
    }
    let pkg_names: Vec<&str> = info
        .remote_packages
        .keys()
        .map(String::as_str)
        .filter(|name| is_safe_pkg_name(name))
        .collect();
    if pkg_names.is_empty() {
        return false;
    }
    let mut args = vec!["-q", "--qf", "%{NAME}\t%{EVR}\n", "--"];
    args.extend(pkg_names.iter().copied());
    let Ok(rpm_out) = run_command_with_timeout("rpm", &args, Duration::from_secs(6)) else {
        return false;
    };
    let text = String::from_utf8_lossy(&rpm_out.stdout);
    for line in text.lines() {
        let Some((name, installed_vr)) = line.split_once('\t') else {
            continue;
        };
        if line.contains("is not installed") {
            continue;
        }
        let installed_vr = installed_vr.trim();
        if installed_vr.is_empty() {
            continue;
        }
        if let Some(remote_vr) = info.remote_packages.get(name.trim()) {
            if compare_rpm_evr(installed_vr, remote_vr) == Ordering::Less {
                return true;
            }
        }
    }
    false
}

fn strip_rpm_arch_suffix(pkg: &str) -> &str {
    const ARCHES: [&str; 8] = [
        ".x86_64", ".noarch", ".aarch64", ".i686", ".armv7hl", ".ppc64le", ".s390x", ".riscv64",
    ];
    for suffix in ARCHES {
        if let Some(base) = pkg.strip_suffix(suffix) {
            if !base.is_empty() {
                return base;
            }
        }
    }
    pkg
}

fn parse_rpm_installed_map(stdout: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in stdout.lines() {
        if line.contains("is not installed") {
            continue;
        }
        let Some((name, evr)) = line.split_once('\t') else {
            continue;
        };
        let n = name.trim();
        let v = evr.trim();
        if !n.is_empty() && !v.is_empty() {
            map.insert(n.to_string(), v.to_string());
        }
    }
    map
}

fn apply_installed_rpm_versions(
    updates: &mut [PackageUpdate],
    installed: &HashMap<String, String>,
    queried_names: &HashSet<String>,
) {
    for item in updates.iter_mut() {
        let base = strip_rpm_arch_suffix(&item.name);
        if let Some(ver) = installed.get(base).or_else(|| installed.get(&item.name)) {
            item.current_version = ver.clone();
        } else if queried_names.contains(base) || queried_names.contains(&item.name) {
            item.current_version = "Yeni paket".to_string();
        }
    }
}

fn enrich_dnf_installed_versions(updates: &mut [PackageUpdate]) {
    if updates.is_empty() {
        return;
    }
    let mut names: Vec<String> = updates
        .iter()
        .map(|u| strip_rpm_arch_suffix(&u.name).to_string())
        .filter(|n| is_safe_pkg_name(n))
        .collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        return;
    }
    let mut installed = HashMap::new();
    let mut queried_names = HashSet::new();
    for chunk in names.chunks(120) {
        let mut args = vec!["-q", "--qf", "%{NAME}\t%{EVR}\n", "--"];
        args.extend(chunk.iter().map(String::as_str));
        if let Ok(out) = run_command_with_timeout("rpm", &args, Duration::from_secs(6)) {
            if out.status.success() || !out.stdout.is_empty() {
                for pkg_name in chunk {
                    queried_names.insert(pkg_name.clone());
                }
                installed.extend(parse_rpm_installed_map(&String::from_utf8_lossy(&out.stdout)));
            }
        }
    }
    apply_installed_rpm_versions(updates, &installed, &queried_names);
}

fn parse_update_lines(source: &str, text: &str) -> Vec<PackageUpdate> {
    let mut result = vec![];
    for line in text.lines() {
        let parts: Vec<_> = line.split_whitespace().collect();
        if source == "pacman" && parts.len() >= 4 && parts[2] == "->" {
            result.push(package(parts[0], parts[1], parts[3], source));
        }
        if source == "dnf" && parts.len() >= 3 && parts[0].contains('.') {
            result.push(package(
                parts[0],
                "Bilinmiyor",
                parts[1],
                source,
            ));
        }
        if source == "apt" && parts.len() >= 3 && parts[0].contains('/') {
            let name = parts[0].split('/').next().unwrap_or(parts[0]);
            let old = line
                .split("upgradable from: ")
                .nth(1)
                .map(|s| s.trim_end_matches(']'))
                .unwrap_or("Bilinmiyor");
            result.push(package(name, old, parts[1], source));
        }
    }
    result
}

pub fn check_system_updates_blocking(
    distro: String,
    force: bool,
    cache_only: bool,
) -> Result<Vec<PackageUpdate>, String> {
    if distro == "fedora" {
        if cache_only {
            let args = build_fedora_check_upgrade_args(false, true);
            let output = run_command_with_timeout("dnf5", &args, DNF_CACHEONLY_TIMEOUT)
                .map_err(|e| match e {
                    CommandRunError::TimedOut => "Yerel paket önbelleği sorgusu zaman aşımına uğradı.".to_string(),
                    CommandRunError::Spawn(msg) => msg,
                })?;
            let code = output.status.code().unwrap_or(-1);
            if matches!(code, 0 | 100) {
                let mut updates = parse_update_lines("dnf", &String::from_utf8_lossy(&output.stdout));
                enrich_dnf_installed_versions(&mut updates);
                return Ok(updates);
            }
            return Err("Yerel DNF5 önbelleği henüz oluşturulmadı.".to_string());
        }

        // Refresh only the tiny [blaze] repository metadata when channel.json
        // advertises a genuinely newer EVR, avoiding 50-80 MiB global Fedora
        // metadata redownloads unless the user explicitly clicked Refresh.
        if !force && blaze_channel_has_unseen_updates() {
            let blaze_args = build_fedora_blaze_refresh_args();
            let _ = run_command_with_timeout("dnf5", &blaze_args, BLAZE_REPO_REFRESH_TIMEOUT);
        }

        let args = build_fedora_check_upgrade_args(force, false);
        let timeout = if force {
            DNF_FORCE_REFRESH_TIMEOUT
        } else {
            DNF_CHECK_TIMEOUT
        };

        let output = match run_command_with_timeout("dnf5", &args, timeout) {
            Ok(out) => out,
            Err(CommandRunError::TimedOut) => {
                if !force {
                    let cached_args = build_fedora_check_upgrade_args(false, true);
                    if let Ok(cached_out) =
                        run_command_with_timeout("dnf5", &cached_args, DNF_CACHEONLY_TIMEOUT)
                    {
                        if matches!(cached_out.status.code(), Some(0 | 100)) {
                            let mut updates = parse_update_lines(
                                "dnf",
                                &String::from_utf8_lossy(&cached_out.stdout),
                            );
                            enrich_dnf_installed_versions(&mut updates);
                            return Ok(updates);
                        }
                    }
                }
                return Err(
                    "Depo denetimi zaman aşımına uğradı. Ağ bağlantınızı kontrol edip Yenile'ye basın."
                        .to_string(),
                );
            }
            Err(CommandRunError::Spawn(msg)) => return Err(msg),
        };

        let code = output.status.code().unwrap_or(-1);
        if !matches!(code, 0 | 100) {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(format!("dnf5: {stderr}"));
        }
        let mut updates = parse_update_lines("dnf", &String::from_utf8_lossy(&output.stdout));
        enrich_dnf_installed_versions(&mut updates);
        return Ok(updates);
    }

    let (program, args, source, accepted) = match distro.as_str() {
        "arch" => ("pacman", vec!["-Qu"], "pacman", vec![0, 1]),
        "debian" => ("apt", vec!["list", "--upgradable"], "apt", vec![0]),
        _ => return Err("Desteklenmeyen paket yöneticisi".into()),
    };
    let output = run_command_with_timeout(program, &args, DNF_CHECK_TIMEOUT).map_err(|e| match e {
        CommandRunError::TimedOut => format!("{program}: depo sorgusu zaman aşımına uğradı"),
        CommandRunError::Spawn(msg) => msg,
    })?;
    if !accepted.contains(&output.status.code().unwrap_or(-1))
        || (output.status.code() == Some(1) && !output.stderr.is_empty())
    {
        return Err(format!(
            "{program}: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(parse_update_lines(
        source,
        &String::from_utf8_lossy(&output.stdout),
    ))
}

#[tauri::command]
pub async fn check_system_updates(
    distro: String,
    force: Option<bool>,
    cache_only: Option<bool>,
) -> Result<Vec<PackageUpdate>, String> {
    let do_force = force.unwrap_or(false);
    let do_cache_only = cache_only.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        check_system_updates_blocking(distro, do_force, do_cache_only)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_solar_evolution_channel_from_conf_and_os_release() {
        let conf = "[channel]\ndistro_family=solar-evolution\nproduct_name=Blaze SolarEvolution\nproduct_series=5.05\ngithub_repo=DarkMorpheus-pc/Blaze-SolarEvolution\nrepo_manifest_url=https://darkmorpheus-pc.github.io/Blaze-SolarEvolution/repo/channel.json\nrpm_repo_baseurl=https://darkmorpheus-pc.github.io/Blaze-SolarEvolution/repo/\ncurrent_releasever=45\n";
        let os_rel = "ID=blazeos\nID_LIKE=\"fedora\"\nVERSION_ID=45\n";
        let info = build_default_channel_info(Some(conf), Some(os_rel), "fedora");
        assert_eq!(info.distro_family, "solar-evolution");
        assert_eq!(info.github_repo, "DarkMorpheus-pc/Blaze-SolarEvolution");
        assert_eq!(info.current_releasever, "45");
    }

    #[test]
    fn falls_back_to_blaze_universe_for_debian_or_arch() {
        let os_rel = "ID=debian\nVERSION_ID=\"13\"\n";
        let info = build_default_channel_info(None, Some(os_rel), "debian");
        assert_eq!(info.distro_family, "universe");
        assert_eq!(info.github_repo, "DarkMorpheus-pc/Blaze-Universe-");
        assert_eq!(info.current_releasever, "13");
    }

    #[test]
    fn parses_remote_channel_json_with_upgrade_target() {
        let mut info = build_default_channel_info(None, Some("ID=blazeos\nVERSION_ID=45\n"), "fedora");
        let payload = r#"{
            "product": "Blaze SolarEvolution",
            "series": "5.05",
            "base_fedora": "45",
            "repo_url": "https://darkmorpheus-pc.github.io/Blaze-SolarEvolution/repo/",
            "github_repo": "DarkMorpheus-pc/Blaze-SolarEvolution",
            "packages": {"blaze-release": "5.05-3.blaze", "blaze-house": "2.1.0-1.blaze"},
            "upgrade_target": {
                "series": "6.0",
                "target_releasever": "46",
                "ready": true,
                "min_blaze_release": "5.05-3.blaze",
                "notes": "Fedora 46 tabanina gecis hazir."
            }
        }"#;
        apply_remote_channel_json(&mut info, payload).unwrap();
        assert!(info.online_reachable);
        assert_eq!(info.remote_packages.get("blaze-house").map(String::as_str), Some("2.1.0-1.blaze"));
        let target = info.upgrade_target.unwrap();
        assert!(target.ready);
        assert_eq!(target.target_releasever, "46");
        assert_eq!(target.series, "6.0");
    }

    #[test]
    fn fedora_check_upgrade_uses_skip_file_locks_timeouts_and_modes() {
        let normal = build_fedora_check_upgrade_args(false, false);
        assert!(normal.contains(&"check-upgrade"));
        assert!(normal.contains(&"--assumeyes"));
        assert!(normal.contains(&"--skip-file-locks"));
        assert!(normal.contains(&"--setopt=timeout=12"));
        assert!(!normal.contains(&"--refresh"));
        assert!(!normal.contains(&"--cacheonly"));

        let forced = build_fedora_check_upgrade_args(true, false);
        assert!(forced.contains(&"--skip-file-locks"));
        assert!(forced.contains(&"--refresh"));
        assert!(!forced.contains(&"--cacheonly"));

        let cached = build_fedora_check_upgrade_args(true, true);
        assert!(cached.contains(&"--skip-file-locks"));
        assert!(cached.contains(&"--cacheonly"));
        assert!(!cached.contains(&"--refresh"));

        let blaze_refresh = build_fedora_blaze_refresh_args();
        assert!(blaze_refresh.contains(&"makecache"));
        assert!(blaze_refresh.contains(&"--repo=blaze"));
        assert!(blaze_refresh.contains(&"--skip-file-locks"));
        assert!(blaze_refresh.contains(&"--refresh"));
    }

    #[test]
    fn compares_rpm_evr_correctly() {
        assert_eq!(compare_rpm_evr("5.05.1-20.fc45", "5.05.1-21.fc45"), Ordering::Less);
        assert_eq!(compare_rpm_evr("5.05.1-22.fc45", "5.05.1-21.fc45"), Ordering::Greater);
        assert_eq!(compare_rpm_evr("5.05.1-21.fc45", "5.05.1-21.fc45"), Ordering::Equal);
        assert_eq!(compare_rpm_evr("2.1.0-3.fc45", "2.1.0-10.fc45"), Ordering::Less);
        assert_eq!(compare_rpm_evr("1:1.0-1.fc45", "0:9.9-9.fc45"), Ordering::Greater);
        assert_eq!(compare_rpm_evr("1.0~rc1-1.fc45", "1.0-1.fc45"), Ordering::Less);
    }

    #[test]
    fn command_timeout_kills_stalled_subprocess() {
        let start = Instant::now();
        let res = run_command_with_timeout("sh", &["-c", "sleep 10"], Duration::from_millis(150));
        assert!(matches!(res, Err(CommandRunError::TimedOut)));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn enriches_dnf_updates_with_installed_rpm_versions() {
        // Reject leading-dash option injection tokens
        assert!(!is_safe_pkg_name("-q"));
        assert!(!is_safe_pkg_name("--eval"));
        assert!(!is_safe_pkg_name(""));
        assert!(is_safe_pkg_name("solarui-config"));
        assert!(is_safe_pkg_name("libstdc++"));

        let raw = "solarui.x86_64 5.06.1-1.blaze blaze\n\
                   solarui-config.noarch 1:5.06.1-1.blaze blaze\n\
                   blaze-newpkg.noarch 1.0.0-1.blaze blaze\n\
                   chunk2-timeout-pkg.x86_64 2.0-1.fc45 updates\n";
        let mut updates = parse_update_lines("dnf", raw);
        let rpm_out = "solarui\t5.05.1-42.blaze\nsolarui-config\t1:5.05.1-31.blaze\npackage blaze-newpkg is not installed\n";
        let installed = parse_rpm_installed_map(rpm_out);
        let queried: HashSet<String> = ["solarui", "solarui-config", "blaze-newpkg"]
            .into_iter()
            .map(String::from)
            .collect();
        apply_installed_rpm_versions(&mut updates, &installed, &queried);
        assert_eq!(updates.len(), 4);
        assert_eq!(updates[0].current_version, "5.05.1-42.blaze");
        assert_eq!(updates[0].new_version, "5.06.1-1.blaze");
        assert_eq!(updates[1].current_version, "1:5.05.1-31.blaze");
        assert_eq!(updates[2].current_version, "Yeni paket");
        // Package in a timed-out/unqueried chunk must retain "Bilinmiyor", NOT falsely become "Yeni paket"
        assert_eq!(updates[3].current_version, "Bilinmiyor");
    }
}
