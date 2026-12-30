//! Сбор данных. Только читает настройки системы.
//! Единственная запись: запомненный путь к Arbuz в HKCU.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::mem::{size_of, zeroed};
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use serde::Deserialize;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Time::FileTimeToSystemTime;
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

#[derive(Clone, Copy, PartialEq)]
pub enum State { Info, Good, Warn }
use State::*;

pub struct Row { pub name: String, pub value: String, pub state: State }

pub struct Card {
    pub title: String,
    pub subtitle: String,
    pub icon: i32,
    pub color: u32, // ARGB
    pub rows: Vec<Row>,
}

impl Card {
    fn new(title: &str, subtitle: &str, icon: i32, color: u32) -> Self {
        Card { title: title.into(), subtitle: subtitle.into(), icon, color, rows: Vec::new() }
    }
    fn add(&mut self, name: impl Into<String>, value: impl Into<String>, state: State) {
        self.rows.push(Row { name: name.into(), value: value.into(), state });
    }
}

#[derive(Default)]
pub struct Data {
    pub cards: Vec<Card>,
    pub warnings: Vec<String>,
    pub arbuz_root: String, // пусто, если не найден
}

pub const VERSIONS: [&str; 2] = ["1.21.11", "1.21.4"];
const SETTINGS: &str = "Software\\InsideYourComputer";
const ATTR_DIR: u32 = FILE_ATTRIBUTE_DIRECTORY;
const ATTR_LINK: u32 = FILE_ATTRIBUTE_REPARSE_POINT;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

pub fn game_dir(root: &str, version: &str) -> String {
    let root = if root.is_empty() { "C:\\Arbuz" } else { root };
    format!("{root}\\versions\\{version}\\game")
}
pub fn log_dir(root: &str, version: &str) -> String {
    format!("{}\\logs", game_dir(root, version))
}

// ---------- чтение системы ----------
fn reg_str(root: HKEY, path: &str, name: &str) -> String {
    let (path, name) = (wide(path), wide(name));
    let mut buf = [0u16; 512];
    let mut size = size_of_val(&buf) as u32;
    let status = unsafe {
        RegGetValueW(root, path.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
                     null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    if status == ERROR_SUCCESS { from_wide(&buf) } else { String::new() }
}

fn reg_num(path: &str, name: &str) -> Option<u32> {
    let (path, name) = (wide(path), wide(name));
    let mut value = 0u32;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, path.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
                     null_mut(), (&mut value as *mut u32).cast(), &mut size)
    };
    (status == ERROR_SUCCESS).then_some(value)
}

fn load_apps() -> Vec<String> {
    let mut apps = Vec::new();
    let path = wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall");
    let display = wide("DisplayName");
    let places = [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, 0),
    ];
    for (root, view) in places {
        unsafe {
            let mut key: HKEY = null_mut();
            if RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ | view, &mut key) != ERROR_SUCCESS {
                continue;
            }
            let mut sub = [0u16; 256];
            for i in 0.. {
                let mut len = sub.len() as u32;
                if RegEnumKeyExW(key, i, sub.as_mut_ptr(), &mut len, null(), null_mut(), null_mut(), null_mut()) != ERROR_SUCCESS {
                    break;
                }
                let mut child: HKEY = null_mut();
                if RegOpenKeyExW(key, sub.as_ptr(), 0, KEY_READ | view, &mut child) != ERROR_SUCCESS {
                    continue;
                }
                let mut name = [0u16; 512];
                let mut size = size_of_val(&name) as u32;
                if RegGetValueW(child, null(), display.as_ptr(), RRF_RT_REG_SZ, null_mut(),
                                name.as_mut_ptr().cast(), &mut size) == ERROR_SUCCESS {
                    apps.push(from_wide(&name));
                }
                RegCloseKey(child);
            }
            RegCloseKey(key);
        }
    }
    apps
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1073741824.0)
}

// WSC: общее состояние защиты по данным Центра безопасности
fn wsc_healthy(provider: u32) -> Option<bool> {
    type Fun = unsafe extern "system" fn(u32, *mut i32) -> i32;
    unsafe {
        let lib = LoadLibraryW(wide("wscapi.dll").as_ptr());
        if lib.is_null() {
            return None;
        }
        let mut result = None;
        if let Some(f) = GetProcAddress(lib, c"WscGetSecurityProviderHealth".as_ptr().cast()) {
            let f: Fun = std::mem::transmute(f);
            let mut health = 0;
            if f(provider, &mut health) == S_OK {
                result = Some(health == 0);
            }
        }
        FreeLibrary(lib);
        result
    }
}

/// UTF-8, а если не вышло, то системная кодовая страница.
fn decode(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    use windows_sys::Win32::Globalization::*;
    unsafe {
        let len = bytes.len() as i32;
        let n = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, null_mut(), 0);
        if n <= 0 {
            return String::new();
        }
        let mut w = vec![0u16; n as usize];
        MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, w.as_mut_ptr(), n);
        String::from_utf16_lossy(&w)
    }
}

/// Читает не больше последних 4 МБ.
pub fn read_tail(path: &str) -> Option<Vec<u8>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut f = File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    if size > LIMIT {
        f.seek(SeekFrom::Start(size - LIMIT)).ok()?;
    }
    let mut out = Vec::new();
    f.take(LIMIT).read_to_end(&mut out).ok()?;
    Some(out)
}

fn find(hay: &[u8], needle: &str) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle.as_bytes())
}

// ---------- антивирусы (Центр безопасности Windows, только чтение) ----------
#[derive(Deserialize)]
#[serde(rename = "AntiVirusProduct", rename_all = "camelCase")]
struct AvProduct {
    display_name: String,
    product_state: u32,
}

fn query_antivirus() -> Option<Vec<(String, bool)>> {
    let com = wmi::COMLibrary::without_security().ok()?;
    let conn = wmi::WMIConnection::with_namespace_path("ROOT\\SecurityCenter2", com).ok()?;
    let list: Vec<AvProduct> = conn
        .raw_query("SELECT displayName, productState FROM AntiVirusProduct")
        .ok()?;
    Some(list.into_iter()
        .map(|p| (p.display_name, (p.product_state >> 12) & 0xF == 1))
        .collect())
}

// ---------- Java (файлы только читаются, ничего не запускается) ----------
struct Java { home: String, version: String }

fn is_file(p: &str) -> bool { Path::new(p).is_file() }
fn is_dir(p: &str) -> bool { Path::new(p).is_dir() }
fn env(name: &str) -> String {
    std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default()
}

fn file_version(path: &str) -> Option<String> {
    let path = wide(path);
    let root = wide("\\");
    unsafe {
        let mut handle = 0;
        let size = GetFileVersionInfoSizeW(path.as_ptr(), &mut handle);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let mut info: *mut c_void = null_mut();
        let mut len = 0;
        if VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) == 0 || info.is_null() {
            return None;
        }
        let info = std::ptr::read_unaligned(info as *const VS_FIXEDFILEINFO);
        Some(format!("{}.{}", info.dwFileVersionMS >> 16, info.dwFileVersionMS & 0xFFFF))
    }
}

fn add_java(found: &mut Vec<Java>, home: &str) {
    let home = home.trim_end_matches(['\\', '"']);
    let home = home.strip_prefix('"').unwrap_or(home);
    let exe = format!("{home}\\bin\\java.exe");
    if home.is_empty() || !is_file(&exe) {
        return;
    }
    if found.iter().any(|j| j.home.to_lowercase() == home.to_lowercase()) {
        return;
    }
    let mut version = String::new();
    if let Some(text) = read_tail(&format!("{home}\\release")) {
        if let Some(p) = find(&text, "JAVA_VERSION=\"") {
            let rest = &text[p + 14..];
            let end = rest.iter().position(|&c| c == b'"').unwrap_or(rest.len());
            version = decode(&rest[..end]);
        }
    }
    if version.is_empty() {
        version = file_version(&exe).unwrap_or_default(); // версия из свойств java.exe
    }
    found.push(Java { home: home.to_string(), version });
}

fn scan_java(found: &mut Vec<Java>, dir: &str, depth: u32) {
    add_java(found, dir);
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(format!("{dir}\\")) else { return };
    for e in entries.flatten() {
        let Ok(m) = e.metadata() else { continue };
        let a = m.file_attributes();
        if a & ATTR_DIR == 0 || a & ATTR_LINK != 0 {
            continue;
        }
        scan_java(found, &format!("{dir}\\{}", e.file_name().to_string_lossy()), depth - 1);
    }
}

fn find_java(arbuz: &str) -> Vec<Java> {
    let mut found = Vec::new();
    add_java(&mut found, &env("JAVA_HOME"));
    for p in env("PATH").split(';') {
        let p = p.trim_end_matches(['\\', '"']);
        if p.len() > 4 && p.to_ascii_lowercase().ends_with("\\bin") {
            add_java(&mut found, &p[..p.len() - 4]);
        }
    }
    let mut programs = env("ProgramW6432");
    if programs.is_empty() {
        programs = env("ProgramFiles");
    }
    for root in [programs, env("ProgramFiles(x86)")] {
        if root.is_empty() {
            continue;
        }
        for vendor in ["Java", "Eclipse Adoptium", "Microsoft", "Zulu", "BellSoft", "Amazon Corretto"] {
            scan_java(&mut found, &format!("{root}\\{vendor}"), 1);
        }
    }
    if !arbuz.is_empty() {
        scan_java(&mut found, arbuz, 4);
    }
    let appdata = env("APPDATA");
    if !appdata.is_empty() {
        scan_java(&mut found, &format!("{appdata}\\.minecraft\\runtime"), 4);
    }
    found
}

// ---------- Minecraft ----------
pub struct FileInfo { pub name: String, pub size: u64, pub time: u64 }

pub fn list_files(dir: &str) -> Vec<FileInfo> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            (m.file_attributes() & ATTR_DIR == 0).then(|| FileInfo {
                name: e.file_name().to_string_lossy().into_owned(),
                size: m.file_size(),
                time: m.last_write_time(),
            })
        })
        .collect()
}

pub fn newest_crash(game: &str) -> (usize, Option<FileInfo>) {
    let mut files = list_files(&format!("{game}\\crash-reports"));
    files.retain(|f| f.name.to_ascii_lowercase().ends_with(".txt"));
    (files.len(), files.into_iter().max_by_key(|f| f.time))
}

fn when(time: u64) -> String {
    let ft = FILETIME { dwLowDateTime: time as u32, dwHighDateTime: (time >> 32) as u32 };
    unsafe {
        let mut local: FILETIME = zeroed();
        let mut t: SYSTEMTIME = zeroed();
        FileTimeToLocalFileTime(&ft, &mut local);
        FileTimeToSystemTime(&local, &mut t);
        format!("{:02}.{:02}.{} {:02}:{:02}", t.wDay, t.wMonth, t.wYear, t.wHour, t.wMinute)
    }
}

fn minecraft(version: &str, root: &str, warnings: &mut Vec<String>) -> Card {
    let name = format!("Minecraft {version}");
    let subtitle = if root.is_empty() { "Arbuz folder not found" } else { root };
    let mut c = Card::new(&name, subtitle, 5, 0xFFF0A05A);
    let dir = log_dir(root, version);
    let has_logs = is_dir(&dir);
    c.add("Log folder", if has_logs { "Found" } else { "Not found" }, if has_logs { Good } else { Warn });
    if !has_logs && !root.is_empty() {
        warnings.push(format!("{name}: folder is missing: {dir}"));
    }

    let files = list_files(&dir);
    let bytes: u64 = files.iter().map(|f| f.size).sum();
    c.add("Log files", format!("{} ({:.1} MB)", files.len(), bytes as f64 / 1048576.0), Info);

    let (mut errors, mut warns) = (0, 0);
    let (mut oom, mut gpu, mut mods) = (false, false, false);
    let mut last_error = String::from("None");
    let mut written = String::from("No latest.log");
    let mut loader = "Unknown";
    let latest = format!("{dir}\\latest.log");
    if let (Ok(meta), Some(log)) = (fs::metadata(&latest), read_tail(&latest)) {
        written = when(meta.last_write_time());
        for line in log.split(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let has = |x: &str| find(line, x).is_some();
            // чат и токены не разбираем и не показываем
            if has("[CHAT]") || has("oken") {
                continue;
            }
            if has("Loading Minecraft") && has("Fabric Loader") { loader = "Fabric"; }
            if has("ModLauncher") { loader = "Forge / NeoForge"; }
            if has("OutOfMemoryError") { oom = true; }
            if has("GLFW error") || has("Pixel format not accelerated") { gpu = true; }
            if has("Incompatible mod") || has("ModResolutionException") { mods = true; }
            if has("/WARN]") { warns += 1; }
            if has("/ERROR]") || has("/FATAL]") {
                errors += 1;
                let message = find(line, "]: ").map_or(line, |p| &line[p + 3..]);
                let text: String = decode(message).chars().take(300).collect();
                if !text.is_empty() {
                    last_error = text;
                }
            }
        }
    }
    c.add("Last run", written, Info);
    c.add("Loader", loader, Info);
    c.add("Errors / warnings", format!("{errors} / {warns}"), if errors > 0 { Warn } else { Good });
    c.add("Last error", last_error, if errors > 0 { Warn } else { Info });

    let game = game_dir(root, version);
    let (crashes, newest) = newest_crash(&game);
    c.add("Crash reports", crashes.to_string(), if crashes == 0 { Good } else { Warn });
    let mut date = String::from("—");
    let mut reason = String::from("—");
    if let Some(newest) = newest {
        date = when(newest.time);
        if let Some(text) = read_tail(&format!("{game}\\crash-reports\\{}", newest.name)) {
            if let Some(p) = find(&text, "Description: ") {
                let rest = &text[p + 13..];
                let end = rest.iter().position(|&c| c == b'\r' || c == b'\n').unwrap_or(rest.len());
                reason = decode(&rest[..end.min(300)]);
            }
            if find(&text, "OutOfMemoryError").is_some() {
                oom = true;
            }
        }
        warnings.push(format!("{name}: crash report from {date} ({reason})"));
    }
    c.add("Last crash", date, Info);
    c.add("Reason", reason, if crashes == 0 { Info } else { Warn });

    if oom { warnings.push(format!("{name}: out of memory, give the game more in the launcher")); }
    if gpu { warnings.push(format!("{name}: graphics error, update your GPU driver")); }
    if mods { warnings.push(format!("{name}: mod conflict")); }
    c
}

// ---------- поиск папки Arbuz ----------
/// Подходит папка с versions\<нужная версия>\game, как бы она ни называлась.
pub fn is_arbuz(root: &str) -> bool {
    VERSIONS.iter().any(|v| is_dir(&format!("{root}\\versions\\{v}\\game")))
}

pub fn save_root(root: &str) {
    let (key, name, value) = (wide(SETTINGS), wide("ArbuzFolder"), wide(root));
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ,
                        value.as_ptr().cast(), (value.len() * 2) as u32);
    }
}

/// Сначала запомненный путь и C:\Arbuz, затем обход локальных дисков по уровням.
fn find_arbuz() -> Option<String> {
    let saved = reg_str(HKEY_CURRENT_USER, SETTINGS, "ArbuzFolder");
    if !saved.is_empty() && is_arbuz(&saved) {
        return Some(saved);
    }
    if is_arbuz("C:\\Arbuz") {
        return Some("C:\\Arbuz".into());
    }
    let mask = unsafe { GetLogicalDrives() };
    let mut level: Vec<String> = (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:", (b'A' + i) as char))
        .filter(|d| unsafe { GetDriveTypeW(wide(&format!("{d}\\")).as_ptr()) } == DRIVE_FIXED)
        .collect();
    let start = std::time::Instant::now();
    for _ in 0..7 {
        if level.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for dir in &level {
            if start.elapsed().as_secs() >= 30 {
                return None;
            }
            let Ok(entries) = fs::read_dir(format!("{dir}\\")) else { continue };
            for e in entries.flatten() {
                let Ok(m) = e.metadata() else { continue };
                let a = m.file_attributes();
                if a & ATTR_DIR == 0 || a & ATTR_LINK != 0 {
                    continue;
                }
                let n = e.file_name().to_string_lossy().into_owned();
                if ["Windows", "$Recycle.Bin", "System Volume Information", "node_modules"]
                    .iter()
                    .any(|skip| n.eq_ignore_ascii_case(skip))
                {
                    continue;
                }
                if n.eq_ignore_ascii_case("versions") && is_arbuz(dir) {
                    return Some(dir.clone());
                }
                next.push(format!("{dir}\\{n}"));
            }
        }
        level = next;
    }
    None
}

// ---------- сбор всех данных ----------
fn computer(warnings: &mut Vec<String>) -> Card {
    const NT: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let lm = |p: &str, n: &str| {
        let v = reg_str(HKEY_LOCAL_MACHINE, p, n);
        if v.is_empty() { "Unknown".to_string() } else { v }
    };
    let mut pc = Card::new("Computer", "Hardware and system", 0, 0xFF5AA0FF);
    unsafe {
        let mut si: SYSTEM_INFO = zeroed();
        GetNativeSystemInfo(&mut si);

        let item = size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        let mut len = 0u32;
        GetLogicalProcessorInformation(null_mut(), &mut len);
        let mut info: Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> =
            (0..len as usize / item + 1).map(|_| zeroed()).collect();
        let mut cores = 0;
        if GetLogicalProcessorInformation(info.as_mut_ptr(), &mut len) != 0 {
            cores = info.iter().take(len as usize / item)
                .filter(|i| i.Relationship == RelationProcessorCore)
                .count();
        }

        let mut dd: DISPLAY_DEVICEW = zeroed();
        dd.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        let mut gpus = String::new();
        let mut i = 0;
        while EnumDisplayDevicesW(null(), i, &mut dd, 0) != 0 {
            i += 1;
            let device = from_wide(&dd.DeviceString);
            if dd.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER == 0 && !gpus.contains(&device) {
                if !gpus.is_empty() {
                    gpus.push_str(", ");
                }
                gpus.push_str(&device);
            }
        }

        let mut mem: MEMORYSTATUSEX = zeroed();
        mem.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut mem);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        GetDiskFreeSpaceExW(wide("C:\\").as_ptr(), &mut avail, &mut total, &mut free);
        let low_disk = total > 0 && avail < total / 10;

        let build: u32 = lm(NT, "CurrentBuild").parse().unwrap_or(0);
        let mut product = lm(NT, "ProductName");
        if build >= 22000 {
            product = product.replacen("Windows 10", "Windows 11", 1);
        }
        let mut dm: DEVMODEW = zeroed();
        dm.dmSize = size_of::<DEVMODEW>() as u16;
        let mut screen = String::from("Unknown");
        if EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
            screen = format!("{} × {}, {} Hz", dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency);
        }

        pc.add("Processor", lm("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "ProcessorNameString"), Info);
        pc.add("Cores / threads", format!("{cores} / {}", si.dwNumberOfProcessors), Info);
        pc.add("Graphics card", if gpus.is_empty() { "Unknown".into() } else { gpus }, Info);
        pc.add("Memory", format!("{}, used {}%", gb(mem.ullTotalPhys), mem.dwMemoryLoad),
               if mem.dwMemoryLoad > 85 { Warn } else { Info });
        pc.add("Drive C:", format!("{} free", gb(avail)), if low_disk { Warn } else { Info });
        pc.add("System", format!("{product} {}", reg_str(HKEY_LOCAL_MACHINE, NT, "DisplayVersion")), Info);
        pc.add("Motherboard", lm("HARDWARE\\DESCRIPTION\\System\\BIOS", "BaseBoardProduct"), Info);
        pc.add("Display", screen, Info);

        if mem.ullTotalPhys < 7 * 1073741824 {
            warnings.push(format!("Low RAM: {}", gb(mem.ullTotalPhys)));
        }
        if mem.dwMemoryLoad > 85 {
            warnings.push("Over 85% of memory is in use, close some programs".into());
        }
        if low_disk {
            warnings.push("Low space on drive C:".into());
        }
    }
    pc
}

pub fn collect() -> Data {
    let mut warnings = Vec::new();
    let apps = load_apps();
    let root = find_arbuz().unwrap_or_default();
    if root.is_empty() {
        warnings.push("Arbuz folder was not found on your drives, press \"Choose folder\"".to_string());
    } else {
        save_root(&root);
    }

    // 1. компьютер
    let pc = computer(&mut warnings);

    // 2. защита (без предупреждений внизу)
    let av_result = query_antivirus();
    let known = av_result.is_some();
    let av = av_result.unwrap_or_default();
    let mut protect = Card::new("Security", "What is currently on", 1, 0xFF46CD96);
    for (name, on) in &av {
        protect.add(name.clone(), if *on { "On" } else { "Off" }, if *on { Good } else { Info });
    }
    if av.is_empty() {
        protect.add("Antivirus", if known { "None registered" } else { "Unknown" }, Info);
    }
    let mut flag = |label: &str, v: Option<bool>| {
        let (text, state) = match v {
            Some(true) => ("On", Good),
            Some(false) => ("Off", Info),
            None => ("Unknown", Info),
        };
        protect.add(label, text, state);
    };
    flag("Firewall", wsc_healthy(1));
    flag("UAC", reg_num("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System", "EnableLUA").map(|v| v != 0));
    flag("SmartScreen", Some(reg_str(HKEY_LOCAL_MACHINE,
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer", "SmartScreenEnabled") != "Off"));

    // 3. Java
    let javas = find_java(&root);
    let mut java = Card::new("Java", "Installed versions", 2, 0xFFF06478);
    java.add("Copies found", javas.len().to_string(), if javas.is_empty() { Warn } else { Good });
    let (mut modern, mut unknown) = (false, false);
    for j in &javas {
        let v = j.version.strip_prefix("1.").unwrap_or(&j.version);
        let major: u32 = v.split(|c: char| !c.is_ascii_digit()).next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        modern |= major >= 21;
        unknown |= major == 0;
    }
    for j in javas.iter().take(6) {
        let v = if j.version.is_empty() { "?" } else { &j.version };
        java.add(format!("Java {v}"), j.home.clone(), Info);
    }
    if javas.len() > 6 {
        java.add("More", (javas.len() - 6).to_string(), Info);
    }
    if javas.is_empty() {
        warnings.push("Java not found: Minecraft 1.21 needs Java 21".into());
    } else if !modern && !unknown {
        warnings.push("No Java 21 or newer, Minecraft 1.21 needs it".into());
    }

    // 4. какие антивирусы есть, а каких нет
    let mut list = Card::new("Antivirus", "Which are installed", 3, 0xFFB46EFF);
    for n in ["Defender", "Avast", "AVG", "Kaspersky", "ESET", "Dr.Web", "Norton", "Bitdefender", "McAfee", "Malwarebytes"] {
        let mut have = av.iter().any(|(name, _)| name.contains(n)) || apps.iter().any(|x| x.contains(n));
        if n == "Defender" {
            have |= is_file(&format!("{}\\Windows Defender\\MsMpEng.exe", env("ProgramFiles")));
        }
        list.add(n, if have { "Yes" } else { "No" }, if have { Good } else { Info });
    }

    // недостающие компоненты
    for (ver, arch) in [("12.0", "x64"), ("14.0", "x64"), ("14.0", "x86")] {
        let have = ["SOFTWARE\\", "SOFTWARE\\WOW6432Node\\"].iter().any(|r| {
            reg_num(&format!("{r}Microsoft\\VisualStudio\\{ver}\\VC\\Runtimes\\{arch}"), "Installed") == Some(1)
        });
        if !have {
            let years = if ver == "12.0" { "2013" } else { "2015-2022" };
            warnings.push(format!("Visual C++ is not installed: {years} {arch}"));
        }
    }

    let first = minecraft(VERSIONS[0], &root, &mut warnings);
    let second = minecraft(VERSIONS[1], &root, &mut warnings);
    Data { cards: vec![pc, protect, java, list, first, second], warnings, arbuz_root: root }
}
