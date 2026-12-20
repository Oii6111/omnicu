use crate::geometry::Area;
use serde::Serialize;
use std::{collections::HashMap, ffi::c_void};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        UI::WindowsAndMessaging::*,
    },
    core::BOOL,
};

#[derive(Clone, Debug, Serialize)]
pub struct Window {
    pub id: u32,
    #[serde(skip)]
    pub hwnd: isize,
    #[serde(skip)]
    pub pid: u32,
    pub title: String,
    pub bounds: Area,
    pub front: bool,
    pub visible: Vec<Area>,
    pub revision: u64,
}

pub fn handle(id: isize) -> HWND {
    HWND(id as *mut c_void)
}
pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}
pub fn pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}
pub fn class(hwnd: HWND) -> String {
    let mut buf = [0u16; 160];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}
pub fn bounds(hwnd: HWND) -> Option<Area> {
    unsafe {
        let mut rect = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            GetWindowRect(hwnd, &mut rect).ok()?;
        }
        Some(rect.into())
    }
}
pub fn restricted(hwnd: HWND) -> bool {
    matches!(
        class(hwnd).as_str(),
        "ConsoleWindowClass"
            | "CASCADIA_HOSTING_WINDOW_CLASS"
            | "Credential Dialog Xaml Host"
            | "CredentialDialog"
            | "Shell_TrayWnd"
            | "Progman"
            | "WorkerW"
            | "LockApp"
    )
}

unsafe extern "system" fn list(hwnd: HWND, param: LPARAM) -> BOOL {
    let windows = unsafe { &mut *(param.0 as *mut Vec<isize>) };
    unsafe {
        if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            let mut cloaked = 0u32;
            let _ =
                DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
            if cloaked == 0 {
                windows.push(hwnd.0 as isize);
            }
        }
    }
    BOOL(1)
}

#[derive(Default)]
pub struct Tracker {
    ids: HashMap<(isize, u32), u32>,
    next: u32,
    pub own: Vec<Area>,
}

impl Tracker {
    pub fn scan(&mut self, display: Area) -> Vec<Window> {
        self.own.clear();
        let mut handles = Vec::<isize>::new();
        let pointer = (&mut handles as *mut Vec<isize>) as isize;
        if unsafe { EnumWindows(Some(list), LPARAM(pointer)) }.is_err() {
            return Vec::new();
        }
        let front = foreground();
        let mut free = vec![display];
        let mut next_ids = HashMap::new();
        let mut result = Vec::new();
        for raw in handles {
            let hwnd = handle(raw);
            let Some(rect) = bounds(hwnd).and_then(|r| display.intersect(r)) else {
                continue;
            };
            let process = pid(hwnd);
            let mine = process == std::process::id();
            let mut title = [0u16; 96];
            let len = unsafe { GetWindowTextW(hwnd, &mut title) } as usize;
            let name = String::from_utf16_lossy(&title[..len]);
            let is_practice = mine && name == "omnicu · 练习区";
            // Subtract higher Z-order windows even if they must never be shared.
            let mut visible = Vec::new();
            let mut after = Vec::new();
            for f in &free {
                if let Some(a) = f.intersect(rect) {
                    visible.push(a)
                }
                f.pieces(rect, &mut after);
            }
            free = after;
            if free.len() > 512 {
                break;
            }
            if mine {
                self.own.extend(visible.iter().copied());
            }
            if (mine && !is_practice)
                || process == 0
                || restricted(hwnd)
                || crate::reading::secret(&name)
                || rect.pixels() < 240
            {
                continue;
            }
            let key = (raw, process);
            let id = *self.ids.entry(key).or_insert_with(|| {
                self.next += 1;
                self.next
            });
            next_ids.insert(key, id);
            if visible.is_empty() {
                continue;
            }
            result.push(Window {
                id,
                hwnd: raw,
                pid: process,
                title: if name.is_empty() { class(hwnd) } else { name },
                bounds: rect,
                front: raw == front,
                visible,
                revision: 0,
            });
            if result.len() >= 64 {
                break;
            }
        }
        self.ids = next_ids;
        result
    }
}
