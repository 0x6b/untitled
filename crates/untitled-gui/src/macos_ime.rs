use std::{
    future::ready,
    ptr::{NonNull, null_mut},
};

use block2::RcBlock;
use gpui::App;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags};

pub fn install(cx: &App, switch: impl Fn(u8, bool) -> bool + 'static) {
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
        if !key.modifierFlags().intersects(shortcuts) && switch(alias, key.isARepeat()) {
            null_mut()
        } else {
            event.as_ptr()
        }
    });
    // Intercept before AppKit's text input context can consume the JIS mode keys.
    if let Some(monitor) = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler)
    } {
        cx.on_app_quit(move |_| {
            unsafe { NSEvent::removeMonitor(&monitor) };
            ready(())
        })
        .detach();
    }
}
