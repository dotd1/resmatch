//! Test helper. `fakegame list` prints monitor modes.
//! `fakegame DEV W H HZ SECS` acts like a fullscreen game (CDS_FULLSCREEN).
use std::{env, mem, ptr};
use windows_sys::w;
use windows_sys::Win32::{
    Devices::Display::*,
    Foundation::*, Graphics::Gdi::*, System::Threading::*, UI::HiDpi::*, UI::WindowsAndMessaging::*,
};

unsafe fn get(dev: &[u16], which: u32) -> DEVMODEW {
    let mut d: DEVMODEW = mem::zeroed();
    d.dmSize = mem::size_of::<DEVMODEW>() as u16;
    EnumDisplaySettingsExW(dev.as_ptr(), which, &mut d, 0);
    d
}

unsafe fn show(tag: &str, dev: &[u16]) {
    for (n, k) in [("current ", ENUM_CURRENT_SETTINGS), ("registry", ENUM_REGISTRY_SETTINGS)] {
        let d = get(dev, k);
        let a = d.Anonymous1.Anonymous2;
        println!(
            "{tag} {n} {}x{}@{} pos {},{} fixed {}",
            d.dmPelsWidth, d.dmPelsHeight, d.dmDisplayFrequency,
            a.dmPosition.x, a.dmPosition.y, a.dmDisplayFixedOutput
        );
    }
}

unsafe fn list() {
    for (name, flag) in [("active", QDC_ONLY_ACTIVE_PATHS), ("saved", QDC_DATABASE_CURRENT)] {
        let (mut np, mut nm, mut topo) = (0, 0, 0);
        GetDisplayConfigBufferSizes(flag, &mut np, &mut nm);
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![mem::zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![mem::zeroed(); nm as usize];
        let t = if flag == QDC_DATABASE_CURRENT { &raw mut topo } else { ptr::null_mut() };
        let e = QueryDisplayConfig(flag, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), t);
        for p in paths.iter().take(np as usize) {
            let r = p.targetInfo.refreshRate;
            println!("ccd {name} source {} refresh {}/{} scaling {} err {e}", p.sourceInfo.id, r.Numerator, r.Denominator, p.targetInfo.scaling);
        }
    }
    for i in 0.. {
        let mut dd: DISPLAY_DEVICEW = mem::zeroed();
        dd.cb = mem::size_of::<DISPLAY_DEVICEW>() as u32;
        if EnumDisplayDevicesW(ptr::null(), i, &mut dd, 0) == 0 {
            break;
        }
        if dd.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0 {
            let primary = dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0;
            let name = String::from_utf16_lossy(&dd.DeviceName);
            let name = name.trim_end_matches('\0');
            show(&format!("{name}{}", if primary { " primary" } else { "" }), &dd.DeviceName);
        }
    }
    let fg = GetForegroundWindow();
    let mut c = [0u16; 64];
    let n = GetClassNameW(fg, c.as_mut_ptr(), 64).max(0) as usize;
    let mut r: RECT = mem::zeroed();
    GetWindowRect(fg, &mut r);
    println!(
        "foreground {} {},{} {},{}",
        String::from_utf16_lossy(&c[..n]), r.left, r.top, r.right, r.bottom
    );
}

unsafe fn focus(win: HWND) {
    let me = GetCurrentThreadId();
    let other = GetWindowThreadProcessId(GetForegroundWindow(), ptr::null_mut());
    AttachThreadInput(me, other, 1);
    BringWindowToTop(win);
    SetForegroundWindow(win);
    AttachThreadInput(me, other, 0);
}

/// `save DEV`: store the current mode as the desktop mode without resetting.
/// `set DEV W H HZ`: normal saved mode change.
unsafe fn special(a: &[String]) -> bool {
    if a.len() == 4 && a[1] == "scale" {
        let (mut np, mut nm, mut topo) = (0, 0, 0);
        GetDisplayConfigBufferSizes(QDC_DATABASE_CURRENT, &mut np, &mut nm);
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![mem::zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![mem::zeroed(); nm as usize];
        QueryDisplayConfig(QDC_DATABASE_CURRENT, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), &mut topo);
        for p in paths.iter_mut().filter(|p| p.sourceInfo.id.to_string() == a[2]) {
            p.targetInfo.scaling = a[3].parse().unwrap();
        }
        let r = SetDisplayConfig(np, paths.as_ptr(), nm, modes.as_ptr(),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE);
        println!("scale result {r}");
        return true;
    }
    if a.len() < 3 || (a[1] != "save" && a[1] != "set") {
        return false;
    }
    let dev: Vec<u16> = format!("{}\0", a[2]).encode_utf16().collect();
    let mut d = get(&dev, ENUM_CURRENT_SETTINGS);
    let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
    if a[1] == "set" {
        d.dmPelsWidth = a[3].parse().unwrap();
        d.dmPelsHeight = a[4].parse().unwrap();
        d.dmDisplayFrequency = a[5].parse().unwrap();
        d.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_DISPLAYFIXEDOUTPUT;
        d.Anonymous1.Anonymous2.dmDisplayFixedOutput = a.get(6).map_or(0, |s| s.parse().unwrap());
        flags = CDS_UPDATEREGISTRY | CDS_RESET;
    }
    println!("fields {:#x} size {} extra {}", d.dmFields, d.dmSize, d.dmDriverExtra);
    if a[1] == "save" {
        for bit in [0, DM_DISPLAYFIXEDOUTPUT] {
            for fixed in [0, 1, 2] {
                let mut x = d;
                x.dmFields |= bit;
                x.Anonymous1.Anonymous2.dmDisplayFixedOutput = fixed;
                let r = ChangeDisplaySettingsExW(dev.as_ptr(), &x, ptr::null_mut(), CDS_TEST, ptr::null());
                println!("  test bit {} fixed {fixed}: {r}", bit != 0);
            }
        }
        if a.get(3).is_some() {
            d.dmFields |= DM_DISPLAYFIXEDOUTPUT;
        }
    }
    let r = ChangeDisplaySettingsExW(dev.as_ptr(), &d, ptr::null_mut(), flags, ptr::null());
    println!("{} result {r}", a[1]);
    show(&a[1], &dev);
    true
}

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let a: Vec<String> = env::args().collect();
        if special(&a) {
            return;
        }
        if a.len() < 6 {
            list();
            return;
        }
        let dev: Vec<u16> = format!("{}\0", a[1]).encode_utf16().collect();
        let n = |i: usize| a[i].parse::<u32>().unwrap();
        let (w, h) = (n(2) as i32, n(3) as i32);
        show("before", &dev);
        let mut d = get(&dev, ENUM_CURRENT_SETTINGS);
        let p = d.Anonymous1.Anonymous2.dmPosition;
        let win = CreateWindowExW(
            WS_EX_TOPMOST, w!("Static"), w!("fakegame"), WS_POPUP | WS_VISIBLE, p.x, p.y, w, h,
            ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null(),
        );
        SetForegroundWindow(win);
        d.dmPelsWidth = n(2);
        d.dmPelsHeight = n(3);
        d.dmDisplayFrequency = n(4);
        d.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        let r = ChangeDisplaySettingsExW(
            dev.as_ptr(), &d, ptr::null_mut(), CDS_FULLSCREEN, ptr::null(),
        );
        println!("set result {r}");
        let p = get(&dev, ENUM_CURRENT_SETTINGS).Anonymous1.Anonymous2.dmPosition;
        SetWindowPos(win, HWND_TOPMOST, p.x, p.y, w, h, 0);
        focus(win);
        show("ingame 0s", &dev);
        let t = SetTimer(ptr::null_mut(), 0, 2000, None);
        let mut m: MSG = mem::zeroed();
        let mut ticks = 0;
        while GetMessageW(&mut m, ptr::null_mut(), 0, 0) > 0 {
            if m.message == WM_TIMER && m.wParam == t {
                ticks += 1;
                if ticks == 1 {
                    println!("foreground is us: {}", GetForegroundWindow() == win);
                    show("ingame 2s", &dev);
                }
                if ticks * 2 >= n(5) {
                    break;
                }
            }
            DispatchMessageW(&m);
        }
    }
}
