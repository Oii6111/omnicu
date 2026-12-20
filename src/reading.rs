//! UI Automation and WinRT OCR live on worker apartments, never the capture thread.
use crate::geometry::Area;
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Security::Cryptography::CryptographicBuffer,
    Win32::{
        Foundation::POINT,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        },
        UI::Accessibility::*,
    },
    core::Interface,
};

pub struct Apartment;
impl Apartment {
    pub fn open() -> windows::core::Result<Self> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub struct Reader {
    uia: Option<IUIAutomation>,
    ocr: Option<OcrEngine>,
}
#[derive(Default)]
pub struct Reading {
    pub text: String,
    pub source: &'static str,
    pub protected: bool,
    pub direct: bool,
}
pub fn secret(text: &str) -> bool {
    let s = text.to_lowercase();
    [
        "sk-ws-",
        "sk-proj-",
        "api_key=",
        "api-key:",
        "bearer ",
        "private key-----",
        "ghp_",
        "github_pat_",
    ]
    .iter()
    .any(|marker| s.contains(marker))
}
impl Reader {
    pub fn new(with_ocr: bool) -> Self {
        let uia: Option<IUIAutomation> = unsafe {
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
                .ok()
        };
        if let Some(automation) = &uia
            && let Ok(opts) = automation.cast::<IUIAutomation2>()
        {
            unsafe {
                let _ = opts.SetConnectionTimeout(120);
                let _ = opts.SetTransactionTimeout(120);
            }
        }
        Self {
            uia,
            ocr: with_ocr
                .then(|| OcrEngine::TryCreateFromUserProfileLanguages().ok())
                .flatten(),
        }
    }
    pub fn available(&self) -> (bool, bool) {
        (self.uia.is_some(), self.ocr.is_some())
    }
    pub fn focused_password(&self) -> bool {
        self.uia
            .as_ref()
            .and_then(|a| unsafe { a.GetFocusedElement().ok()?.CurrentIsPassword().ok() })
            .is_some_and(|v| v.as_bool())
    }
    pub fn at(&self, x: i32, y: i32) -> Reading {
        let Some(a) = &self.uia else {
            return Reading::default();
        };
        unsafe {
            let Ok(el) = a.ElementFromPoint(POINT { x, y }) else {
                return Reading::default();
            };
            if el.CurrentIsPassword().is_ok_and(|v| v.as_bool()) {
                return Reading {
                    protected: true,
                    ..Default::default()
                };
            }
            let name = el.CurrentName().map(|s| s.to_string()).unwrap_or_default();
            let value = el
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .and_then(|p| p.CurrentValue())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let direct = (!value.is_empty() && value.chars().count() <= 320)
                || el.CurrentControlType().is_ok_and(|kind| {
                    [
                        UIA_TextControlTypeId,
                        UIA_ButtonControlTypeId,
                        UIA_ListItemControlTypeId,
                        UIA_HyperlinkControlTypeId,
                        UIA_MenuItemControlTypeId,
                    ]
                    .contains(&kind)
                });
            let text = if value.trim().is_empty() || value == name {
                name
            } else {
                format!("{name} {value}")
            };
            let text = text.trim().to_string();
            Reading {
                protected: secret(&text),
                source: "uia",
                direct,
                text: text.chars().take(360).collect(),
            }
        }
    }
    fn recognize(&self, rect: Area, pixels: &[u8]) -> Option<String> {
        let engine = self.ocr.as_ref()?;
        let bytes = CryptographicBuffer::CreateFromByteArray(pixels).ok()?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &bytes,
            BitmapPixelFormat::Bgra8,
            rect.width() as i32,
            rect.height() as i32,
        )
        .ok()?;
        let text = engine
            .RecognizeAsync(&bitmap)
            .ok()?
            .get()
            .ok()?
            .Text()
            .ok()?
            .to_string();
        Some(text.trim().chars().take(480).collect())
    }
    pub fn read(&self, rect: Area, point: (i32, i32), pixels: &[u8]) -> Reading {
        let mut r = self.at(point.0, point.1);
        if r.protected {
            return r;
        }
        if (r.text.is_empty() || !r.direct || rect.pixels() > 140_000)
            && rect.pixels() < 1_600_000
            && let Some(text) = self.recognize(rect, pixels)
            && !text.is_empty()
        {
            r.source = "ocr";
            r.direct = true;
            r.protected = secret(&text);
            r.text = text;
        }
        r
    }
}
