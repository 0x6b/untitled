use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Input::{Ime::ImmGetVirtualKey, KeyboardAndMouse::*},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{DefWindowProcW, MSG, TranslateMessage, WM_KEYDOWN, WM_NCDESTROY},
    },
};

pub fn install(window: &impl HasWindowHandle) {
    let RawWindowHandle::Win32(handle) = window.window_handle().expect("window handle").as_raw()
    else {
        return;
    };
    // Runs on the window's owning thread. The callback holds no Rust or GPUI state.
    assert_ne!(
        unsafe { SetWindowSubclass(handle.hwnd.get() as HWND, Some(ime_keys), 1, 0) },
        0,
        "install IME key handler"
    );
}

unsafe extern "system" fn ime_keys(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(ime_keys), id);
        } else if msg == WM_KEYDOWN {
            let processed = wp as u16 == VK_PROCESSKEY;
            let key = if processed { ImmGetVirtualKey(hwnd) as u16 } else { wp as u16 };
            let alias = match key {
                VK_DBE_ALPHANUMERIC | VK_IME_OFF => Some(VK_F13),
                VK_DBE_HIRAGANA | VK_KANA | VK_IME_ON => Some(VK_F14),
                _ => None,
            };
            if cfg!(feature = "ime")
                && let Some(alias) = alias
            {
                // Send the editor's existing mode key to GPUI, not the original IME switch
                // to TranslateMessage/DefWindowProcW. Preserve the repeat flag in LPARAM.
                return DefSubclassProc(hwnd, msg, alias as WPARAM, lp);
            }
            // GPUI 0.2.2 translates WM_KEYDOWN only after mapping it to a keystroke.
            // Let the remaining native IME keys translate even when they produce no character.
            // Keep IME-owned Enter out of the editor even if the marked range is already clear.
            if alias.is_some()
                || matches!(key, VK_DBE_KATAKANA | VK_CONVERT | VK_NONCONVERT)
                || (processed && matches!(key, VK_CAPITAL | VK_RETURN))
            {
                // Keep VK_PROCESSKEY in the message: Windows owns the IME action and
                // user mappings. Bypass GPUI for this key so it isn't translated twice.
                TranslateMessage(&MSG {
                    hwnd,
                    message: msg,
                    wParam: wp,
                    lParam: lp,
                    ..Default::default()
                });
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}
