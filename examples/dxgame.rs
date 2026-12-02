//! Test helper: a real DXGI exclusive-fullscreen app.
//! `dxgame DEV W H [HZ_NUM HZ_DEN]`: fullscreen 6 s, minimize (alt-tab) 6 s, exit.
use std::{env, mem, process::Command, thread::sleep, time::{Duration, Instant}};
use windows::core::{w, Interface, Result, BOOL};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{Direct3D::*, Direct3D11::*, Dxgi::Common::*, Dxgi::*};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::{HiDpi::*, WindowsAndMessaging::*};

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

unsafe fn pump(chain: &IDXGISwapChain, secs: u64) {
    let end = Instant::now() + Duration::from_secs(secs);
    let mut m: MSG = mem::zeroed();
    while Instant::now() < end {
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&m);
        }
        let _ = chain.Present(1, DXGI_PRESENT(0));
        sleep(Duration::from_millis(10));
    }
}

unsafe fn report(tag: &str, chain: &IDXGISwapChain) {
    let mut fs = BOOL(0);
    let _ = chain.GetFullscreenState(Some(&mut fs), None);
    println!("--- {tag}: exclusive={}", fs.as_bool());
    let list = env::current_exe().unwrap().with_file_name("fakegame.exe");
    let o = Command::new(list).arg("list").output().unwrap();
    print!("{}", String::from_utf8_lossy(&o.stdout));
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let a: Vec<String> = env::args().collect();
        let n = |i: usize| a.get(i).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let (w, h) = (n(2), n(3));

        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut found = None;
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            let mut oi = 0;
            while let Ok(out) = adapter.EnumOutputs(oi) {
                let d = out.GetDesc()?;
                if String::from_utf16_lossy(&d.DeviceName).trim_end_matches('\0') == a[1] {
                    found = Some((adapter.clone(), out, d));
                }
                oi += 1;
            }
            ai += 1;
        }
        let (adapter, output, desc) = found.expect("output not found");

        let mut dev = None;
        D3D11CreateDevice(
            &adapter.cast::<IDXGIAdapter>()?, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION, Some(&mut dev), None, None,
        )?;
        let dev: ID3D11Device = dev.unwrap();

        let want = DXGI_MODE_DESC {
            Width: w, Height: h,
            RefreshRate: DXGI_RATIONAL { Numerator: n(4), Denominator: n(5) },
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ..Default::default()
        };
        let mut mode = DXGI_MODE_DESC::default();
        output.FindClosestMatchingMode(&want, &mut mode, &dev)?;
        println!(
            "mode {}x{} {}/{} scaling {}", mode.Width, mode.Height,
            mode.RefreshRate.Numerator, mode.RefreshRate.Denominator, mode.Scaling.0
        );

        let wc = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: w!("dxgame"), ..Default::default() };
        RegisterClassW(&wc);
        let r = desc.DesktopCoordinates;
        let win = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("dxgame"), w!("dxgame"), WS_POPUP | WS_VISIBLE,
            r.left, r.top, w as i32, h as i32, None, None, None, None,
        )?;
        let (me, other) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), None));
        let _ = AttachThreadInput(me, other, true);
        let _ = SetForegroundWindow(win);
        let _ = AttachThreadInput(me, other, false);

        let sd = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: mode,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            OutputWindow: win,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH.0 as u32,
        };
        let mut chain = None;
        factory.CreateSwapChain(&dev, &sd, &mut chain).ok()?;
        let chain: IDXGISwapChain = chain.unwrap();
        chain.ResizeTarget(&mode)?;
        chain.SetFullscreenState(true, &output)?;
        chain.ResizeBuffers(0, 0, 0, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH)?;

        pump(&chain, 6);
        report("in game", &chain);
        let _ = ShowWindow(win, SW_MINIMIZE);
        pump(&chain, 6);
        report("alt-tabbed, game still running", &chain);
        let _ = chain.SetFullscreenState(false, None);
    }
    Ok(())
}
