//! The sign on the screen: a small microphone at the top of the screen,
//! crossed out while muted, glowing while a push-to-talk key is held.
//!
//! A layered Win32 window that stays on top, never takes the focus and lets
//! clicks through, so it does not disturb games or calls. It has no text and
//! needs no translation. A thread of its own owns it.

/// What the sign shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Show {
    #[default]
    Nothing,
    Muted,
    Talking,
}

/// Side of the sign in logical pixels.
const SIZE: f32 = 56.0;

fn distance_to_line(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy).max(1e-6);
    let t = t.clamp(0.0, 1.0);
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}

/// Draw the sign as premultiplied BGRA, `size` pixels square.
pub fn draw(show: Show, size: u32) -> Vec<u8> {
    let s = size as f32 / 56.0;
    let (back, mark) = match show {
        Show::Nothing => return vec![0; (size * size * 4) as usize],
        Show::Muted => ([0x2C, 0x11, 0x17], [0xFF, 0x7A, 0x7A]),
        Show::Talking => ([0xFF, 0x6D, 0x33], [0x2A, 0x0B, 0x05]),
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            // In units of a 56 x 56 sign.
            let p = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
            let cover = |d: f32| ((0.5 - d * s) + 0.0).clamp(0.0, 1.0);
            // Rounded square.
            let q = ((p.0 - 28.0).abs() - 14.0, (p.1 - 28.0).abs() - 14.0);
            let outside = (q.0.max(0.0).powi(2) + q.1.max(0.0).powi(2)).sqrt();
            let shape = cover(outside + q.0.max(q.1).min(0.0) - 12.0);
            // Microphone: capsule, bow and stand.
            let capsule = distance_to_line(p, (28.0, 20.0), (28.0, 26.0)) - 5.2;
            let from_center = ((p.0 - 28.0).powi(2) + (p.1 - 26.0).powi(2)).sqrt();
            let bow = if p.1 >= 26.0 {
                (from_center - 9.6).abs() - 1.3
            } else {
                f32::MAX
            };
            let stand = distance_to_line(p, (28.0, 36.0), (28.0, 40.0)) - 1.3;
            let mut line = cover(capsule.min(bow).min(stand));
            if show == Show::Muted {
                let slash = distance_to_line(p, (17.0, 16.0), (39.0, 40.0));
                // A gap beside the stroke keeps it readable.
                line = (line * (1.0 - cover(slash - 3.6))).max(cover(slash - 1.5));
            }
            let alpha = shape * 0.94;
            for c in [2usize, 1, 0] {
                let v = back[c] as f32 * (1.0 - line) + mark[c] as f32 * line;
                out.push((v * alpha + 0.5) as u8);
            }
            out.push((alpha * 255.0 + 0.5) as u8);
        }
    }
    out
}

#[cfg(windows)]
pub use window::Sign;

#[cfg(windows)]
mod window {
    use super::{draw, Show, SIZE};
    use std::sync::mpsc::channel;
    use windows::core::w;
    use windows::Win32::Foundation::{
        COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE as Size, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
        AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::GetDpiForSystem;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, PeekMessageW, PostThreadMessageW, RegisterClassW, ShowWindow,
        UpdateLayeredWindow, MSG, PM_NOREMOVE, SM_CXSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA,
        WM_APP, WM_QUIT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    /// Thread message: show what `wparam` says.
    const WM_SHOW_SIGN: u32 = WM_APP + 1;

    /// Owns the sign's thread; dropping it removes the sign.
    pub struct Sign {
        thread_id: u32,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl Sign {
        pub fn start() -> Option<Self> {
            let (tx, rx) = channel();
            let join = std::thread::Builder::new()
                .name("hushwave-sign".into())
                .spawn(move || run(tx))
                .ok()?;
            let thread_id = rx.recv().ok()?;
            Some(Self {
                thread_id,
                join: Some(join),
            })
        }

        pub fn show(&self, show: Show) {
            let what = WPARAM(show as usize);
            // SAFETY: posting to our own thread's queue.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_SHOW_SIGN, what, LPARAM(0)) };
        }
    }

    impl Drop for Sign {
        fn drop(&mut self) {
            // SAFETY: posting to our own thread's queue.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    unsafe extern "system" fn on_message(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: default handling of a message for our window.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    fn create() -> Option<HWND> {
        // SAFETY: plain window creation; the class name is static.
        unsafe {
            let module = GetModuleHandleW(None).ok()?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(on_message),
                hInstance: module.into(),
                lpszClassName: w!("HushwaveSign"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOPMOST
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                w!("Hushwave"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                module,
                None,
            )
            .ok()
        }
    }

    /// Put `show` on the window, at the top centre of the main screen.
    fn paint(window: HWND, show: Show) {
        // SAFETY: GDI objects are created, used and deleted here; the pixel
        // copy stays inside the bitmap of `size` x `size` x 4 bytes.
        unsafe {
            if show == Show::Nothing {
                let _ = ShowWindow(window, SW_HIDE);
                return;
            }
            let scale = GetDpiForSystem() as f32 / 96.0;
            let size = (SIZE * scale).round() as i32;
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size,
                    biHeight: -size,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return;
            };
            if !bits.is_null() {
                let pixels = draw(show, size as u32);
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
                let old = SelectObject(dc, bitmap);
                let at = POINT {
                    x: (GetSystemMetrics(SM_CXSCREEN) - size) / 2,
                    y: (14.0 * scale) as i32,
                };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    window,
                    None,
                    Some(&at),
                    Some(&Size { cx: size, cy: size }),
                    dc,
                    Some(&POINT::default()),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                SelectObject(dc, old);
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            }
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
        }
    }

    fn run(ready: std::sync::mpsc::Sender<u32>) {
        let mut msg = MSG::default();
        // SAFETY: plain Win32 message-queue calls on this thread's own queue.
        unsafe {
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let window = create();
            let _ = ready.send(GetCurrentThreadId());
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_SHOW_SIGN && msg.hwnd.0.is_null() {
                    let show = match msg.wParam.0 {
                        1 => Show::Muted,
                        2 => Show::Talking,
                        _ => Show::Nothing,
                    };
                    if let Some(w) = window {
                        paint(w, show);
                    }
                    continue;
                }
                DispatchMessageW(&msg);
            }
            if let Some(w) = window {
                let _ = DestroyWindow(w);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_differ_and_are_premultiplied() {
        let size = 56;
        assert!(draw(Show::Nothing, size).iter().all(|b| *b == 0));
        let (muted, talking) = (draw(Show::Muted, size), draw(Show::Talking, size));
        assert_eq!(muted.len(), 56 * 56 * 4);
        assert_ne!(muted, talking);
        for p in muted.chunks_exact(4).chain(talking.chunks_exact(4)) {
            assert!(p[..3].iter().all(|c| *c <= p[3]), "{p:?}");
        }
        // Corners are transparent, the middle is not.
        assert_eq!(muted[3], 0);
        assert!(muted[(28 * 56 + 28) * 4 + 3] > 200);
    }
}
