use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::RECT,
    UI::WindowsAndMessaging::{
        GetWindowPlacement, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SetWindowPlacement, WINDOWPLACEMENT,
    },
};

#[derive(Deserialize, Serialize)]
pub struct Placement {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    maximized: bool,
}

impl Placement {
    pub fn capture(window: &tauri::WebviewWindow) -> Option<Self> {
        let hwnd = window.hwnd().ok()?;
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if unsafe { GetWindowPlacement(hwnd.0, &mut placement) } == 0 {
            return None;
        }
        let rect = placement.rcNormalPosition;
        Some(Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
            maximized: placement.showCmd == SW_SHOWMAXIMIZED as u32,
        })
    }

    pub fn restore(&self, window: &tauri::WebviewWindow) -> bool {
        if self.left >= self.right || self.top >= self.bottom {
            return false;
        }
        let Ok(hwnd) = window.hwnd() else {
            return false;
        };
        // Keep the workspace coordinates intact so Windows can restore the window
        // relative to the taskbar and adjust placements outside the current displays.
        let placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: if self.maximized {
                SW_SHOWMAXIMIZED as u32
            } else {
                SW_SHOWNORMAL as u32
            },
            rcNormalPosition: RECT {
                left: self.left,
                top: self.top,
                right: self.right,
                bottom: self.bottom,
            },
            ..Default::default()
        };
        unsafe { SetWindowPlacement(hwnd.0, &placement) != 0 }
    }
}
