//! resmatch: keeps the desktop at an exclusive-fullscreen game's display mode
//! until that game exits. Event driven: the process sleeps unless a display
//! mode changes or the tracked game exits.
#![windows_subsystem = "windows"]

use std::{env, fs, mem, path::PathBuf, process::ExitCode, ptr, slice};
use windows_sys::Win32::{
    Devices::Display::*, Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW, System::Registry::*,
    System::Threading::*, UI::HiDpi::*, UI::WindowsAndMessaging::*,
};
use windows_sys::{core::PCWSTR, w};

const CLASS: PCWSTR = w!("resmatch_hidden");
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const WM_RESTORE: u32 = WM_APP + 1;
const WM_CHANGED: u32 = WM_APP + 2;
const TIMER_SETTLE: usize = 1;
const TIMER_RETRY: usize = 2;
const SETTLE_MS: u32 = 500;
const RETRY_MS: u32 = 2000;
const MAX_RETRIES: u32 = 10;
/// Extra checks after a change while a monitor is in a temporary mode but no
/// game window fits it yet. Each waits twice as long as the one before.
const MAX_RECHECKS: u32 = 5;
/// Bump the last byte whenever `Monitor` changes layout.
const MAGIC: [u8; 8] = *b"RESMAT\0\x02";

/// One monitor's saved mode. Also the on-disk recovery record.
#[repr(C)]
#[derive(Clone, Copy)]
struct Monitor {
    dev: [u16; 32],
    id: [u16; 128],
    dm: DEVMODEW,
}

// ---------------------------------------------------------------- modes

fn mode(dev: &[u16; 32], which: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    unsafe {
        let mut dm: DEVMODEW = mem::zeroed();
        dm.dmSize = mem::size_of::<DEVMODEW>() as u16;
        let ok = EnumDisplaySettingsExW(dev.as_ptr(), which, &mut dm, 0) != 0;
        dm.dmDriverExtra = 0; // no driver-private data follows our struct
        (ok && dm.dmPelsWidth != 0).then_some(dm)
    }
}

fn current(dev: &[u16; 32]) -> Option<DEVMODEW> {
    mode(dev, ENUM_CURRENT_SETTINGS)
}

fn registry(dev: &[u16; 32]) -> Option<DEVMODEW> {
    mode(dev, ENUM_REGISTRY_SETTINGS)
}

/// Same resolution, refresh rate, depth and flags. Scaling is left out because
/// drivers report it differently for the current and the saved mode.
fn same_mode(a: &DEVMODEW, b: &DEVMODEW) -> bool {
    unsafe {
        a.dmPelsWidth == b.dmPelsWidth
            && a.dmPelsHeight == b.dmPelsHeight
            && a.dmDisplayFrequency == b.dmDisplayFrequency
            && a.dmBitsPerPel == b.dmBitsPerPel
            && a.Anonymous2.dmDisplayFlags == b.Anonymous2.dmDisplayFlags
    }
}

fn same_position(a: &DEVMODEW, b: &DEVMODEW) -> bool {
    unsafe {
        let (p, q) = (a.Anonymous1.Anonymous2.dmPosition, b.Anonymous1.Anonymous2.dmPosition);
        p.x == q.x && p.y == q.y
    }
}

fn change(dev: &[u16; 32], dm: &DEVMODEW, flags: CDS_TYPE) -> bool {
    unsafe {
        ChangeDisplaySettingsExW(dev.as_ptr(), dm, ptr::null_mut(), flags, ptr::null())
            == DISP_CHANGE_SUCCESSFUL
    }
}

fn mode_valid(dev: &[u16; 32], dm: &DEVMODEW) -> bool {
    change(dev, dm, CDS_TEST)
}

fn monitor_id(dev: &[u16; 32]) -> [u16; 128] {
    unsafe {
        let mut dd: DISPLAY_DEVICEW = mem::zeroed();
        dd.cb = mem::size_of::<DISPLAY_DEVICEW>() as u32;
        EnumDisplayDevicesW(dev.as_ptr(), 0, &mut dd, EDD_GET_DEVICE_INTERFACE_NAME);
        dd.DeviceID
    }
}

fn trace(_f: impl FnOnce() -> String) {
    #[cfg(feature = "trace")]
    {
        use std::io::Write;
        let path = env::temp_dir().join("resmatch_trace.txt");
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{}", _f());
        }
    }
}

/// The saved display configuration. Unlike DEVMODE it holds the exact
/// fractional refresh rate and the scaling setting.
#[derive(Clone, Default)]
struct Ccd {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

fn saved_ccd() -> Option<Ccd> {
    unsafe {
        let (mut np, mut nm, mut topology) = (0, 0, 0);
        let flags = QDC_DATABASE_CURRENT;
        if GetDisplayConfigBufferSizes(flags, &mut np, &mut nm) != ERROR_SUCCESS {
            return None;
        }
        let mut paths = vec![mem::zeroed(); np as usize];
        let mut modes = vec![mem::zeroed(); nm as usize];
        if QueryDisplayConfig(
            flags, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), &mut topology,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        paths.truncate(np as usize);
        modes.truncate(nm as usize);
        Some(Ccd { paths, modes })
    }
}

/// Adapter IDs change on reboot. With a single display adapter on both sides,
/// point the saved configuration at the current one.
fn remap_adapter(c: &mut Ccd) -> Option<()> {
    let same = |a: LUID, b: LUID| a.LowPart == b.LowPart && a.HighPart == b.HighPart;
    let single = |c: &Ccd| {
        let id = c.paths.first()?.sourceInfo.adapterId;
        c.paths.iter().all(|p| same(p.sourceInfo.adapterId, id) && same(p.targetInfo.adapterId, id)).then_some(id)
    };
    single(c)?;
    let now = single(&saved_ccd()?)?;
    for p in &mut c.paths {
        p.sourceInfo.adapterId = now;
        p.targetInfo.adapterId = now;
    }
    for m in &mut c.modes {
        m.adapterId = now;
    }
    Some(())
}

fn apply_ccd(c: &Ccd) -> bool {
    let mut c = c.clone();
    let _ = remap_adapter(&mut c);
    !c.paths.is_empty()
        && unsafe {
            SetDisplayConfig(
                c.paths.len() as u32, c.paths.as_ptr(), c.modes.len() as u32, c.modes.as_ptr(),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE,
            )
        } == 0
}
/// Everything needed to put the desktop back.
#[derive(Clone, Default)]
struct Saved {
    monitors: Vec<Monitor>,
    ccd: Ccd,
}

/// All active monitors, or None if any is in a temporary (unsaved) mode.
fn snapshot() -> Option<Saved> {
    let mut out = Vec::new();
    for i in 0.. {
        let mut dd: DISPLAY_DEVICEW = unsafe { mem::zeroed() };
        dd.cb = mem::size_of::<DISPLAY_DEVICEW>() as u32;
        if unsafe { EnumDisplayDevicesW(ptr::null(), i, &mut dd, 0) } == 0 {
            break;
        }
        if dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let dev = dd.DeviceName;
        let dm = registry(&dev)?; // the saved settings are what gets restored
        if !same_mode(&dm, &current(&dev)?) {
            return None;
        }
        out.push(Monitor { dev, id: monitor_id(&dev), dm });
    }
    (!out.is_empty()).then(|| Saved { monitors: out, ccd: saved_ccd().unwrap_or_default() })
}

/// Puts the desktop back: exact timing and scaling through CCD, or the legacy
/// per-monitor call when that isn't possible (say, a monitor was unplugged).
fn restore(saved: &Saved) -> bool {
    let all_present = saved.monitors.iter().all(|m| monitor_id(&m.dev) == m.id);
    let in_place = || {
        saved.monitors.iter().all(|m| {
            current(&m.dev).is_some_and(|d| same_mode(&d, &m.dm) && same_position(&d, &m.dm))
        })
    };
    if all_present && apply_ccd(&saved.ccd) && in_place() {
        trace(|| "restore: ccd".into());
        return true;
    }
    let ok = restore_legacy(&saved.monitors);
    trace(|| format!("restore: legacy {ok}"));
    ok
}

/// Monitors that are gone are skipped. Always rewrites, never compares first:
/// after CDS_NORESET the registry read is stale, so it can't show whether the
/// game's mode is still saved.
fn restore_legacy(monitors: &[Monitor]) -> bool {
    let mut ok = true;
    for m in monitors.iter().filter(|m| monitor_id(&m.dev) == m.id) {
        ok &= mode_valid(&m.dev, &m.dm) && change(&m.dev, &m.dm, CDS_UPDATEREGISTRY | CDS_NORESET);
    }
    let applied = unsafe {
        ChangeDisplaySettingsExW(ptr::null(), ptr::null(), ptr::null_mut(), 0, ptr::null())
    };
    ok && applied == DISP_CHANGE_SUCCESSFUL
}
// -------------------------------------------------------- recovery file

fn recovery_path() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("LOCALAPPDATA")?).join("resmatch").join("orig.bin"))
}

fn put<T: Copy>(out: &mut Vec<u8>, items: &[T]) {
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    // SAFETY: only used for plain Win32 structs that were zeroed before filling.
    out.extend_from_slice(unsafe {
        slice::from_raw_parts(items.as_ptr().cast::<u8>(), mem::size_of_val(items))
    });
}

fn take<T: Copy>(data: &mut &[u8]) -> Option<Vec<T>> {
    let (n, rest) = data.split_at_checked(4)?;
    let n = u32::from_le_bytes(n.try_into().ok()?) as usize;
    let (body, rest) = rest.split_at_checked(n.checked_mul(mem::size_of::<T>())?)?;
    *data = rest;
    // SAFETY: plain integer structs, any bit pattern is valid; unaligned read.
    Some(body.chunks_exact(mem::size_of::<T>()).map(|c| unsafe { ptr::read_unaligned(c.as_ptr().cast()) }).collect())
}

fn write_recovery(saved: &Saved) -> bool {
    let Some(path) = recovery_path() else { return false };
    let mut data = MAGIC.to_vec();
    put(&mut data, &saved.monitors);
    put(&mut data, &saved.ccd.paths);
    put(&mut data, &saved.ccd.modes);
    let tmp = path.with_extension("tmp");
    path.parent().is_some_and(|d| fs::create_dir_all(d).is_ok())
        && fs::write(&tmp, data).is_ok()
        && fs::rename(&tmp, &path).is_ok()
}

fn read_recovery() -> Option<Saved> {
    let data = fs::read(recovery_path()?).ok()?;
    let mut body = data.strip_prefix(&MAGIC)?;
    let monitors = take(&mut body)?;
    let ccd = Ccd { paths: take(&mut body)?, modes: take(&mut body)? };
    Some(Saved { monitors, ccd })
}
/// Restores from the recovery file. The file is removed only on success.
fn recover() -> bool {
    let Some(saved) = read_recovery() else { return true };
    let ok = restore(&saved);
    if ok {
        if let Some(p) = recovery_path() {
            let _ = fs::remove_file(p);
        }
    }
    ok
}

// ------------------------------------------------------------- tracking

struct Game {
    process: HANDLE,
    pid: u32,
    hwnd: HWND,
    dev: [u16; 32],
    dm: DEVMODEW,
    original: DEVMODEW,
    reapplied: bool,
}

struct App {
    hwnd: HWND,
    baseline: Saved,
    game: Option<Game>,
    /// A restore failed; no new baseline or game until it succeeds.
    pending: bool,
    retries: u32,
    rechecks: u32,
}

/// Foreground window, its process, and the monitor it fills exactly. Maximized
/// windows overhang the monitor and can keep a stale larger rectangle after a
/// mode change, so covering the monitor is not enough.
fn fullscreen_window() -> Option<(HWND, u32, [u16; 32])> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), 64).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return None;
        }
        let mut mi: MONITORINFOEXW = mem::zeroed();
        mi.monitorInfo.cbSize = mem::size_of::<MONITORINFOEXW>() as u32;
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut r: RECT = mem::zeroed();
        if GetMonitorInfoW(mon, (&raw mut mi).cast()) == 0 || GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
        let m = mi.monitorInfo.rcMonitor;
        if (r.left, r.top, r.right, r.bottom) != (m.left, m.top, m.right, m.bottom) {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        (pid != 0).then_some((hwnd, pid, mi.szDevice))
    }
}

impl App {
    fn settled(&mut self) {
        if self.pending {
            return;
        }
        if self.game.is_some() {
            self.update_game();
        } else if !self.detect_game() {
            if let Some(s) = snapshot() {
                self.baseline = s;
            } else if self.rechecks < MAX_RECHECKS {
                // Games often resize their window after changing the mode.
                unsafe { SetTimer(self.hwnd, TIMER_SETTLE, SETTLE_MS << self.rechecks, None) };
                self.rechecks += 1;
            }
        }
    }

    fn detect_game(&mut self) -> bool {
        let Some((hwnd, pid, dev)) = fullscreen_window() else {
            trace(|| "detect: no fullscreen foreground window".into());
            return false;
        };
        let (Some(now), Some(saved)) = (current(&dev), registry(&dev)) else { return false };
        if same_mode(&now, &saved) {
            trace(|| "detect: mode equals saved mode".into());
            return false; // a saved change (Settings, NVIDIA Control Panel)
        }
        let Some(index) = self.baseline.monitors.iter().position(|m| m.dev == dev) else {
            trace(|| "detect: no baseline".into());
            return false;
        };
        let original = self.baseline.monitors[index].dm;
        let process =
            unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return false; // can't see it exit, so don't touch the desktop
        }
        // Never change the saved mode without a way back on disk.
        if !mode_valid(&dev, &now) || !write_recovery(&self.baseline) {
            unsafe { CloseHandle(process) };
            return false;
        }
        // Save without resetting, so the game keeps exclusive fullscreen.
        let saved = change(&dev, &now, CDS_UPDATEREGISTRY | CDS_NORESET);
        trace(|| format!("tracking pid {pid} {}x{}@{} saved {saved}", now.dmPelsWidth, now.dmPelsHeight, now.dmDisplayFrequency));
        self.game = Some(Game { process, pid, hwnd, dev, dm: now, original, reapplied: false });
        true
    }

    fn update_game(&mut self) {
        let Some(g) = self.game.as_mut() else { return };
        let Some(now) = current(&g.dev) else { return };
        match fullscreen_window() {
            Some((hwnd, pid, dev)) if pid == g.pid && dev == g.dev => {
                g.hwnd = hwnd;
                g.reapplied = false;
                if !same_mode(&now, &g.dm) && mode_valid(&g.dev, &now) {
                    g.dm = now;
                    change(&g.dev, &now, CDS_UPDATEREGISTRY | CDS_NORESET);
                }
            }
            // Alt-tabbed and Windows went back to the old mode: apply the game's.
            // Skipped once the game's window is gone, as it is closing then.
            _ if !g.reapplied
                && unsafe { IsWindow(g.hwnd) } != 0
                && same_mode(&now, &g.original)
                && !same_mode(&now, &g.dm) =>
            {
                g.reapplied = true;
                trace(|| "fallback: reapplying".into());
                if mode_valid(&g.dev, &g.dm) {
                    change(&g.dev, &g.dm, CDS_UPDATEREGISTRY);
                }
            }
            _ => {}
        }
    }

    fn end_game(&mut self) {
        if let Some(g) = self.game.take() {
            unsafe { CloseHandle(g.process) };
        }
        self.retries = 0;
        self.try_restore();
    }

    fn try_restore(&mut self) {
        self.pending = !recover();
        if self.pending && self.retries < MAX_RETRIES {
            self.retries += 1;
            unsafe { SetTimer(self.hwnd, TIMER_RETRY, RETRY_MS, None) };
        } else if !self.pending {
            if let Some(s) = snapshot() {
                self.baseline = s;
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // (Re)starting one timer collapses a burst of changes into one check.
        WM_DISPLAYCHANGE => {
            SetTimer(hwnd, TIMER_SETTLE, SETTLE_MS, None);
            PostMessageW(hwnd, WM_CHANGED, 0, 0);
            0
        }
        WM_ENDSESSION if wp != 0 => {
            recover();
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn run() -> ExitCode {
    unsafe {
        let mutex = CreateMutexW(ptr::null(), 0, w!("Local\\resmatch"));
        if mutex.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
            return ExitCode::SUCCESS;
        }
        let instance = GetModuleHandleW(ptr::null());
        let mut wc: WNDCLASSW = mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = instance;
        wc.lpszClassName = CLASS;
        RegisterClassW(&wc);
        // Must be top level: message-only windows don't get WM_DISPLAYCHANGE.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, CLASS, WS_POPUP, 0, 0, 0, 0,
            ptr::null_mut(), ptr::null_mut(), instance, ptr::null(),
        );
        if hwnd.is_null() {
            return ExitCode::FAILURE;
        }

        let mut app = App { hwnd, baseline: Saved::default(), game: None, pending: false, retries: 0, rechecks: 0 };
        app.try_restore(); // left over from a crash or power loss; also takes the baseline

        loop {
            let handle = app.game.as_ref().map_or(ptr::null_mut(), |g| g.process);
            let count = u32::from(!handle.is_null());
            let woke = MsgWaitForMultipleObjects(count, &handle, 0, INFINITE, QS_ALLINPUT);
            if woke == WAIT_FAILED {
                recover();
                return ExitCode::FAILURE;
            }
            if count == 1 && woke == WAIT_OBJECT_0 {
                app.end_game();
            }
            let mut msg: MSG = mem::zeroed();
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                match (msg.message, msg.wParam) {
                    (WM_QUIT, _) => {
                        recover();
                        return ExitCode::SUCCESS;
                    }
                    (WM_TIMER, TIMER_SETTLE) => {
                        KillTimer(hwnd, TIMER_SETTLE);
                        trace(|| "settled".into());
                        app.settled();
                    }
                    (WM_TIMER, TIMER_RETRY) => {
                        KillTimer(hwnd, TIMER_RETRY);
                        app.try_restore();
                    }
                    (WM_CHANGED, _) => app.rechecks = 0,
                    (WM_RESTORE, _) => app.end_game(),
                    _ => {
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------- switches

fn install() -> bool {
    let Ok(exe) = env::current_exe() else { return false };
    let v: Vec<u16> = format!("\"{}\"\0", exe.display()).encode_utf16().collect();
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER, RUN_KEY, w!("resmatch"), REG_SZ, v.as_ptr().cast(),
            mem::size_of_val(&v[..]) as u32,
        ) == ERROR_SUCCESS
    }
}

fn main() -> ExitCode {
    // Without this, window and monitor rectangles come back scaled.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let running = || unsafe { FindWindowW(CLASS, ptr::null()) };
    let ok = match env::args().nth(1).as_deref() {
        None => return run(),
        Some("--install") => install(),
        Some("--uninstall") => unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("resmatch")) == ERROR_SUCCESS
        },
        Some("--restore") => match running() {
            h if h.is_null() => recover(),
            h => unsafe { PostMessageW(h, WM_RESTORE, 0, 0) != 0 },
        },
        Some("--quit") => match running() {
            h if h.is_null() => true,
            h => unsafe { PostMessageW(h, WM_CLOSE, 0, 0) != 0 },
        },
        _ => false,
    };
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
