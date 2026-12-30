//! PC Check: диагностика Windows. Только читает настройки, ничего не отправляет.
#![windows_subsystem = "windows"]

mod collect;
mod draw;

use std::cell::RefCell;
use std::fs;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipDisposeImage, GdipLoadImageFromFile, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpImage,
};
use windows_sys::Win32::System::Com::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use collect::*;
use draw::{Rect, Surface, BUTTONS};

pub const HEAD: f32 = 122.0;
const GITHUB_URL: &str = "https://github.com"; // впишите адрес своего репозитория
const TITLE: &str = "Inside your computer";
const TIMER_SCROLL: usize = 1;
const TIMER_FLASH: usize = 2;

/// Кнопка, на которой сейчас сообщение.
pub struct Flash { pub id: i32, pub text: &'static str, pub error: bool, pub start: u64 }

pub struct App {
    pub data: Data, // то, что сейчас на экране
    pub hover: i32,
    pub scale: f32,
    pub font: &'static str,
    pub notice: String,
    pub flash: Option<Flash>,
    pub maximized: bool,
    pub content_dirty: bool,
    pub content_h: i32,
    loading: bool,
    pub scroll_pos: f32,
    scroll_target: i32,
    pub button_rect: [Rect; BUTTONS.len()],
    pub github_rect: Rect,
    pub control_rect: [Rect; 3],
    pub copy_rect: [Rect; 4], // в координатах области карточек
    pub github_image: *mut GpImage, // github.png рядом с программой
    pub page: Surface,
    pub frame: Surface,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Короткий доступ к состоянию. Внутри нельзя вызывать то, что шлёт окну сообщения
/// (диалоги, ShowWindow, ShellExecute), иначе RefCell займётся дважды.
fn with<R>(f: impl FnOnce(&mut App) -> R) -> R {
    APP.with(|a| f(a.borrow_mut().as_mut().expect("app is not ready")))
}

fn redraw(wnd: HWND) {
    unsafe { InvalidateRect(wnd, null(), 0) };
}

fn set_notice(text: &str) {
    with(|a| a.notice = text.to_string());
}

fn report(app: &App) -> String {
    let mut s = format!("{TITLE}\r\n\r\n");
    for c in &app.data.cards {
        s += &format!("== {} ==\r\n", c.title);
        for r in &c.rows {
            s += &format!("{}: {}\r\n", r.name, r.value);
        }
        s += "\r\n";
    }
    s += "== Warnings ==\r\n";
    for w in &app.data.warnings {
        s += w;
        s += "\r\n";
    }
    if app.data.warnings.is_empty() {
        s += "No\r\n";
    }
    s
}

// ---------- буфер обмена ----------
fn set_clipboard(wnd: HWND, format: u16, bytes: &[u8]) -> bool {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if mem.is_null() {
            return false;
        }
        let target = GlobalLock(mem);
        if target.is_null() {
            GlobalFree(mem);
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
        GlobalUnlock(mem);
        let mut ok = false;
        if OpenClipboard(wnd) != 0 {
            EmptyClipboard();
            ok = !SetClipboardData(format as u32, mem).is_null();
            CloseClipboard();
        }
        if !ok {
            GlobalFree(mem);
        }
        ok
    }
}

fn utf16_bytes(s: &[u16]) -> Vec<u8> {
    s.iter().flat_map(|c| c.to_le_bytes()).collect()
}

/// Кладёт сам файл в буфер обмена: его можно вставить в чат через Ctrl+V.
fn clipboard_file(wnd: HWND, path: &str) -> bool {
    let header = size_of::<DROPFILES>();
    let mut bytes = vec![0u8; header];
    unsafe {
        let mut drop: DROPFILES = zeroed();
        drop.pFiles = header as u32;
        drop.fWide = 1;
        std::ptr::write_unaligned(bytes.as_mut_ptr().cast::<DROPFILES>(), drop);
    }
    let mut list = wide(path);
    list.push(0); // список файлов заканчивается двумя нулями
    bytes.extend(utf16_bytes(&list));
    set_clipboard(wnd, CF_HDROP, &bytes)
}

// ---------- копирование файла лога / краш-репорта ----------
/// Убирает токены, чат, пароли и имя пользователя Windows.
fn sanitize(text: &[u8]) -> Vec<u8> {
    const KEYS: [&str; 7] = ["token", "session id", "[chat]", "/login", "/register", "password", "--uuid"];
    let find = |hay: &[u8], from: usize, needle: &str| {
        hay.get(from..)?.windows(needle.len()).position(|w| w == needle.as_bytes()).map(|p| p + from)
    };
    let slash = |c: u8| c == b'\\' || c == b'/';
    let mut out = Vec::new();
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    for line in text.split(|&c| c == b'\n') {
        let mut l = line.strip_suffix(b"\r").unwrap_or(line).to_vec();
        let mut low = l.to_ascii_lowercase();
        if KEYS.iter().any(|k| find(&low, 0, k).is_some()) {
            out.extend_from_slice(b"[line removed for privacy]\r\n");
            continue;
        }
        let mut p = 0;
        while let Some(at) = find(&low, p, "users") {
            p = at + 5;
            let mut a = p;
            if a >= l.len() || !slash(l[a]) {
                continue;
            }
            while a < l.len() && slash(l[a]) {
                a += 1;
            }
            let b = l[a..].iter().position(|&c| slash(c)).map_or(l.len(), |i| a + i);
            l.splice(a..b, *b"user");
            low.splice(a..b, *b"user");
        }
        out.extend(l);
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn flash(wnd: HWND, id: i32, text: &'static str, error: bool) {
    with(|a| {
        a.flash = Some(Flash { id, text, error, start: unsafe { GetTickCount64() } });
        a.content_dirty = true;
    });
    unsafe { SetTimer(wnd, TIMER_FLASH, 50, None) };
}

fn copy_log(wnd: HWND, n: usize) {
    let version = VERSIONS[n / 2];
    let crash = n % 2 == 1;
    let id = 30 + n as i32;
    let root = with(|a| a.data.arbuz_root.clone());
    let source = if crash {
        let game = game_dir(&root, version);
        newest_crash(&game).1.map(|f| format!("{game}\\crash-reports\\{}", f.name))
    } else {
        Some(format!("{}\\latest.log", log_dir(&root, version)))
    };
    let Some(text) = source.and_then(|s| read_tail(&s)) else {
        flash(wnd, id, "No file", true);
        return;
    };
    let folder = std::env::temp_dir().join("InsideYourComputer");
    let _ = fs::create_dir_all(&folder);
    let target = folder.join(format!("minecraft-{version}{}", if crash { "-crash.txt" } else { "-log.txt" }));
    let ok = fs::write(&target, sanitize(&text)).is_ok() && clipboard_file(wnd, &target.to_string_lossy());
    flash(wnd, id, if ok { "Copied" } else { "Failed" }, !ok);
    set_notice(if ok { "File copied, press Ctrl+V in a chat" } else { "Could not copy the file" });
}

fn copy_report(wnd: HWND) {
    let text = wide(&with(|a| report(a)));
    if set_clipboard(wnd, CF_UNICODETEXT, &utf16_bytes(&text)) {
        set_notice("Report copied");
    }
}

fn save_report(wnd: HWND) {
    let mut path = [0u16; 260];
    for (d, s) in path.iter_mut().zip("pc_report.txt".encode_utf16()) {
        *d = s;
    }
    let filter = wide("Text file\0*.txt\0");
    let ext = wide("txt");
    let chosen = unsafe {
        let mut o: OPENFILENAMEW = zeroed();
        o.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        o.hwndOwner = wnd;
        o.lpstrFile = path.as_mut_ptr();
        o.nMaxFile = path.len() as u32;
        o.lpstrFilter = filter.as_ptr();
        o.lpstrDefExt = ext.as_ptr();
        o.Flags = OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR;
        GetSaveFileNameW(&mut o) != 0
    };
    if !chosen {
        return;
    }
    let text: Vec<u16> = std::iter::once(0xFEFF)
        .chain(with(|a| report(a)).encode_utf16())
        .collect();
    let ok = fs::write(from_wide(&path), utf16_bytes(&text)).is_ok();
    set_notice(if ok { "Report saved" } else { "Could not save the file" });
}

// ---------- ручной выбор папки ----------
fn choose_folder(wnd: HWND) -> bool {
    let title = wide("Select your Arbuz folder (the one that contains \"versions\")");
    let mut path = [0u16; 260];
    unsafe {
        let mut info: BROWSEINFOW = zeroed();
        info.hwndOwner = wnd;
        info.lpszTitle = title.as_ptr();
        info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON;
        let item = SHBrowseForFolderW(&info);
        if item.is_null() {
            return false;
        }
        let got = SHGetPathFromIDListW(item, path.as_mut_ptr()) != 0;
        CoTaskMemFree(item as _);
        if !got {
            path[0] = 0;
        }
    }
    // можно выбрать и вложенную папку (versions, 1.21.4, game, logs): поднимаемся вверх
    let mut p = from_wide(&path);
    for _ in 0..5 {
        p.truncate(p.trim_end_matches('\\').len());
        if p.is_empty() {
            break;
        }
        if is_arbuz(&p) {
            save_root(&p);
            return true;
        }
        let cut = p.rfind('\\').unwrap_or(0);
        p.truncate(cut);
    }
    let message = wide("This folder has no versions\\1.21.11\\game or versions\\1.21.4\\game inside.");
    unsafe { MessageBoxW(wnd, message.as_ptr(), wide(TITLE).as_ptr(), MB_ICONWARNING) };
    false
}

// ---------- сбор данных в отдельном потоке, окно не зависает ----------
fn start_collect(wnd: HWND) {
    let busy = with(|a| {
        let busy = a.loading;
        if !busy {
            a.loading = true;
            a.notice = "Searching and refreshing...".into();
        }
        busy
    });
    if busy {
        return;
    }
    let target = wnd as usize;
    let spawned = std::thread::Builder::new().spawn(move || {
        unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
        let data = Box::into_raw(Box::new(collect()));
        unsafe {
            if PostMessageW(target as HWND, WM_APP, 0, data as LPARAM) == 0 {
                drop(Box::from_raw(data));
            }
            CoUninitialize();
        }
    });
    if spawned.is_err() {
        with(|a| {
            a.loading = false;
            a.notice = "Could not refresh".into();
        });
    }
}

// ---------- окно ----------
fn clamp_scroll(wnd: HWND, app: &mut App) {
    let mut rc: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(wnd, &mut rc) };
    let limit = (app.content_h - (rc.bottom as f32 / app.scale - HEAD) as i32).max(0);
    app.scroll_target = app.scroll_target.clamp(0, limit);
    app.scroll_pos = app.scroll_pos.clamp(0.0, limit as f32);
}

/// 0..5 верхние кнопки, 10 GitHub, 20..22 кнопки окна, 30..33 копирование файлов.
fn hit_point(app: &App, x: f32, y: f32) -> i32 {
    if let Some(i) = app.control_rect.iter().position(|r| r.contains(x, y)) {
        return 20 + i as i32;
    }
    if let Some(i) = app.button_rect.iter().position(|r| r.contains(x, y)) {
        return i as i32;
    }
    if app.github_rect.contains(x, y) {
        return 10;
    }
    if y >= HEAD {
        if let Some(i) = app.copy_rect.iter().position(|r| r.contains(x, y - HEAD + app.scroll_pos)) {
            return 30 + i as i32;
        }
    }
    -1
}

fn x_of(l: LPARAM) -> i32 { (l & 0xFFFF) as i16 as i32 }
fn y_of(l: LPARAM) -> i32 { ((l >> 16) & 0xFFFF) as i16 as i32 }

fn hit(l: LPARAM) -> i32 {
    with(|a| hit_point(a, x_of(l) as f32 / a.scale, y_of(l) as f32 / a.scale))
}

fn set_hover(wnd: HWND, h: i32) {
    with(|a| {
        if h == a.hover {
            return;
        }
        if h >= 30 || a.hover >= 30 {
            a.content_dirty = true;
        }
        a.hover = h;
        redraw(wnd);
    });
}

fn shell_open(wnd: HWND, target: &str) {
    let (verb, target) = (wide("open"), wide(target));
    unsafe { ShellExecuteW(wnd, verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL) };
}

fn click(wnd: HWND, h: i32) {
    let (loading, has_data, root) =
        with(|a| (a.loading, !a.data.cards.is_empty(), a.data.arbuz_root.clone()));
    if loading && ((3..=5).contains(&h) || h >= 30) {
        set_notice("Please wait, still searching...");
        redraw(wnd);
        return;
    }
    match h {
        0 => start_collect(wnd),
        1 if has_data => copy_report(wnd),
        2 if has_data => save_report(wnd),
        3 | 4 => {
            let dir = log_dir(&root, VERSIONS[(h - 3) as usize]);
            if std::path::Path::new(&dir).is_dir() {
                shell_open(wnd, &dir);
            } else {
                flash(wnd, h, "Folder does not exist", true);
            }
        }
        5 => {
            if choose_folder(wnd) {
                start_collect(wnd);
            }
        }
        10 => shell_open(wnd, GITHUB_URL),
        20 => {
            with(|a| a.hover = -1);
            unsafe { ShowWindow(wnd, SW_MINIMIZE) };
        }
        21 => {
            with(|a| a.hover = -1);
            unsafe { ShowWindow(wnd, if IsZoomed(wnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE }) };
        }
        22 => {
            unsafe { DestroyWindow(wnd) };
            return;
        }
        30..=33 => copy_log(wnd, (h - 30) as usize),
        _ => {}
    }
    redraw(wnd);
}

unsafe extern "system" fn proc(wnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // убираем системную рамку, но оставляем изменение размера и привязку к краям
        WM_NCCALCSIZE if wp != 0 => {
            if IsZoomed(wnd) != 0 {
                let mut mi: MONITORINFO = zeroed();
                mi.cbSize = size_of::<MONITORINFO>() as u32;
                GetMonitorInfoW(MonitorFromWindow(wnd, MONITOR_DEFAULTTONEAREST), &mut mi);
                (*(lp as *mut NCCALCSIZE_PARAMS)).rgrc[0] = mi.rcWork;
            }
            0
        }
        WM_NCHITTEST => {
            let mut p = POINT { x: x_of(lp), y: y_of(lp) };
            ScreenToClient(wnd, &mut p);
            let mut rc: RECT = zeroed();
            GetClientRect(wnd, &mut rc);
            let scale = with(|a| a.scale);
            if IsZoomed(wnd) == 0 {
                let b = (6.0 * scale) as i32;
                let (l, r) = (p.x < b, p.x >= rc.right - b);
                let (t, d) = (p.y < b, p.y >= rc.bottom - b);
                let edge = match (l, r, t, d) {
                    (true, _, true, _) => Some(HTTOPLEFT),
                    (_, true, true, _) => Some(HTTOPRIGHT),
                    (true, _, _, true) => Some(HTBOTTOMLEFT),
                    (_, true, _, true) => Some(HTBOTTOMRIGHT),
                    (true, ..) => Some(HTLEFT),
                    (_, true, ..) => Some(HTRIGHT),
                    (_, _, true, _) => Some(HTTOP),
                    (_, _, _, true) => Some(HTBOTTOM),
                    _ => None,
                };
                if let Some(edge) = edge {
                    return edge as LRESULT;
                }
            }
            let empty = with(|a| hit_point(a, p.x as f32 / scale, p.y as f32 / scale) < 0);
            if (p.y as f32) < 62.0 * scale && empty { HTCAPTION as LRESULT } else { HTCLIENT as LRESULT }
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(wnd, &mut ps);
            let mut rc: RECT = zeroed();
            GetClientRect(wnd, &mut rc);
            if rc.right > 0 && rc.bottom > 0 {
                with(|a| draw::render(a, dc, rc.right, rc.bottom));
            }
            EndPaint(wnd, &ps);
            0
        }
        WM_APP => {
            // данные собраны
            let data = Box::from_raw(lp as *mut Data);
            with(|a| {
                a.data = *data;
                a.loading = false;
                a.notice = "Data refreshed".into();
                a.content_dirty = true;
                a.content_h = draw::layout_height(a) as i32;
                clamp_scroll(wnd, a);
            });
            redraw(wnd);
            0
        }
        WM_TIMER => {
            with(|a| {
                if wp == TIMER_SCROLL {
                    // плавная прокрутка
                    let target = a.scroll_target as f32;
                    a.scroll_pos += (target - a.scroll_pos) * 0.3;
                    if (target - a.scroll_pos).abs() < 0.6 {
                        a.scroll_pos = target;
                        KillTimer(wnd, TIMER_SCROLL);
                    }
                } else if let Some((id, start)) = a.flash.as_ref().map(|f| (f.id, f.start)) {
                    // сообщение на кнопке
                    if GetTickCount64() - start > 2200 {
                        a.flash = None;
                        KillTimer(wnd, TIMER_FLASH);
                        a.content_dirty = true;
                    } else if id >= 30 {
                        a.content_dirty = true;
                    }
                }
            });
            redraw(wnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            // приходит и во время CreateWindowExW, состояние к этому моменту уже создано
            with(|a| {
                a.maximized = wp == SIZE_MAXIMIZED as usize;
                a.content_dirty = true;
                clamp_scroll(wnd, a);
            });
            redraw(wnd);
            0
        }
        WM_GETMINMAXINFO => {
            let scale = with(|a| a.scale);
            (*(lp as *mut MINMAXINFO)).ptMinTrackSize =
                POINT { x: (900.0 * scale) as i32, y: (520.0 * scale) as i32 };
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as i32;
            with(|a| {
                a.scroll_target -= delta * 2 / 3;
                clamp_scroll(wnd, a);
            });
            SetTimer(wnd, TIMER_SCROLL, 15, None);
            0
        }
        WM_MOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: wnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut track);
            let h = hit(lp);
            set_hover(wnd, h);
            SetCursor(LoadCursorW(null_mut(), if h >= 0 { IDC_HAND } else { IDC_ARROW }));
            0
        }
        WM_MOUSELEAVE | WM_NCMOUSEMOVE => {
            set_hover(wnd, -1);
            DefWindowProcW(wnd, msg, wp, lp)
        }
        WM_LBUTTONUP => {
            click(wnd, hit(lp));
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(wnd, msg, wp, lp),
    }
}

fn load_github_image() -> *mut GpImage {
    let mut image = null_mut();
    if let Ok(exe) = std::env::current_exe() {
        let picture = exe.with_file_name("github.png");
        if picture.is_file() {
            let path = wide(&picture.to_string_lossy());
            unsafe {
                if GdipLoadImageFromFile(path.as_ptr(), &mut image) != 0 {
                    image = null_mut();
                }
            }
        }
    }
    image
}

fn main() {
    unsafe {
        SetProcessDPIAware();
        let dc = GetDC(null_mut());
        let scale = GetDeviceCaps(dc, LOGPIXELSX as _) as f32 / 96.0;
        ReleaseDC(null_mut(), dc);
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        CoInitializeSecurity(null_mut(), -1, null(), null(), RPC_C_AUTHN_LEVEL_DEFAULT,
                             RPC_C_IMP_LEVEL_IMPERSONATE, null(), EOAC_NONE as u32, null());
        let mut input: GdiplusStartupInput = zeroed();
        input.GdiplusVersion = 1;
        let mut token = 0;
        GdiplusStartup(&mut token, &input, null_mut());

        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                data: Data::default(),
                hover: -1,
                scale,
                font: draw::pick_font(),
                notice: String::new(),
                flash: None,
                maximized: false,
                content_dirty: true,
                content_h: 0,
                loading: false,
                scroll_pos: 0.0,
                scroll_target: 0,
                button_rect: Default::default(),
                github_rect: Default::default(),
                control_rect: Default::default(),
                copy_rect: Default::default(),
                github_image: load_github_image(),
                page: Surface::default(),
                frame: Surface::default(),
            })
        });

        let inst = GetModuleHandleW(null());
        let class = wide("PcCheck");
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(proc);
        wc.hInstance = inst;
        wc.lpszClassName = class.as_ptr();
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        RegisterClassW(&wc);

        let mut work: RECT = zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
        let width = ((1200.0 * scale) as i32).min(work.right - work.left);
        let height = ((1000.0 * scale) as i32).min(work.bottom - work.top);
        let wnd = CreateWindowExW(
            0, class.as_ptr(), wide(TITLE).as_ptr(), WS_OVERLAPPEDWINDOW,
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2,
            width, height, null_mut(), null_mut(), inst, null(),
        );
        if wnd.is_null() {
            return;
        }
        SetWindowPos(wnd, null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
        start_collect(wnd);
        ShowWindow(wnd, SW_SHOWDEFAULT);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        APP.with(|a| {
            if let Some(app) = a.borrow_mut().take() {
                if !app.github_image.is_null() {
                    GdipDisposeImage(app.github_image);
                }
            }
        });
        GdiplusShutdown(token);
        CoUninitialize();
    }
}
