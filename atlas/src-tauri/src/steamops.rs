//! Installing and uninstalling Steam games straight from Atlas, without Steam's own dialogs.
//!
//! Install: Atlas writes the game's app manifest (marked "needs downloading") in the library you
//! picked and restarts Steam in the background. Steam reads it on start and downloads the game.
//! Uninstall: Steam is closed, that game's files are removed from its library, Steam starts again.
//! Steam is never touched while a game is running.

use crate::{optimize, steam};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// (free bytes, total bytes, volume label) of the drive a folder is on.
fn drive_info(p: &Path) -> (u64, u64, String) {
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeInformationW};
    let root: String = p.to_string_lossy().chars().take(3).collect(); // "E:\"
    let w = wide(&p.to_string_lossy());
    let (mut free, mut total) = (0u64, 0u64);
    let mut label = [0u16; 128];
    unsafe {
        GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, std::ptr::null_mut());
        let r = wide(&root);
        GetVolumeInformationW(r.as_ptr(), label.as_mut_ptr(), label.len() as u32, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0);
    }
    let n = label.iter().position(|&c| c == 0).unwrap_or(0);
    (free, total, String::from_utf16_lossy(&label[..n]))
}

fn manifest_in(lib: &Path, id: u32) -> PathBuf {
    lib.join("steamapps").join(format!("appmanifest_{id}.acf"))
}

/// Where a game is installed: (library, manifest path, install folder name).
fn find_installed(id: u32) -> Option<(PathBuf, PathBuf, String)> {
    for lib in steam::library_paths() {
        let m = manifest_in(&lib, id);
        if let Some(root) = steam::read_vdf(&m) {
            let dir = root.get("AppState").and_then(|s| s.get_str("installdir")).unwrap_or("").to_string();
            return Some((lib, m, dir));
        }
    }
    None
}

/// A folder name from a manifest must be a plain name: never a path or "..".
fn safe_dir(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n != "." && n != ".." && !n.contains(['\\', '/', ':'])
}

fn start_steam() {
    if let Some(sp) = steam::steam_path() {
        let _ = std::process::Command::new(sp.join("steam.exe")).arg("-silent").spawn();
    }
}

/// Closes Steam if it's open, runs `work`, then starts Steam again in the background.
fn with_steam_closed<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    if optimize::steam_running() && !optimize::close_steam() {
        return Err("Steam didn't close in time. Try again in a moment.".into());
    }
    let out = work();
    start_steam();
    Ok(out)
}

fn busy() -> Option<String> {
    steam::running_app().map(|_| "A game is running. Close it first: Atlas restarts Steam to do this.".to_string())
}

/// Libraries you can install to (with free space) and the game's size, for Atlas' install window.
pub fn install_info(id: u32) -> Value {
    let meta = steam::install_meta(id);
    let libs: Vec<Value> = steam::library_paths()
        .iter()
        .map(|lib| {
            let (free, total, label) = drive_info(lib);
            let drive: String = lib.to_string_lossy().chars().take(2).collect::<String>().to_uppercase();
            json!({ "path": lib, "drive": drive, "label": if label.is_empty() { "Local Disk".to_string() } else { label }, "free": free, "total": total })
        })
        .collect();
    json!({
        "libraries": libs,
        "size": meta.as_ref().and_then(|m| m.2),
        "canDirect": meta.as_ref().and_then(|m| m.1.as_ref()).map(|d| safe_dir(d)).unwrap_or(false) && steam::my_steamid().is_some(),
        "installed": find_installed(id).is_some(),
        "busy": busy(),
    })
}

/// Writes the manifest in `lib` and restarts Steam so it downloads the game.
pub fn install(id: u32, lib: &str) -> Result<(), String> {
    if let Some(b) = busy() {
        return Err(b);
    }
    let lib = steam::library_paths()
        .into_iter()
        .find(|l| l.to_string_lossy().eq_ignore_ascii_case(lib.trim_end_matches(['\\', '/'])))
        .ok_or("That folder isn't one of your Steam libraries.")?;
    if find_installed(id).is_some() {
        return Err("This game is already installed.".into());
    }
    let (name, dir, _) = steam::install_meta(id).ok_or("Steam doesn't have this game's details yet.")?;
    let dir = dir.filter(|d| safe_dir(d)).ok_or("Steam doesn't have this game's install folder yet.")?;
    let owner = steam::my_steamid().ok_or("Couldn't find your Steam account on this PC.")?;
    let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let text = format!(
        "\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"Universe\"\t\t\"1\"\n\t\"name\"\t\t\"{}\"\n\t\"StateFlags\"\t\t\"1026\"\n\t\"installdir\"\t\t\"{}\"\n\t\"LastUpdated\"\t\t\"0\"\n\t\"SizeOnDisk\"\t\t\"0\"\n\t\"buildid\"\t\t\"0\"\n\t\"LastOwner\"\t\t\"{owner}\"\n\t\"BytesToDownload\"\t\t\"0\"\n\t\"BytesDownloaded\"\t\t\"0\"\n\t\"AutoUpdateBehavior\"\t\t\"0\"\n\t\"AllowOtherDownloadsWhileRunning\"\t\t\"0\"\n\t\"ScheduledAutoUpdate\"\t\t\"0\"\n\t\"InstalledDepots\"\n\t{{\n\t}}\n\t\"UserConfig\"\n\t{{\n\t}}\n}}\n",
        q(&name),
        q(&dir)
    );
    let m = manifest_in(&lib, id);
    fs::create_dir_all(m.parent().unwrap()).map_err(|e| e.to_string())?;
    with_steam_closed(|| fs::write(&m, &text)).and_then(|r| r.map_err(|e| format!("Couldn't write to that library: {e}")))
}

/// Steam adds these to a manifest as soon as it takes it over; Atlas' own manifest has none of them.
fn steam_took_it(m: &Path) -> bool {
    steam::read_vdf(m)
        .and_then(|r| r.get("AppState").map(|s| ["LauncherPath", "DownloadType", "StagingSize", "TargetBuildID"].iter().any(|k| s.get_str(k).is_some())))
        .unwrap_or(false)
}

/// Where a new install stands: "missing", "waiting" (Steam hasn't read it yet), "queued" (Steam
/// has it, maybe behind other downloads) or "installed".
pub fn install_state(id: u32) -> &'static str {
    let Some((_, m, _)) = find_installed(id) else { return "missing" };
    let flags: u64 = steam::read_vdf(&m)
        .and_then(|r| r.get("AppState").and_then(|s| s.get_str("StateFlags")).and_then(|s| s.parse().ok()))
        .unwrap_or(0);
    if flags & 4 != 0 {
        "installed"
    } else if steam_took_it(&m) {
        "queued"
    } else {
        "waiting"
    }
}

/// Steam never picked up the manifest: remove it (only if Steam really never touched it).
pub fn install_cancel(id: u32) -> bool {
    let Some((lib, m, _)) = find_installed(id) else { return true };
    if !steam_took_it(&m) && !lib.join("steamapps").join("downloading").join(id.to_string()).exists() {
        return fs::remove_file(&m).is_ok();
    }
    false
}

/// What uninstalling frees, for Atlas' confirm window.
pub fn uninstall_info(id: u32) -> Value {
    match find_installed(id) {
        Some((lib, _, dir)) if safe_dir(&dir) => {
            let game = lib.join("steamapps").join("common").join(&dir);
            json!({ "found": true, "dir": game, "drive": lib.to_string_lossy().chars().take(2).collect::<String>().to_uppercase(), "size": steam::folder_size(&game), "busy": busy() })
        }
        _ => json!({ "found": false }),
    }
}

/// Removes the game (folder, manifest, shader cache, Workshop items) with Steam closed.
pub fn uninstall(id: u32) -> Result<Value, String> {
    if let Some(b) = busy() {
        return Err(b);
    }
    let (lib, manifest, dir) = find_installed(id).ok_or("This game isn't installed.")?;
    if !safe_dir(&dir) {
        return Err("Atlas couldn't read this game's install folder, so nothing was deleted.".into());
    }
    let apps = lib.join("steamapps");
    let ids = id.to_string();
    let targets = [
        apps.join("common").join(&dir),
        apps.join("shadercache").join(&ids),
        apps.join("workshop").join("content").join(&ids),
        apps.join("workshop").join(format!("appworkshop_{ids}.acf")),
        apps.join("downloading").join(&ids),
        manifest,
    ];
    let left = with_steam_closed(|| {
        let mut left = Vec::new();
        for t in &targets {
            // every target lives inside this library's steamapps folder
            if !t.starts_with(&apps) || !t.exists() {
                continue;
            }
            let mut ok = false;
            for _ in 0..3 {
                ok = if t.is_dir() { fs::remove_dir_all(t).is_ok() } else { fs::remove_file(t).is_ok() };
                if ok {
                    break;
                }
                std::thread::sleep(Duration::from_millis(700));
            }
            if !ok {
                left.push(t.to_string_lossy().into_owned());
            }
        }
        left
    })?;
    Ok(json!({ "left": left }))
}
