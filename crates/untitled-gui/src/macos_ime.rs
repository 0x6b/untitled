use std::{
    cell::Cell,
    ptr::{NonNull, null_mut},
};

use block2::RcBlock;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags};

thread_local! {
    // AppKit needs a synchronous answer before Rune can dispatch the key.
    pub(super) static CAPTURE_JIS: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn install(switch: impl Fn(u8) + 'static) -> impl Fn() {
    let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
        // AppKit calls local monitors on the main thread with a live event.
        let key = unsafe { event.as_ref() };
        let alias = match key.keyCode() {
            0x66 => 13, // kVK_JIS_Eisu
            0x68 => 14, // kVK_JIS_Kana
            _ => return event.as_ptr(),
        };
        let shortcuts = NSEventModifierFlags::Shift
            | NSEventModifierFlags::Control
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::Command;
        if key.modifierFlags().intersects(shortcuts) || !CAPTURE_JIS.get() {
            return event.as_ptr();
        }
        if !key.isARepeat() {
            switch(alias);
        }
        null_mut()
    });
    // Intercept before AppKit's text input context can consume the JIS mode keys.
    let monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler)
    };
    move || {
        if let Some(monitor) = &monitor {
            unsafe { NSEvent::removeMonitor(monitor) };
        }
    }
}
