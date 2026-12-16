//! Fuente web con WebView2 (Windows): el equivalente al `WKWebView`
//! fuera de pantalla de macOS. Corre en un hilo STA propio con su ventana
//! oculta y bomba de mensajes; la página se navega una vez y cada captura
//! sale por `Page.captureScreenshot` (DevTools), decodificada a BGRA y
//! entregada al llamante (el engine la publica en el `FrameSlot`).
//!
//! Cadencia de captura: como mucho cada 200 ms y solo si hay quien mira
//! (`active`), que es lo que el bucle de captura comprueba en cada vuelta.

use crate::cv::{BufferPool, ColorMatrix, PixelBuffer};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Com::CoInitializeEx;
use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    wait_with_pump,
};

type Res<T> = Result<T, String>;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: proc de ventana estándar; todo lo no tratado va a DefWindowProcW.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_hidden_window(width: u32, height: u32) -> Res<HWND> {
    // SAFETY: clase y ventana del propio hilo; la ventana nunca se muestra.
    unsafe {
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null())
            .map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: w!("MiduliveWebView"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("MiduliveWebView"),
            w!("MiduliveWebView"),
            WS_POPUP,
            -32000,
            -32000,
            width as i32,
            height as i32,
            None,
            None,
            Some(HINSTANCE(module.0)),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;
        if hwnd.0.is_null() {
            return Err("CreateWindowExW returned null".to_string());
        }
        // Oculta del todo el compositor no produce frames para capturar:
        // se muestra sin activar, fuera de la pantalla visible.
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Ok(hwnd)
    }
}

/// Ejecuta la captura hasta que `cancelled` se pone a `true` (bloqueante:
/// el engine la corre en su propio hilo). `publish` recibe cada frame.
pub fn run_web_capture<F: FnMut(PixelBuffer) + Send>(
    url: &str,
    width: u32,
    height: u32,
    cancelled: &AtomicBool,
    active: &AtomicBool,
    mut publish: F,
) -> Res<()> {
    // SAFETY: todo el uso de WebView2 y de la ventana ocurre en este hilo
    // con su apartamento STA y su bomba de mensajes, como exige el control.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hwnd = create_hidden_window(width, height)?;

        let (env_tx, env_rx) = mpsc::channel();
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result: windows::core::Result<()>, env: Option<ICoreWebView2Environment>| {
                let _ = env_tx.send(result.ok().and_then(|()| env));
                Ok(())
            })),
        )
        .map_err(|e| format!("CreateCoreWebView2EnvironmentWithOptions: {e}"))?;
        let environment = wait_with_pump(env_rx)
            .map_err(|e| format!("WebView2 environment: {e:?}"))?
            .ok_or("WebView2 environment creation failed")?;

        let (ctl_tx, ctl_rx) = mpsc::channel();
        environment
            .CreateCoreWebView2Controller(
                hwnd,
                &CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result: windows::core::Result<()>, controller: Option<ICoreWebView2Controller>| {
                    let _ = ctl_tx.send(result.ok().and_then(|()| controller));
                    Ok(())
                })),
            )
            .map_err(|e| format!("CreateCoreWebView2Controller: {e}"))?;
        let controller = wait_with_pump(ctl_rx)
            .map_err(|e| format!("WebView2 controller: {e:?}"))?
            .ok_or("WebView2 controller creation failed")?;
        let mut bounds = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
        controller
            .Bounds(&mut bounds)
            .map_err(|e| format!("controller bounds: {e}"))?;
        let core = controller.CoreWebView2().map_err(|e| format!("CoreWebView2: {e}"))?;

        let navigated = std::sync::Arc::new(AtomicBool::new(false));
        {
            let navigated = navigated.clone();
            let mut _nav_token: i64 = 0;
            core.add_NavigationCompleted(&NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                navigated.store(true, Ordering::Release);
                Ok(())
            })), &mut _nav_token)
            .map_err(|e| format!("add_NavigationCompleted: {e}"))?;
        }
        let url_wide = wide(url);
        core.Navigate(PCWSTR(url_wide.as_ptr())).map_err(|e| format!("Navigate: {e}"))?;

        let (shot_tx, shot_rx) = mpsc::channel::<String>();
        let mut inflight = false;
        let mut last_shot = Instant::now() - Duration::from_millis(200);
        let mut msg = MSG::default();
        while !cancelled.load(Ordering::Relaxed) {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Ok(json) = shot_rx.try_recv() {
                inflight = false;
                if active.load(Ordering::Relaxed)
                    && let Some(frame) = screenshot_to_frame(&json)
                {
                    publish(frame);
                }
            }
            if navigated.load(Ordering::Relaxed)
                && active.load(Ordering::Relaxed)
                && !inflight
                && last_shot.elapsed() >= Duration::from_millis(200)
            {
                inflight = true;
                last_shot = Instant::now();
                let tx = shot_tx.clone();
                let params = format!(
                    "{{\"format\":\"png\",\"fromSurface\":true,\"clip\":{{\"x\":0,\"y\":0,\"width\":{width},\"height\":{height},\"scale\":1}}}}"
                );
                let params_wide = wide(&params);
                let method_wide = wide("Page.captureScreenshot");
                let requested = core.CallDevToolsProtocolMethod(
                    PCWSTR(method_wide.as_ptr()),
                    PCWSTR(params_wide.as_ptr()),
                    &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result: windows::core::Result<()>, data: String| {
                        if result.is_ok() {
                            let _ = tx.send(data);
                        }
                        Ok(())
                    })),
                );
                if let Err(e) = &requested {
                    // Sin captura esta vez; se reintenta en el siguiente ciclo.
                    inflight = false;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = controller.Close();
        let _ = DestroyWindow(hwnd);
        let _ = POINT { x: 0, y: 0 };
        Ok(())
    }
}

/// Extrae el PNG en base64 de la respuesta DevTools y lo pasa a BGRA.
fn screenshot_to_frame(json: &str) -> Option<PixelBuffer> {
    let start = json.find("\"data\":\"")? + "\"data\":\"".len();
    let end = json[start..].find('"')? + start;
    let png = base64_decode(&json[start..end])?;
    let image = image::load_from_memory(&png).ok()?.to_rgba8();
    let (w, h) = (image.width(), image.height());
    let mut pool = BufferPool::new(w, h, crate::cv::FORMAT_BGRA, ColorMatrix::Bt709)?;
    let mut frame = pool.next_mut()?;
    {
        let mut lock = frame.lock()?;
        let plane = lock.plane_mut(0)?;
        for y in 0..h as usize {
            let src = &image.as_raw()[y * w as usize * 4..(y + 1) * w as usize * 4];
            let dst = &mut plane.data[y * plane.stride..y * plane.stride + src.len()];
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
    }
    Some(frame.into_shared())
}

/// Base64 estándar (alfabeto HTML): suficiente para el payload DevTools.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
            b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            b'=' => Some(0),
            _ => None,
        }
    }
    let bytes: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() < 4 {
            return None;
        }
        let mut vals = [0u32; 4];
        for (i, &b) in chunk.iter().enumerate() {
            vals[i] = value(b)?;
        }
        out.push(((vals[0] << 2) | (vals[1] >> 4)) as u8);
        if chunk[2] != b'=' {
            out.push((((vals[1] & 0xF) << 4) | (vals[2] >> 2)) as u8);
        }
        if chunk[3] != b'=' {
            out.push((((vals[2] & 0x3) << 6) | vals[3]) as u8);
        }
    }
    Some(out)
}
