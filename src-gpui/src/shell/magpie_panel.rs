//! Opens or toggles Magpie's tray quick panel anchored at a clicked taskbar item.

use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GWL_STYLE, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsWindow, IsWindowVisible, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX,
};
use windows::core::{BOOL, PWSTR};

static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// Launches `magpie panel` asynchronously and anchors the quick panel beside
/// `anchor_rect` (physical screen coordinates) if opening a closed panel.
pub(crate) fn open_at(anchor_rect: [i32; 4]) {
    if BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if std::thread::Builder::new()
        .name("argus-magpie-panel".into())
        .spawn(move || {
            let _guard = BusyGuard;
            run_open_at(anchor_rect);
        })
        .is_err()
    {
        BUSY.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
struct WinInfo {
    hwnd: HWND,
    visible: bool,
    rect: [i32; 4],
    scale: f32,
    ex_tool: bool,
    no_max: bool,
}

impl WinInfo {
    fn key(self) -> isize {
        self.hwnd.0 as isize
    }

    fn width(self) -> i32 {
        self.rect[2] - self.rect[0]
    }

    fn height(self) -> i32 {
        self.rect[3] - self.rect[1]
    }

    fn logical_width(self) -> f32 {
        self.width() as f32 / self.scale.max(1.0)
    }

    fn logical_height(self) -> f32 {
        self.height() as f32 / self.scale.max(1.0)
    }

    fn fits_panel_size(self) -> bool {
        let lw = self.logical_width();
        let lh = self.logical_height();
        (180.0..=720.0).contains(&lw) && lh >= 120.0
    }

    fn looks_like_panel(self) -> bool {
        self.fits_panel_size() && (self.ex_tool || self.no_max)
    }
}

fn find_magpie_processes() -> (HashSet<u32>, Option<PathBuf>) {
    let mut pids = vec![0u32; 2048];
    let mut needed = 0u32;
    let ok = unsafe {
        EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * size_of::<u32>()) as u32,
            &mut needed,
        )
    }
    .is_ok();
    if !ok {
        return (HashSet::new(), None);
    }
    let count = (needed as usize / size_of::<u32>()).min(pids.len());
    let mut matched = HashSet::new();
    let mut exe_path = None;
    let mut buf = vec![0u16; 1024];

    for &pid in &pids[..count] {
        if pid == 0 {
            continue;
        }
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            continue;
        };
        let mut len = buf.len() as u32;
        let queried = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .is_ok();
        let _ = unsafe { CloseHandle(handle) };
        if !queried || len == 0 {
            continue;
        }
        let path_str = String::from_utf16_lossy(&buf[..len as usize]);
        let path = PathBuf::from(&path_str);
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("magpie.exe"))
        {
            matched.insert(pid);
            if exe_path.is_none() {
                exe_path = Some(path);
            }
        }
    }
    (matched, exe_path)
}

fn resolve_magpie_exe(running: Option<PathBuf>) -> PathBuf {
    if let Some(path) = running.filter(|p| p.exists()) {
        return path;
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let candidate = PathBuf::from(local).join("Programs\\magpie\\magpie.exe");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from("magpie.exe")
}

struct EnumCtx<'a> {
    pids: &'a HashSet<u32>,
    out: Vec<WinInfo>,
}

unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || !ctx.pids.contains(&pid) {
        return BOOL(1);
    }
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return BOOL(1);
    }
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    let scale = (unsafe { GetDpiForWindow(hwnd) }.max(96) as f32) / 96.0;
    ctx.out.push(WinInfo {
        hwnd,
        visible,
        rect: [rect.left, rect.top, rect.right, rect.bottom],
        scale,
        ex_tool: (ex_style & WS_EX_TOOLWINDOW.0) != 0,
        no_max: (style & WS_MAXIMIZEBOX.0) == 0,
    });
    BOOL(1)
}

fn snapshot_windows(pids: &HashSet<u32>) -> Vec<WinInfo> {
    if pids.is_empty() {
        return Vec::new();
    }
    let mut ctx = EnumCtx {
        pids,
        out: Vec::new(),
    };
    let _ = unsafe { EnumWindows(Some(collect_window), LPARAM((&raw mut ctx) as isize)) };
    ctx.out
}

fn rect_of(hwnd: HWND) -> Option<[i32; 4]> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some([rect.left, rect.top, rect.right, rect.bottom])
}

fn run_open_at(anchor_rect: [i32; 4]) {
    let (mut pids, running_exe) = find_magpie_processes();
    let exe = resolve_magpie_exe(running_exe);

    let pre = snapshot_windows(&pids);
    let pre_visible: HashMap<isize, WinInfo> = pre
        .iter()
        .copied()
        .filter(|w| w.visible)
        .map(|w| (w.key(), w))
        .collect();
    let already_open_panel = pre
        .iter()
        .copied()
        .find(|w| w.visible && w.looks_like_panel())
        .map(WinInfo::key);

    let Ok(mut child) = Command::new(&exe)
        .arg("panel")
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };

    if let Some(open_key) = already_open_panel {
        // Panel was open before clicking; `magpie panel` toggles it closed.
        let deadline = Instant::now() + Duration::from_millis(450);
        while Instant::now() < deadline {
            let current = snapshot_windows(&pids);
            if !current.iter().any(|w| w.key() == open_key && w.visible) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.try_wait();
        return;
    }

    // Wait for a newly visible Magpie panel window to appear.
    let deadline = Instant::now() + Duration::from_millis(1800);
    let mut found_panel: Option<WinInfo> = None;
    let mut refreshed_pids = false;
    while Instant::now() < deadline {
        if pids.is_empty() && !refreshed_pids {
            let (next_pids, _) = find_magpie_processes();
            if !next_pids.is_empty() {
                pids = next_pids;
                refreshed_pids = true;
            }
        }
        let current = snapshot_windows(&pids);
        let mut candidates: Vec<WinInfo> = current
            .into_iter()
            .filter(|w| w.visible && !pre_visible.contains_key(&w.key()) && w.fits_panel_size())
            .collect();
        if !candidates.is_empty() {
            candidates.sort_by_key(|w| {
                (
                    u8::from(!(w.ex_tool || w.no_max)),
                    w.width().saturating_mul(w.height()),
                )
            });
            found_panel = Some(candidates[0]);
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    if let Some(panel) = found_panel {
        let anchor = super::anchor_of(anchor_rect);
        let scale = (unsafe { GetDpiForWindow(panel.hwnd) }.max(96) as f32) / 96.0;
        let gap = (12.0 * scale).round() as i32;

        // Place immediately and hold against Magpie's internal glide/refit ticks.
        let settle_deadline = Instant::now() + Duration::from_millis(480);
        let mut settled_ticks = 0u32;
        while Instant::now() < settle_deadline {
            let alive = unsafe { IsWindow(Some(panel.hwnd)) }.as_bool()
                && unsafe { IsWindowVisible(panel.hwnd) }.as_bool();
            if !alive {
                break;
            }
            let Some(rect) = rect_of(panel.hwnd) else {
                break;
            };
            let w = rect[2] - rect[0];
            let h = rect[3] - rect[1];
            let min_w = (180.0 * scale).round() as i32;
            let min_h = (120.0 * scale).round() as i32;
            if w >= min_w && h >= min_h {
                let (target_x, target_y) = anchor.place(w, h, gap);
                if (rect[0] - target_x).abs() > 2 || (rect[1] - target_y).abs() > 2 {
                    unsafe {
                        let _ = SetWindowPos(
                            panel.hwnd,
                            None,
                            target_x,
                            target_y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    settled_ticks = 0;
                } else {
                    settled_ticks += 1;
                    if settled_ticks >= 8 {
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    let _ = child.try_wait();
}
